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

//! tests for age based resource encryption

use std::cell::Cell;
use odin_build::{
    age::{secrecy::SecretString, x25519},
    decrypt_resource_data, encrypt_for_recipients, encrypt_with_passphrase, identity_text, is_age_file, parse_identity,
    parse_recipients, read_identity_file, set_identity,
};

#[test]
fn test_multiple_recipients() {
    let (alice, bob, eve) = (x25519::Identity::generate(), x25519::Identity::generate(), x25519::Identity::generate());
    let spec = format!("# builder recipients\n{}, {}\n", alice.to_public(), bob.to_public());
    let recipients = parse_recipients( &spec).unwrap();
    assert_eq!( recipients.len(), 2);
    assert!( parse_recipients( "age1notakey").is_err());

    let secret = b"ServerConfig( api_key: Some(\"odin_1234_secret\"))";
    let encrypted = encrypt_for_recipients( secret, &recipients).unwrap();
    assert!( is_age_file( &encrypted));
    assert!( !encrypted.windows( 6).any( |w| w == b"secret"));

    // each recipient can decrypt with their own identity, others can't
    assert_eq!( odin_build::age::decrypt( &alice, &encrypted).unwrap(), secret);
    assert_eq!( odin_build::age::decrypt( &bob, &encrypted).unwrap(), secret);
    assert!( odin_build::age::decrypt( &eve, &encrypted).is_err());

    // process wide identity
    set_identity( bob);
    assert_eq!( decrypt_resource_data( &encrypted).unwrap(), secret);
}

#[test]
fn test_identity_files() {
    let dir = std::env::temp_dir().join( format!("odin_encrypt_{}", std::process::id()));
    std::fs::create_dir_all( &dir).unwrap();
    let identity = x25519::Identity::generate();
    let text = identity_text( &identity);
    assert_eq!( parse_identity( &text).unwrap().to_public().to_string(), identity.to_public().to_string());

    // plain identity file
    let plain = dir.join( "plain.age");
    std::fs::write( &plain, &text).unwrap();
    let id = read_identity_file( &plain, || panic!("no pass-phrase prompt for plain identity files")).unwrap();
    assert_eq!( id.to_public().to_string(), identity.to_public().to_string());

    // pass-phrase protected identity file - first attempt fails, second succeeds
    let protected = dir.join( "protected.age");
    std::fs::write( &protected, encrypt_with_passphrase( text.as_bytes(), SecretString::from( "correct horse")).unwrap()).unwrap();
    let n = Cell::new(0);
    let id = read_identity_file( &protected, || {
        n.set( n.get() + 1);
        Ok( SecretString::from( if n.get() == 1 { "wrong" } else { "correct horse" }))
    }).unwrap();
    assert_eq!( n.get(), 2);
    assert_eq!( id.to_public().to_string(), identity.to_public().to_string());

    // max number of attempts
    let n = Cell::new(0);
    assert!( read_identity_file( &protected, || { n.set( n.get() + 1); Ok( SecretString::from( "wrong")) }).is_err());
    assert_eq!( n.get(), 3);

    let _ = std::fs::remove_dir_all( &dir);
}
