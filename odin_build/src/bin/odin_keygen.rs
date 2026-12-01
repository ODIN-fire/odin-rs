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

//! odin_keygen - create and use user identities (age X25519 key pairs) for encrypted ODIN resources.
//! Users create their identity once and give the printed public key to whoever builds applications for them.

use std::{env, fs, path::{Path, PathBuf}, process::exit};
use odin_build::{
    age::{secrecy::ExposeSecret, x25519},
    ENCRYPTED_EXT, decrypt_resource_data, encrypt_for_recipients, encrypt_with_passphrase, encryption_recipients,
    identity_path, identity_text, parse_recipients, prompt_passphrase, read_identity_file, set_identity,
};

const USAGE: &str = "\
odin_keygen - user identities (age key pairs) for encrypted ODIN resources

usage:
  odin_keygen [--identity <path>] [--no-passphrase] [--force]
      create a new identity (default path: $ODIN_IDENTITY or ~/.odin/identity.age), protected by a pass-phrase
      unless --no-passphrase is given (only for servers without terminal - file gets owner-only permissions),
      and print its public key
  odin_keygen --show [--identity <path>]
      print the public key of an existing identity
  odin_keygen --encrypt <file> [--recipients <keys-or-file>] [--force]
      create <file>.age for the given recipients (default: $ODIN_ENCRYPT_RECIPIENTS, or the own identity)
  odin_keygen --decrypt <file>.age [--identity <path>] [--force]
      decrypt <file>.age into <file> using the own identity";

struct Args {
    identity: Option<PathBuf>,
    no_passphrase: bool,
    force: bool,
    show: bool,
    encrypt: Option<PathBuf>,
    decrypt: Option<PathBuf>,
    recipients: Option<String>,
}

fn parse_args ()->Args {
    let mut args = Args { identity: None, no_passphrase: false, force: false, show: false, encrypt: None, decrypt: None, recipients: None };
    let mut it = env::args().skip(1);
    while let Some(a) = it.next() {
        let mut value = |name: &str| it.next().unwrap_or_else( || { eprintln!("missing value for {name}\n\n{USAGE}"); exit(1) });
        match a.as_str() {
            "--identity" => args.identity = Some( PathBuf::from( value( "--identity"))),
            "--no-passphrase" => args.no_passphrase = true,
            "--force" => args.force = true,
            "--show" => args.show = true,
            "--encrypt" => args.encrypt = Some( PathBuf::from( value( "--encrypt"))),
            "--decrypt" => args.decrypt = Some( PathBuf::from( value( "--decrypt"))),
            "--recipients" => args.recipients = Some( value( "--recipients")),
            "-h" | "--help" => { println!("{USAGE}"); exit(0) }
            other => { eprintln!("unknown option '{other}'\n\n{USAGE}"); exit(1) }
        }
    }
    args
}

fn main () {
    let args = parse_args();
    let res = if let Some(path) = &args.encrypt {
        encrypt_file( &args, path)
    } else if let Some(path) = &args.decrypt {
        decrypt_file( &args, path)
    } else if args.show {
        show( &args)
    } else {
        create( &args)
    };
    if let Err(e) = res { eprintln!("ERROR: {e}"); exit(1) }
}

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn id_path (args: &Args)->PathBuf { args.identity.clone().unwrap_or_else( identity_path) }

fn load_identity (args: &Args)->Result<x25519::Identity> {
    let path = id_path( args);
    let prompt = format!("pass-phrase for {}: ", path.display());
    Ok( read_identity_file( &path, || prompt_passphrase( &prompt))?)
}

fn check_overwrite (path: &Path, force: bool)->Result<()> {
    if path.exists() && !force { Err( format!("{path:?} already exists (use --force to overwrite)").into()) } else { Ok(()) }
}

fn create (args: &Args)->Result<()> {
    let path = id_path( args);
    check_overwrite( &path, args.force)?;

    let identity = x25519::Identity::generate();
    let text = identity_text( &identity);

    let data = if args.no_passphrase {
        text.into_bytes()
    } else {
        let pp = prompt_passphrase( "new pass-phrase: ")?;
        let pp2 = prompt_passphrase( "repeat pass-phrase: ")?;
        if pp.expose_secret() != pp2.expose_secret() { return Err( "pass-phrases do not match".into()) }
        if pp.expose_secret().len() < 8 { return Err( "pass-phrase too short (min 8 characters)".into()) }
        encrypt_with_passphrase( text.as_bytes(), pp)?
    };

    if let Some(dir) = path.parent() { fs::create_dir_all( dir)? }
    fs::write( &path, data)?;
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions( &path, fs::Permissions::from_mode( 0o600))?;
    }

    println!("created identity {}{}", path.display(), if args.no_passphrase { " (no pass-phrase)" } else { "" });
    println!("public key (give this to application builders):\n{}", identity.to_public());
    Ok(())
}

fn show (args: &Args)->Result<()> {
    println!("{}", load_identity( args)?.to_public());
    Ok(())
}

fn encrypt_file (args: &Args, path: &Path)->Result<()> {
    let out = PathBuf::from( format!("{}.{ENCRYPTED_EXT}", path.display()));
    check_overwrite( &out, args.force)?;

    let recipients = match &args.recipients {
        Some(spec) if Path::new( spec).is_file() => parse_recipients( &fs::read_to_string( spec)?)?,
        Some(spec) => parse_recipients( spec)?,
        None => match encryption_recipients() {
            Ok(r) => r,
            Err(_) => vec![ load_identity( args)?.to_public() ] // encrypt for ourselves
        }
    };
    if recipients.is_empty() { return Err( "no recipients".into()) }

    let data = fs::read( path)?;
    fs::write( &out, encrypt_for_recipients( &data, &recipients)?)?;
    println!("created {} for {} recipient(s)", out.display(), recipients.len());
    Ok(())
}

fn decrypt_file (args: &Args, path: &Path)->Result<()> {
    let name = path.to_str().ok_or( "invalid path")?;
    let out = PathBuf::from( name.strip_suffix( &format!(".{ENCRYPTED_EXT}")).ok_or( "file has no .age extension")?);
    check_overwrite( &out, args.force)?;

    set_identity( load_identity( args)?);
    let data = decrypt_resource_data( &fs::read( path)?)?;
    fs::write( &out, data)?;
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions( &out, fs::Permissions::from_mode( 0o600))?;
    }
    println!("created {} (owner-only permissions)", out.display());
    Ok(())
}
