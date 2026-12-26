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

//! [age](https://age-encryption.org) based public key encryption of resources (see "Encrypted Resources" in the
//! odin_build documentation):
//!
//! - build time: resources with `encrypt=true` are encrypted for the X25519 public keys (recipients) given in
//!   [`RECIPIENTS_ENV`] (see [`encrypt_resource_data`])
//! - runtime: the user identity (private key) is loaded once per process from [`IDENTITY_ENV`] or
//!   `~/.odin/identity.age`. If the identity file is pass-phrase protected the user is prompted (once) for it.
//!   All encrypted resources are then decrypted with this identity (see [`decrypt_resource_data`])

use std::{env, fs, path::{Path, PathBuf}, str::FromStr, sync::Mutex};
use age::{secrecy::{ExposeSecret, SecretString}, x25519};
use crate::errors::{OdinBuildError, Result};

/// extension of encrypted resource files (e.g. `spacetrack.ron.age`)
pub const ENCRYPTED_EXT: &str = "age";

/// build-time environment variable with recipients (comma separated `age1…` public keys or a file containing them)
pub const RECIPIENTS_ENV: &str = "ODIN_ENCRYPT_RECIPIENTS";

/// runtime environment variable with the path of the user identity file
pub const IDENTITY_ENV: &str = "ODIN_IDENTITY";

/// max number of pass-phrase prompts
pub const MAX_PROMPTS: usize = 3;

/// header of age files (identity files that are pass-phrase protected are age files)
const AGE_HEADER: &[u8] = b"age-encryption.org/v1";

fn enc_error (msg: impl ToString)->OdinBuildError { OdinBuildError::EncryptionError( msg.to_string()) }

/* #region build time ***********************************************************************************************/

/// parse recipients from a comma/whitespace separated list of `age1…` public keys. Lines starting with '#' are ignored
pub fn parse_recipients (spec: &str)->Result<Vec<x25519::Recipient>> {
    spec.lines()
        .map( |l| l.trim())
        .filter( |l| !l.is_empty() && !l.starts_with('#'))
        .flat_map( |l| l.split( |c: char| c == ',' || c.is_whitespace()))
        .filter( |s| !s.is_empty())
        .map( |s| x25519::Recipient::from_str( s).map_err( |e| enc_error( format!("invalid recipient '{s}': {e}"))))
        .collect()
}

/// the recipients specified by [`RECIPIENTS_ENV`] (either the keys themselves or the path of a file containing them)
pub fn encryption_recipients ()->Result<Vec<x25519::Recipient>> {
    let spec = env::var( RECIPIENTS_ENV).map_err( |_| enc_error( format!("no {RECIPIENTS_ENV} set for encrypted resources")))?;
    let path = Path::new( spec.trim());
    let recipients = if path.is_file() { parse_recipients( &fs::read_to_string( path)?)? } else { parse_recipients( &spec)? };
    if recipients.is_empty() { return Err( enc_error( format!("{RECIPIENTS_ENV} does not contain any recipients"))) }
    Ok(recipients)
}

/// encrypt data for the given recipients
pub fn encrypt_for_recipients (data: &[u8], recipients: &[x25519::Recipient])->Result<Vec<u8>> {
    use std::io::Write;
    let encryptor = age::Encryptor::with_recipients( recipients.iter().map( |r| r as &dyn age::Recipient))
        .map_err( |e| enc_error( format!("cannot create encryptor: {e}")))?;
    let mut out = Vec::with_capacity( data.len() + 512);
    let mut writer = encryptor.wrap_output( &mut out)?;
    writer.write_all( data)?;
    writer.finish()?;
    Ok(out)
}

/// build script function: encrypt (already processed) resource data for the [`RECIPIENTS_ENV`] recipients
pub fn encrypt_resource_data (data: &[u8])->Result<Vec<u8>> {
    encrypt_for_recipients( data, &encryption_recipients()?)
}

/* #region pass-phrases *********************************************************************************************/

pub fn encrypt_with_passphrase (data: &[u8], passphrase: SecretString)->Result<Vec<u8>> {
    use std::io::Write;
    let encryptor = age::Encryptor::with_user_passphrase( passphrase);
    let mut out = Vec::with_capacity( data.len() + 256);
    let mut writer = encryptor.wrap_output( &mut out)?;
    writer.write_all( data)?;
    writer.finish()?;
    Ok(out)
}

pub fn decrypt_with_passphrase (data: &[u8], passphrase: SecretString)->Result<Vec<u8>> {
    age::decrypt( &age::scrypt::Identity::new( passphrase), data).map_err( |e| enc_error( e))
}

/// prompt for a pass-phrase on the terminal (without echo)
pub fn prompt_passphrase (prompt: &str)->Result<SecretString> {
    let pp = rpassword::prompt_password( prompt)
        .map_err( |e| enc_error( format!("cannot read pass-phrase (no terminal?): {e}")))?;
    Ok( SecretString::from( pp))
}

/* #region identities ***********************************************************************************************/

/// the process wide user identity (loaded at most once)
static IDENTITY: Mutex<Option<x25519::Identity>> = Mutex::new( None);

/// the user identity file: [`IDENTITY_ENV`] or `~/.odin/identity.age`
pub fn identity_path ()->PathBuf {
    match env::var( IDENTITY_ENV) {
        Ok(path) => PathBuf::from( path),
        Err(_) => {
            let home = env::var( "HOME").or_else( |_| env::var( "USERPROFILE")).unwrap_or_else( |_| ".".to_string());
            PathBuf::from( home).join( ".odin").join( "identity.age")
        }
    }
}

/// is this (identity file) data pass-phrase encrypted
pub fn is_age_file (data: &[u8])->bool { data.starts_with( AGE_HEADER) }

/// parse the first `AGE-SECRET-KEY-…` line of an identity text
pub fn parse_identity (text: &str)->Result<x25519::Identity> {
    let line = text.lines().map( |l| l.trim()).find( |l| l.starts_with( "AGE-SECRET-KEY-"))
        .ok_or_else( || enc_error( "no AGE-SECRET-KEY found in identity"))?;
    x25519::Identity::from_str( line).map_err( |e| enc_error( format!("invalid identity: {e}")))
}

/// the identity text (as written to identity files)
pub fn identity_text (identity: &x25519::Identity)->String {
    format!("# created: {}\n# public key: {}\n{}\n", chrono_free_now(), identity.to_public(), identity.to_string().expose_secret())
}

fn chrono_free_now ()->String {
    let secs = std::time::SystemTime::now().duration_since( std::time::UNIX_EPOCH).map( |d| d.as_secs()).unwrap_or(0);
    format!("{secs} (unix time)")
}

/// read an identity file. Pass-phrase protected files are decrypted with pass-phrases obtained from `get_passphrase`,
/// which is called up to [`MAX_PROMPTS`] times if decryption fails
pub fn read_identity_file (path: &Path, mut get_passphrase: impl FnMut()->Result<SecretString>)->Result<x25519::Identity> {
    let data = fs::read( path).map_err( |e| enc_error( format!("cannot read identity file {path:?}: {e}")))?;
    if is_age_file( &data) {
        let mut last_err = None;
        for _ in 0..MAX_PROMPTS {
            let pp = get_passphrase()?;
            match decrypt_with_passphrase( &data, pp) {
                Ok(text) => return parse_identity( std::str::from_utf8( &text)?),
                Err(e) => { eprintln!("failed to decrypt identity file {path:?}"); last_err = Some(e) }
            }
        }
        Err( last_err.unwrap_or_else( || enc_error( "no pass-phrase")))
    } else {
        check_identity_file_permissions( path);
        parse_identity( std::str::from_utf8( &data)?)
    }
}

#[cfg(unix)]
fn check_identity_file_permissions (path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = fs::metadata( path) {
        if meta.permissions().mode() & 0o077 != 0 {
            eprintln!("WARNING: unprotected identity file {path:?} is accessible by other users (use chmod 600)");
        }
    }
}

#[cfg(not(unix))]
fn check_identity_file_permissions (_path: &Path) {}

/// set the process wide identity explicitly (e.g. for tests or applications with their own key management)
pub fn set_identity (identity: x25519::Identity) {
    *IDENTITY.lock().unwrap() = Some( identity);
}

/// load the process wide identity if it is not loaded yet, prompting for the pass-phrase if required. This is
/// called automatically when the first encrypted resource is accessed but applications should call it explicitly at
/// startup if they have encrypted resources so that the prompt does not happen from within actors
pub fn unlock_resources ()->Result<()> {
    let mut identity = IDENTITY.lock().unwrap(); // this also makes sure we only prompt once
    if identity.is_none() {
        let path = identity_path();
        let prompt = format!("pass-phrase for {}: ", path.display());
        *identity = Some( read_identity_file( &path, || prompt_passphrase( &prompt))?);
    }
    Ok(())
}

/// decrypt resource data with the process wide identity (unlocking it if required)
pub fn decrypt_resource_data (data: &[u8])->Result<Vec<u8>> {
    unlock_resources()?;
    let identity = IDENTITY.lock().unwrap();
    let identity = identity.as_ref().ok_or_else( || enc_error( "no identity"))?;
    age::decrypt( identity, data).map_err( |e| enc_error( format!("cannot decrypt resource: {e}")))
}
