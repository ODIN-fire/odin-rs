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

//! tests for static access key protection of (edge) servers

use std::{path::PathBuf, time::Duration};
use axum::{Router, routing::get};
use chrono::{TimeDelta, Utc};
use odin_common::net::{ApiKey, WithApiKey};
use odin_server::{ServerConfig, spawn_server_task, access::*};

fn test_dir (name: &str)->PathBuf {
    let dir = std::env::temp_dir().join( format!("odin_access_{}_{name}", std::process::id()));
    let _ = std::fs::remove_dir_all( &dir);
    std::fs::create_dir_all( &dir).unwrap();
    dir
}

#[test]
fn test_keys() {
    let (key, entry) = create_key( "user-server-1", None, &[]).unwrap();
    let (id, secret) = parse_key( &key).unwrap();
    assert_eq!( id, entry.id);
    assert_eq!( hash_secret( secret), entry.hash);
    assert!( !format!("{entry:?}").contains( secret)); // only the hash is stored

    // keys are not printed
    let api_key = ApiKey::new( &key);
    assert_eq!( api_key.id(), Some( id));
    assert_eq!( format!("{api_key:?}"), format!("ApiKey({id})"));
    assert!( !format!("{api_key}").contains( secret));

    assert!( parse_key( "foo_bar").is_none());
    assert!( parse_key( "odin__x").is_none());
}

#[test]
fn test_key_store() {
    let dir = test_dir( "store");
    let path = dir.join( "edge_keys.ron");

    let (k1, e1) = create_key( "s1", None, &[]).unwrap();
    let (k2, mut e2) = create_key( "s2", Some( Utc::now() - TimeDelta::days(1)), &[e1.clone()]).unwrap(); // expired
    let (k3, mut e3) = create_key( "s3", None, &[e1.clone(), e2.clone()]).unwrap();
    e3.enabled = false;
    save_key_store( &path, &[e1.clone(), e2.clone(), e3.clone()]).unwrap();

    let mut store = KeyStore::open_path( path.clone(), Duration::ZERO).unwrap();
    let now = Utc::now();
    assert_eq!( store.verify( &k1, now).unwrap().name, "s1");
    assert_eq!( store.verify( &k2, now).unwrap_err(), AccessError::InvalidKey);
    assert_eq!( store.verify( &k3, now).unwrap_err(), AccessError::InvalidKey);
    assert_eq!( store.verify( "odin_00000000_xyz", now).unwrap_err(), AccessError::UnknownKey);
    assert_eq!( store.verify( &format!("odin_{}_wrongsecret", e1.id), now).unwrap_err(), AccessError::InvalidSecret);
    assert_eq!( store.verify( "nokey", now).unwrap_err(), AccessError::UnknownKey);

    // modified key stores are reloaded (rotate s1, re-enable s3)
    std::thread::sleep( Duration::from_millis(20)); // make sure mtime changes
    let (k1b, hash) = new_secret( &e1.id).unwrap();
    let mut e1b = e1.clone(); e1b.hash = hash;
    e3.enabled = true;
    e2.expires = None;
    save_key_store( &path, &[e1b, e2, e3]).unwrap();
    assert_eq!( store.verify( &k1, now).unwrap_err(), AccessError::InvalidSecret);
    assert!( store.verify( &k1b, now).is_ok());
    assert!( store.verify( &k2, now).is_ok());
    assert!( store.verify( &k3, now).is_ok());

    // invalid stores are reported but keep the previous keys
    std::thread::sleep( Duration::from_millis(20));
    std::fs::write( &path, "not a key store").unwrap();
    assert!( store.verify( &k1b, now).is_ok());
    assert!( KeyStore::open_path( path.clone(), Duration::ZERO).is_err());

    let _ = std::fs::remove_dir_all( &dir);
}

#[tokio::test]
async fn test_protected_server() {
    let dir = test_dir( "server");
    let path = dir.join( "edge_keys.ron");
    let (key, entry) = create_key( "s1", None, &[]).unwrap();
    save_key_store( &path, &[entry]).unwrap();

    let config: ServerConfig = ron::from_str( &format!(
        r#"ServerConfig( sock_addr: "127.0.0.1:19419", tls: None, heartbeat_interval: None, access: Some( AccessConfig( keys: "{}", reload_check: "1s")))"#,
        path.display())).unwrap();
    let router = Router::new().route( "/edge/data", get( || async { "data" }));
    let task = spawn_server_task( &config, router).await.unwrap();

    let client = reqwest::Client::new();
    let url = "http://127.0.0.1:19419/edge/data";

    let resp = client.get( url).send().await.unwrap();
    assert_eq!( resp.status(), reqwest::StatusCode::UNAUTHORIZED);
    assert_eq!( resp.headers().get( "www-authenticate").unwrap(), "Bearer realm=\"odin\"");

    let wrong = ApiKey::new( "odin_00000000_wrong");
    let resp = client.get( url).with_api_key( Some( &wrong)).send().await.unwrap();
    assert_eq!( resp.status(), reqwest::StatusCode::UNAUTHORIZED);

    let api_key = ApiKey::new( &key);
    let resp = client.get( url).with_api_key( Some( &api_key)).send().await.unwrap();
    assert_eq!( resp.status(), reqwest::StatusCode::OK);
    assert_eq!( resp.text().await.unwrap(), "data");

    task.abort();

    // servers with missing key store do not start
    let config: ServerConfig = ron::from_str( r#"ServerConfig( sock_addr: "127.0.0.1:19420", tls: None, heartbeat_interval: None, access: Some( AccessConfig( keys: "/nonexistent/edge_keys.ron")))"#).unwrap();
    assert!( spawn_server_task( &config, Router::new()).await.is_err());

    let _ = std::fs::remove_dir_all( &dir);
}
