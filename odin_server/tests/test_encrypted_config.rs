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

//! test for encrypted config files (`<file>.age`) in $ODIN_ROOT/configs. This has to be the only test in this file
//! since it sets ODIN_ROOT for the test process

use odin_build::{age::x25519, encrypt_for_recipients, set_identity};
use odin_server::ServerConfig;

#[test]
fn test_encrypted_config_file() {
    let root = std::env::temp_dir().join( format!("odin_enc_root_{}", std::process::id()));
    let config_dir = root.join( "configs").join( "odin_server");
    std::fs::create_dir_all( &config_dir).unwrap();
    unsafe { std::env::set_var( "ODIN_ROOT", &root); } // before anything accesses the root dir

    let identity = x25519::Identity::generate();
    let plain = r#"ServerConfig( sock_addr: "127.0.0.1:9999", tls: None, heartbeat_interval: None)"#;
    let secret = r#"ServerConfig( sock_addr: "127.0.0.1:9010", tls: None, heartbeat_interval: None, access: Some( AccessConfig( keys: "edge_keys.ron")))"#;

    // unencrypted file
    std::fs::write( config_dir.join( "enc_test_server.ron"), plain).unwrap();
    let config: ServerConfig = odin_server::load_config( "enc_test_server.ron").unwrap();
    assert_eq!( config.sock_addr.port(), 9999);

    // encrypted files take precedence
    let encrypted = encrypt_for_recipients( secret.as_bytes(), &[identity.to_public()]).unwrap();
    std::fs::write( config_dir.join( "enc_test_server.ron.age"), encrypted).unwrap();
    set_identity( identity);
    let config: ServerConfig = odin_server::load_config( "enc_test_server.ron").unwrap();
    assert_eq!( config.sock_addr.port(), 9010);
    assert_eq!( config.access.unwrap().keys, "edge_keys.ron");

    let _ = std::fs::remove_dir_all( &root);
}
