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

//! edge_keys - maintain key stores of servers with access key protection (`access` section in their ServerConfig).
//! New keys are printed once - only their hashes are stored. Running servers pick up changes within their
//! configured `reload_check` interval.

use std::path::PathBuf;
use anyhow::{anyhow, Result};
use chrono::{TimeDelta, Utc};
use odin_common::define_cli;
use odin_server::{ServerConfig, access::{EdgeKey, create_key, key_store_path, load_key_store, new_secret, save_key_store}};

define_cli! { ARGS [about="edge_keys - access key administration for protected (edge) servers"] =
    store: Option<String> [help="key store file (default: 'access.keys' of --config, or edge_keys.ron). Relative paths are in $ODIN_ROOT/configs/odin_server/", long, short],
    config: Option<PathBuf> [help="server config file with 'access' section", long, short],
    list: bool [help="list keys", long, short],
    add: Option<String> [help="add key for given client name and print it (only shown once)", long],
    expires_days: Option<i64> [help="key expiration in days (for --add)", long],
    revoke: Option<String> [help="disable key with given id", long],
    enable: Option<String> [help="re-enable key with given id", long],
    remove: Option<String> [help="remove key with given id", long],
    rotate: Option<String> [help="create new secret for key with given id and print it (old secret becomes invalid)", long]
}

fn main ()->Result<()> {
    odin_build::set_bin_context!();

    let keys_spec = match (&ARGS.store, &ARGS.config) {
        (Some(store), _) => store.clone(),
        (None, Some(path)) => {
            let config: ServerConfig = ron::from_str( &std::fs::read_to_string( path)?)?;
            config.access.ok_or_else( || anyhow!("server config {path:?} has no 'access' section"))?.keys
        }
        (None, None) => "edge_keys.ron".to_string()
    };
    let path = key_store_path( &keys_spec);
    let mut keys: Vec<EdgeKey> = if path.is_file() { load_key_store( &path)? } else { Vec::new() };
    let mut modified = false;

    if let Some(name) = &ARGS.add {
        let expires = ARGS.expires_days.map( |d| Utc::now() + TimeDelta::days(d));
        let (key, entry) = create_key( name, expires, &keys)?;
        println!("added key '{}' for '{name}' - this is the only time the key is shown:\n{key}", entry.id);
        keys.push( entry);
        modified = true;
    }

    if let Some(id) = &ARGS.rotate {
        let entry = find( &mut keys, id)?;
        let (key, hash) = new_secret( id)?;
        entry.hash = hash;
        println!("new secret for key '{id}' ({}) - this is the only time the key is shown:\n{key}", entry.name);
        modified = true;
    }

    if let Some(id) = &ARGS.revoke { find( &mut keys, id)?.enabled = false; println!("disabled key '{id}'"); modified = true; }
    if let Some(id) = &ARGS.enable { find( &mut keys, id)?.enabled = true; println!("enabled key '{id}'"); modified = true; }

    if let Some(id) = &ARGS.remove {
        let n = keys.len();
        keys.retain( |k| &k.id != id);
        if keys.len() == n { return Err( anyhow!("unknown key id '{id}'")) }
        println!("removed key '{id}'");
        modified = true;
    }

    if modified {
        save_key_store( &path, &keys)?;
        println!("saved key store {path:?}");
    }

    if ARGS.list || !modified {
        println!("key store {path:?}:");
        let now = Utc::now();
        for k in &keys {
            let status = if !k.enabled { "disabled" } else if !k.is_valid( now) { "expired" } else { "valid" };
            let expires = k.expires.map( |d| d.format("%Y-%m-%d").to_string()).unwrap_or( "never".into());
            println!("  {:10} {:24} {:8}  created: {}  expires: {}", k.id, k.name, status, k.created.format("%Y-%m-%d"), expires);
        }
    }
    Ok(())
}

fn find<'a> (keys: &'a mut Vec<EdgeKey>, id: &str)->Result<&'a mut EdgeKey> {
    keys.iter_mut().find( |k| k.id == id).ok_or_else( || anyhow!("unknown key id '{id}'"))
}
