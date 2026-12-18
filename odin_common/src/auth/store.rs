/*
 * Copyright 2026 Peter Mehlitz
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *    http://apache.org
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

//! persistent SQLite store for users, credentials, enrollment invites and sessions.
//! Secrets are never stored in clear: session and invite tokens are stored as SHA-256 hashes, passwords as argon2
//! hashes. TOTP secrets have to be stored as they are (they are required to verify codes), hence the database file is
//! created with owner-only permissions.
//!
//! The store uses a single [`tokio_rusqlite::Connection`], i.e. all database operations are executed sequentially in
//! the background thread of that connection. Auth operations are small and infrequent, so we don't need a pool

use std::{path::Path, time::Duration};
use rusqlite::{params, ErrorCode, Params, Row};
use super::{AuthError, AuthResult};

impl From<rusqlite::Error> for AuthError {
    fn from (e: rusqlite::Error)->Self { AuthError::Db( e.to_string()) }
}

const SCHEMA: &[&'static str] = &[
    r#"create table if not exists users (
        id integer primary key not null,
        name text not null unique,
        roles text not null default '',
        created integer not null,
        expires integer,
        disabled integer not null default 0,
        epoch integer not null default 0,
        webauthn_id text not null
    )"#,
    r#"create table if not exists credentials (
        id integer primary key not null,
        user_id integer not null references users(id) on delete cascade,
        kind text not null,
        label text,
        data text not null,
        created integer not null,
        last_used integer
    )"#,
    r#"create table if not exists invites (
        token_hash text primary key not null,
        user_id integer not null references users(id) on delete cascade,
        expires integer not null
    )"#,
    r#"create table if not exists sessions (
        token_hash text primary key not null,
        user_id integer not null references users(id) on delete cascade,
        epoch integer not null,
        created integer not null,
        expires integer not null,
        remote text
    )"#,
];

#[derive(Debug,Clone,PartialEq)]
pub struct UserRecord {
    pub id: i64,
    pub name: String,
    pub roles: String,          // comma separated role names
    pub created: i64,           // epoch secs
    pub expires: Option<i64>,   // epoch secs, None if account does not expire
    pub disabled: bool,
    pub epoch: i64,             // incremented to invalidate all sessions of this user
    pub webauthn_id: String,    // random UUID used as WebAuthn user handle
}

impl UserRecord {
    fn from_row (row: &Row)->AuthResult<Self> {
        Ok( UserRecord {
            id: row.get("id")?,
            name: row.get("name")?,
            roles: row.get("roles")?,
            created: row.get("created")?,
            expires: row.get("expires")?,
            disabled: row.get::<_,i64>("disabled")? != 0,
            epoch: row.get("epoch")?,
            webauthn_id: row.get("webauthn_id")?,
        })
    }

    pub fn is_active (&self, now: i64)->bool {
        !self.disabled && self.expires.map( |e| e > now).unwrap_or(true)
    }
}

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum CredentialKind { Passkey, Totp, Password }

impl CredentialKind {
    pub fn as_str (&self)->&'static str {
        match self { CredentialKind::Passkey => "passkey", CredentialKind::Totp => "totp", CredentialKind::Password => "password" }
    }
    pub fn parse (s: &str)->AuthResult<Self> {
        match s {
            "passkey" => Ok(CredentialKind::Passkey),
            "totp" => Ok(CredentialKind::Totp),
            "password" => Ok(CredentialKind::Password),
            _ => Err( AuthError::InvalidInput( format!("unknown credential kind '{s}'")))
        }
    }
}

#[derive(Debug,Clone)]
pub struct CredentialRecord {
    pub id: i64,
    pub user_id: i64,
    pub kind: CredentialKind,
    pub label: Option<String>,
    pub data: String,           // kind specific (passkey JSON, TOTP JSON, password hash)
    pub created: i64,
    pub last_used: Option<i64>,
}

impl CredentialRecord {
    fn from_row (row: &Row)->AuthResult<Self> {
        Ok( CredentialRecord {
            id: row.get("id")?,
            user_id: row.get("user_id")?,
            kind: CredentialKind::parse( &row.get::<_,String>("kind")?)?,
            label: row.get("label")?,
            data: row.get("data")?,
            created: row.get("created")?,
            last_used: row.get("last_used")?,
        })
    }
}

#[derive(Debug,Clone)]
pub struct SessionRecord {
    pub token_hash: String,
    pub user_id: i64,
    pub epoch: i64,
    pub created: i64,
    pub expires: i64,
    pub remote: Option<String>,
}

impl SessionRecord {
    fn from_row (row: &Row)->AuthResult<Self> {
        Ok( SessionRecord {
            token_hash: row.get("token_hash")?,
            user_id: row.get("user_id")?,
            epoch: row.get("epoch")?,
            created: row.get("created")?,
            expires: row.get("expires")?,
            remote: row.get("remote")?,
        })
    }
}

//--- query helpers (executed within the connection thread)

fn query_all<T,P: Params> (conn: &rusqlite::Connection, sql: &str, params: P, f: fn(&Row)->AuthResult<T>)->AuthResult<Vec<T>> {
    let mut stmt = conn.prepare_cached( sql)?;
    let mut rows = stmt.query( params)?;
    let mut list = Vec::new();
    while let Some(row) = rows.next()? { list.push( f(row)?) }
    Ok(list)
}

fn query_opt<T,P: Params> (conn: &rusqlite::Connection, sql: &str, params: P, f: fn(&Row)->AuthResult<T>)->AuthResult<Option<T>> {
    let mut stmt = conn.prepare_cached( sql)?;
    let mut rows = stmt.query( params)?;
    rows.next()?.map( f).transpose()
}

fn execute<P: Params> (conn: &rusqlite::Connection, sql: &str, params: P)->AuthResult<u64> {
    Ok( conn.prepare_cached( sql)?.execute( params)? as u64)
}

fn is_unique_violation (e: &rusqlite::Error)->bool {
    matches!( e, rusqlite::Error::SqliteFailure( fe, _) if fe.code == ErrorCode::ConstraintViolation)
}

/// the persistent auth data store
#[derive(Clone)]
pub struct AuthStore {
    conn: tokio_rusqlite::Connection,
}

impl std::fmt::Debug for AuthStore {
    fn fmt (&self, f: &mut std::fmt::Formatter<'_>)->std::fmt::Result { write!( f, "AuthStore") }
}

impl AuthStore {
    /// open (and if required create) the database at `path`
    pub async fn open (path: &Path)->AuthResult<Self> {
        if let Some(dir) = path.parent() { std::fs::create_dir_all( dir).map_err( |e| AuthError::Db( format!("cannot create {dir:?}: {e}")))?; }
        let is_new = !path.exists();
        let conn = tokio_rusqlite::Connection::open( path).await
            .map_err( |e| AuthError::Db( format!("cannot open auth db {path:?}: {e}")))?;
        if is_new { restrict_permissions( path); }

        let store = AuthStore{ conn };
        store.call( |conn| {
            conn.query_row( "pragma journal_mode = wal", [], |_| Ok(()))?; // returns the new mode
            conn.busy_timeout( Duration::from_secs(5))?;
            Ok(())
        }).await?;
        store.initialize().await?;
        Ok(store)
    }

    /// in-memory database (for tests)
    pub async fn open_memory ()->AuthResult<Self> {
        let conn = tokio_rusqlite::Connection::open_in_memory().await?;
        let store = AuthStore{ conn };
        store.initialize().await?;
        Ok(store)
    }

    async fn initialize (&self)->AuthResult<()> {
        self.call( |conn| {
            conn.pragma_update( None, "foreign_keys", true)?;
            for stmt in SCHEMA { conn.execute( stmt, [])?; }
            Ok(())
        }).await
    }

    /// execute `f` in the connection thread
    async fn call<R,F> (&self, f: F)->AuthResult<R>
        where F: FnOnce(&mut rusqlite::Connection)->AuthResult<R> + Send + 'static, R: Send + 'static
    {
        self.conn.call( f).await.map_err( |e| match e {
            tokio_rusqlite::Error::Error(e) => e,
            e => AuthError::Db( e.to_string())
        })
    }

    //--- users

    pub async fn add_user (&self, name: &str, roles: &str, expires: Option<i64>, webauthn_id: &str, now: i64)->AuthResult<i64> {
        let (name, roles, webauthn_id) = (name.to_string(), roles.to_string(), webauthn_id.to_string());
        self.call( move |conn| {
            match conn.execute( "insert into users (name, roles, created, expires, webauthn_id) values (?,?,?,?,?)",
                                params![name, roles, now, expires, webauthn_id]) {
                Ok(_) => Ok( conn.last_insert_rowid()),
                Err(e) if is_unique_violation( &e) => Err( AuthError::InvalidInput( format!("user '{name}' already exists"))),
                Err(e) => Err( e.into())
            }
        }).await
    }

    pub async fn user_by_name (&self, name: &str)->AuthResult<Option<UserRecord>> {
        let name = name.to_string();
        self.call( move |conn| query_opt( conn, "select * from users where name = ?", [name], UserRecord::from_row)).await
    }

    pub async fn user (&self, id: i64)->AuthResult<Option<UserRecord>> {
        self.call( move |conn| query_opt( conn, "select * from users where id = ?", [id], UserRecord::from_row)).await
    }

    pub async fn users (&self)->AuthResult<Vec<UserRecord>> {
        self.call( |conn| query_all( conn, "select * from users order by name", [], UserRecord::from_row)).await
    }

    pub async fn set_roles (&self, name: &str, roles: &str)->AuthResult<bool> {
        let (name, roles) = (name.to_string(), roles.to_string());
        self.call( move |conn| Ok( execute( conn, "update users set roles = ? where name = ?", [roles, name])? > 0)).await
    }

    pub async fn set_expires (&self, name: &str, expires: Option<i64>)->AuthResult<bool> {
        let name = name.to_string();
        self.call( move |conn| Ok( execute( conn, "update users set expires = ? where name = ?", params![expires, name])? > 0)).await
    }

    /// disabling a user also invalidates all its sessions
    pub async fn set_disabled (&self, name: &str, disabled: bool)->AuthResult<bool> {
        let name = name.to_string();
        self.call( move |conn| {
            Ok( execute( conn, "update users set disabled = ?, epoch = epoch + 1 where name = ?", params![disabled as i64, name])? > 0)
        }).await
    }

    /// invalidate all sessions of a user
    pub async fn bump_epoch (&self, name: &str)->AuthResult<bool> {
        let name = name.to_string();
        self.call( move |conn| {
            let n = execute( conn, "update users set epoch = epoch + 1 where name = ?", [&name])?;
            execute( conn, "delete from sessions where user_id = (select id from users where name = ?)", [&name])?;
            Ok( n > 0)
        }).await
    }

    /// remove user and all related credentials, invites and sessions
    pub async fn remove_user (&self, name: &str)->AuthResult<bool> {
        let name = name.to_string();
        self.call( move |conn| Ok( execute( conn, "delete from users where name = ?", [name])? > 0)).await
    }

    //--- credentials

    pub async fn add_credential (&self, user_id: i64, kind: CredentialKind, label: Option<&str>, data: &str, now: i64)->AuthResult<i64> {
        let (label, data) = (label.map( |s| s.to_string()), data.to_string());
        self.call( move |conn| {
            execute( conn, "insert into credentials (user_id, kind, label, data, created) values (?,?,?,?,?)",
                     params![user_id, kind.as_str(), label, data, now])?;
            Ok( conn.last_insert_rowid())
        }).await
    }

    pub async fn credentials (&self, user_id: i64, kind: Option<CredentialKind>)->AuthResult<Vec<CredentialRecord>> {
        self.call( move |conn| match kind {
            Some(kind) => query_all( conn, "select * from credentials where user_id = ? and kind = ? order by id",
                                     params![user_id, kind.as_str()], CredentialRecord::from_row),
            None => query_all( conn, "select * from credentials where user_id = ? order by id", [user_id], CredentialRecord::from_row),
        }).await
    }

    pub async fn update_credential (&self, id: i64, data: &str, last_used: i64)->AuthResult<()> {
        let data = data.to_string();
        self.call( move |conn| {
            execute( conn, "update credentials set data = ?, last_used = ? where id = ?", params![data, last_used, id])?;
            Ok(())
        }).await
    }

    pub async fn remove_credentials (&self, user_id: i64, kind: Option<CredentialKind>)->AuthResult<u64> {
        self.call( move |conn| match kind {
            Some(kind) => execute( conn, "delete from credentials where user_id = ? and kind = ?", params![user_id, kind.as_str()]),
            None => execute( conn, "delete from credentials where user_id = ?", [user_id]),
        }).await
    }

    //--- invites

    pub async fn add_invite (&self, token_hash: &str, user_id: i64, expires: i64)->AuthResult<()> {
        let token_hash = token_hash.to_string();
        self.call( move |conn| {
            execute( conn, "insert into invites (token_hash, user_id, expires) values (?,?,?)", params![token_hash, user_id, expires])?;
            Ok(())
        }).await
    }

    /// user id of a valid (unexpired) invite
    pub async fn invite_user (&self, token_hash: &str, now: i64)->AuthResult<Option<i64>> {
        let token_hash = token_hash.to_string();
        self.call( move |conn| {
            query_opt( conn, "select user_id from invites where token_hash = ? and expires > ?", params![token_hash, now],
                       |row| Ok( row.get("user_id")?))
        }).await
    }

    pub async fn remove_invite (&self, token_hash: &str)->AuthResult<bool> {
        let token_hash = token_hash.to_string();
        self.call( move |conn| Ok( execute( conn, "delete from invites where token_hash = ?", [token_hash])? > 0)).await
    }

    pub async fn remove_user_invites (&self, user_id: i64)->AuthResult<u64> {
        self.call( move |conn| execute( conn, "delete from invites where user_id = ?", [user_id])).await
    }

    //--- sessions

    pub async fn add_session (&self, s: &SessionRecord)->AuthResult<()> {
        let s = s.clone();
        self.call( move |conn| {
            execute( conn, "insert into sessions (token_hash, user_id, epoch, created, expires, remote) values (?,?,?,?,?,?)",
                     params![s.token_hash, s.user_id, s.epoch, s.created, s.expires, s.remote])?;
            Ok(())
        }).await
    }

    pub async fn session (&self, token_hash: &str)->AuthResult<Option<SessionRecord>> {
        let token_hash = token_hash.to_string();
        self.call( move |conn| query_opt( conn, "select * from sessions where token_hash = ?", [token_hash], SessionRecord::from_row)).await
    }

    pub async fn remove_session (&self, token_hash: &str)->AuthResult<bool> {
        let token_hash = token_hash.to_string();
        self.call( move |conn| Ok( execute( conn, "delete from sessions where token_hash = ?", [token_hash])? > 0)).await
    }

    pub async fn user_sessions (&self, user_id: i64)->AuthResult<Vec<SessionRecord>> {
        self.call( move |conn| query_all( conn, "select * from sessions where user_id = ? order by created", [user_id], SessionRecord::from_row)).await
    }

    /// remove expired sessions and invites
    pub async fn purge_expired (&self, now: i64)->AuthResult<u64> {
        self.call( move |conn| {
            let n = execute( conn, "delete from sessions where expires <= ?", [now])?;
            let m = execute( conn, "delete from invites where expires <= ?", [now])?;
            Ok( n + m)
        }).await
    }
}

#[cfg(unix)]
fn restrict_permissions (path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions( path, std::fs::Permissions::from_mode( 0o600));
}

#[cfg(not(unix))]
fn restrict_permissions (_path: &Path) {}
