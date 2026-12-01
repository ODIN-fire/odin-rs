/*
 * Copyright 2026 Peter Mehlitz
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *    http://apache.org
 *
 * Unless required by applicable law or agreed to in writing, software distributed under
 * the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND,
 * either express or implied. See the License for the specific language governing permissions
 * and limitations under the License.
 */

//! static access key protection for (edge) servers. Clients send keys as `Authorization: Bearer odin_<id>_<secret>`
//! headers (see `odin_common::net::ApiKey`). The server only stores SHA-256 hashes of secrets in a key store file
//! (since secrets are random 256 bit values a fast hash is sufficient). The key store is reloaded if it changes, i.e.
//! keys can be added and revoked without server restart.
//!
//! Protection is enabled by the optional `access` field of [`ServerConfig`](crate::ServerConfig), in which case
//! [`spawn_server_task`](crate::spawn_server_task) adds the respective middleware to all routes of the server.
//! Key stores are maintained with the `edge_keys` tool.

use std::{collections::HashMap, fs, net::SocketAddr, path::{Path, PathBuf}, sync::{Arc, Mutex}, time::{Duration, Instant, SystemTime}};
use axum::{
    Router, body::Body,
    extract::{ConnectInfo, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use odin_common::{datetime::{deserialize_duration, serialize_duration}, strings::env_expand};

use crate::errors::{OdinServerResult, op_failed};

type Result<T> = OdinServerResult<T>;

/// prefix of ODIN access keys (`odin_<id>_<secret>`)
pub const KEY_PREFIX: &str = "odin";

/// number of random bytes in key secrets (256 bit)
const SECRET_LEN: usize = 32;

/// number of random bytes in key ids
const ID_LEN: usize = 4;

/// the optional `access` field of a [`ServerConfig`](crate::ServerConfig)
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct AccessConfig {
    /// key store file. Relative paths are resolved against `$ODIN_ROOT/configs/odin_server/`, `{VAR}` environment
    /// variables are expanded (see [`key_store_path`])
    pub keys: String,

    /// interval in which we check if the key store file has changed
    #[serde(default="default_reload_check", serialize_with="serialize_duration", deserialize_with="deserialize_duration")]
    pub reload_check: Duration,
}

fn default_reload_check()->Duration { Duration::from_secs(60) }

/// an entry of the key store. Only the hash of the key secret is stored
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct EdgeKey {
    /// non-secret key id (part of the key)
    pub id: String,
    /// the client (user server) this key was issued for
    pub name: String,
    /// base64url encoded SHA-256 hash of the key secret
    pub hash: String,
    pub created: DateTime<Utc>,
    #[serde(default)]
    pub expires: Option<DateTime<Utc>>,
    #[serde(default="default_enabled")]
    pub enabled: bool,

    // NOTE - additional key specific attributes (e.g. max request rate or concurrency limits) can be added in the
    // future. New fields have to have serde defaults so that existing key stores remain valid
}

fn default_enabled()->bool { true }

impl EdgeKey {
    pub fn is_valid (&self, now: DateTime<Utc>)->bool {
        self.enabled && self.expires.map( |d| now < d).unwrap_or(true)
    }
}

/// reasons for rejecting a request
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum AccessError {
    /// no (or no bearer) `Authorization` header
    MissingKey,
    /// not an ODIN key or unknown key id
    UnknownKey,
    /// known key id but wrong secret
    InvalidSecret,
    /// disabled (revoked) or expired key
    InvalidKey,
}

//--- key generation and hashing

fn random_bytes<const N: usize> ()->Result<[u8;N]> {
    let mut buf = [0u8; N];
    getrandom::fill( &mut buf).map_err( |e| op_failed( format!("failed to get random bytes: {e}")))?;
    Ok(buf)
}

/// base64url encoded SHA-256 hash of a key secret
pub fn hash_secret (secret: &str)->String {
    URL_SAFE_NO_PAD.encode( Sha256::digest( secret.as_bytes()))
}

/// split an ODIN key into (id, secret). Note that secrets can contain '_' (base64url)
pub fn parse_key (key: &str)->Option<(&str,&str)> {
    let mut parts = key.splitn( 3, '_');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(KEY_PREFIX), Some(id), Some(secret)) if !id.is_empty() && !secret.is_empty() => Some( (id, secret)),
        _ => None
    }
}

/// create a new key for the given client name. Returns the full key (to be given to the client - it is not stored)
/// and the key store entry. Ids that are already used in `existing` are avoided
pub fn create_key (name: &str, expires: Option<DateTime<Utc>>, existing: &[EdgeKey])->Result<(String,EdgeKey)> {
    let id = loop {
        let id: String = random_bytes::<ID_LEN>()?.iter().map( |b| format!("{b:02x}")).collect();
        if !existing.iter().any( |k| k.id == id) { break id }
    };
    let (key, hash) = new_secret( &id)?;
    Ok( (key, EdgeKey { id, name: name.to_string(), hash, created: Utc::now(), expires, enabled: true }))
}

/// create a new secret for an existing key id. Returns (full key, secret hash)
pub fn new_secret (id: &str)->Result<(String,String)> {
    let secret = URL_SAFE_NO_PAD.encode( random_bytes::<SECRET_LEN>()?);
    Ok( (format!("{KEY_PREFIX}_{id}_{secret}"), hash_secret( &secret)))
}

fn constant_time_eq (a: &[u8], b: &[u8])->bool {
    a.len() == b.len() && a.iter().zip( b).fold( 0u8, |acc,(x,y)| acc | (x ^ y)) == 0
}

//--- key store files

/// resolve the configured key store file: expand `{VAR}` environment variables and resolve relative paths against
/// `$ODIN_ROOT/configs/odin_server/`
pub fn key_store_path (keys: &str)->PathBuf {
    let path = PathBuf::from( env_expand( keys));
    if path.is_absolute() { path } else { odin_build::root_dir().join( "configs").join( "odin_server").join( path) }
}

pub fn load_key_store (path: &Path)->Result<Vec<EdgeKey>> {
    let src = fs::read_to_string( path).map_err( |e| op_failed( format!("cannot read key store {path:?}: {e}")))?;
    let keys: Vec<EdgeKey> = ron::from_str( &src).map_err( |e| op_failed( format!("invalid key store {path:?}: {e}")))?;
    let mut ids = std::collections::HashSet::new();
    for k in &keys {
        if !ids.insert( k.id.as_str()) { return Err( op_failed( format!("duplicate key id '{}' in key store {path:?}", k.id))) }
    }
    Ok(keys)
}

/// write key store (atomically, owner-only permissions on unix)
pub fn save_key_store (path: &Path, keys: &[EdgeKey])->Result<()> {
    let src = ron::ser::to_string_pretty( keys, ron::ser::PrettyConfig::default())
        .map_err( |e| op_failed( format!("failed to serialize key store: {e}")))?;
    if let Some(dir) = path.parent() { fs::create_dir_all( dir)? }
    let tmp = path.with_extension( "tmp");
    fs::write( &tmp, src.as_bytes())?;
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions( &tmp, fs::Permissions::from_mode( 0o600))?;
    }
    fs::rename( &tmp, path)?;
    Ok(())
}

//--- the runtime key store

/// in-memory key store that is reloaded if its file changes
pub struct KeyStore {
    path: PathBuf,
    keys: HashMap<String,EdgeKey>,
    mtime: Option<SystemTime>,
    reload_check: Duration,
    last_check: Instant,
}

impl KeyStore {
    /// open the configured key store. This fails if the key store file does not exist or is invalid
    pub fn open (config: &AccessConfig)->Result<Self> {
        Self::open_path( key_store_path( &config.keys), config.reload_check)
    }

    pub fn open_path (path: PathBuf, reload_check: Duration)->Result<Self> {
        let keys = load_key_store( &path)?;
        let mtime = fs::metadata( &path).and_then( |m| m.modified()).ok();
        Ok( KeyStore { keys: to_map( keys), path, mtime, reload_check, last_check: Instant::now() })
    }

    pub fn path (&self)->&Path { &self.path }

    pub fn len (&self)->usize { self.keys.len() }

    /// reload if the reload check interval has passed and the file was modified. Errors are reported and the
    /// previous keys are kept
    fn check_reload (&mut self) {
        if self.last_check.elapsed() < self.reload_check { return }
        self.last_check = Instant::now();

        let mtime = fs::metadata( &self.path).and_then( |m| m.modified()).ok();
        if mtime != self.mtime {
            match load_key_store( &self.path) {
                Ok(keys) => {
                    println!("reloaded key store {:?} ({} keys)", self.path, keys.len());
                    self.keys = to_map( keys);
                    self.mtime = mtime;
                }
                Err(e) => eprintln!("failed to reload key store, keeping previous keys: {e}")
            }
        }
    }

    /// check if the given key is valid. Returns the key entry if it is
    pub fn verify (&mut self, key: &str, now: DateTime<Utc>)->std::result::Result<&EdgeKey,AccessError> {
        self.check_reload();
        let (id, secret) = parse_key( key).ok_or( AccessError::UnknownKey)?;
        let entry = self.keys.get( id).ok_or( AccessError::UnknownKey)?;
        if !constant_time_eq( hash_secret( secret).as_bytes(), entry.hash.as_bytes()) { return Err( AccessError::InvalidSecret) }
        if !entry.is_valid( now) { return Err( AccessError::InvalidKey) }
        Ok(entry)
    }
}

fn to_map (keys: Vec<EdgeKey>)->HashMap<String,EdgeKey> {
    keys.into_iter().map( |k| (k.id.clone(), k)).collect()
}

//--- the middleware

/// extract the bearer token of an `Authorization` header
pub fn bearer_token (headers: &axum::http::HeaderMap)->Option<&str> {
    let v = headers.get( header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = v.split_once( ' ')?;
    if scheme.eq_ignore_ascii_case( "bearer") { Some( token.trim()) } else { None }
}

/// add access key protection to all routes of the router
pub fn protect (router: Router, store: KeyStore)->Router {
    let store = Arc::new( Mutex::new( store));
    router.layer( middleware::from_fn_with_state( store, check_access))
}

async fn check_access (State(store): State<Arc<Mutex<KeyStore>>>, req: Request, next: Next)->Response {
    let result = match bearer_token( req.headers()) {
        Some(key) => store.lock().unwrap().verify( key, Utc::now()).map( |_| ()),
        None => Err( AccessError::MissingKey)
    };

    match result {
        Ok(()) => next.run( req).await,
        Err(e) => {
            let addr = req.extensions().get::<ConnectInfo<SocketAddr>>().map( |ci| ci.0.to_string()).unwrap_or_default();
            let id = bearer_token( req.headers()).and_then( parse_key).map( |(id,_)| id).unwrap_or("-");
            odin_actor::warn!("rejected request {} from {addr} (key id: {id}): {e:?}", req.uri().path());
            unauthorized()
        }
    }
}

fn unauthorized ()->Response {
    let mut resp = (StatusCode::UNAUTHORIZED, "valid access key required").into_response();
    resp.headers_mut().insert( header::WWW_AUTHENTICATE, HeaderValue::from_static( "Bearer realm=\"odin\""));
    resp
}
