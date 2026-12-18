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

//! SQLite based persistent store for shared items.
//!
//! A [`SharedStore`] is a cheap-to-clone, thread safe handle that can be used from any async context (no actor
//! required). Items are identified by path-like keys (see [`crate::key`]) and have a type name plus a JSON value (see
//! [`crate::value`]). The database is a normal SQLite file that can also be processed by external tools (e.g.
//! `sqlite3`), all modifications (including external ones) are recorded by triggers in the `changes` table and published
//! to [`SharedStore::subscribe`] receivers.
//!
//! The high level API (`get`, `set`, `query`, ..) hides SQL. The low level API ([`SharedStore::connection`]) exposes
//! the underlying [`tokio_rusqlite::Connection`] - clients that modify items through it should call
//! [`SharedStore::notify_changes`] afterwards to publish changes without poll delay.

use std::{collections::BTreeMap, fs, path::{Path, PathBuf}, sync::{Arc, Mutex, Weak}, time::Duration};
use serde::{Serialize, Deserialize};
use serde_json::Value;
use rusqlite::{params, params_from_iter, types::ToSql, OptionalExtension, Row};
use tokio::sync::broadcast;
use chrono::{DateTime, Utc};
use odin_build::pkg_data_dir;
use odin_common::datetime::{deserialize_duration, serialize_duration};
use crate::{
    errors::{OdinShareError, Result},
    key::{canonical_key, canonical_prefix, KeyPattern},
    value::{check_value, GeoBounds, ShareValue},
};

pub const ITEMS_TABLE: &str = "items";
pub const CHANGES_TABLE: &str = "changes";

/// current schema version (stored as `PRAGMA user_version`)
pub const SCHEMA_VERSION: i64 = 1;

const MS_NOW: &str = "(cast((julianday('now') - 2440587.5) * 86400000 as integer))";

fn schema_v1 ()->String {
    format!( r#"
        create table items (
            id integer primary key,
            key text not null unique,
            type text not null,
            data text not null check (json_valid(data)),
            comment text,
            owner text,
            created integer not null default {MS_NOW},
            modified integer not null default {MS_NOW},
            west real, south real, east real, north real
        );
        create index items_type on items(type);
        create index items_modified on items(modified);

        create table changes (
            seq integer primary key autoincrement,
            key text not null,
            type text not null,
            op text not null,
            time integer not null default {MS_NOW}
        );

        create trigger items_insert after insert on items begin
            insert into changes(key,type,op) values (new.key, new.type, 'set');
        end;
        create trigger items_update after update on items begin
            insert into changes(key,type,op) select old.key, old.type, 'remove' where old.key <> new.key;
            insert into changes(key,type,op) values (new.key, new.type, 'set');
        end;
        create trigger items_delete after delete on items begin
            insert into changes(key,type,op) values (old.key, old.type, 'remove');
        end;
    "#)
}

//--- configuration

#[derive(Debug,Clone,Serialize,Deserialize)]
#[serde(default)]
pub struct SharedStoreConfig {
    /// database file. Relative paths are resolved against the `odin_share` data dir
    pub db: PathBuf,

    /// optional JSON file (`{ <key>: { type, data, comment?, owner? }, .. }`) that is imported if the db is new.
    /// Relative paths are resolved against the `odin_share` data dir
    pub import: Option<PathBuf>,

    /// interval in which we check for (external) changes and prune the change log
    #[serde(deserialize_with="deserialize_duration", serialize_with="serialize_duration")]
    pub change_poll_interval: Duration,

    /// how long change records are kept in the db
    #[serde(deserialize_with="deserialize_duration", serialize_with="serialize_duration")]
    pub max_change_age: Duration,

    /// capacity of the change broadcast queue (slow subscribers get a `Lagged` error if exceeded)
    pub change_queue: usize,
}

impl Default for SharedStoreConfig {
    fn default()->Self {
        SharedStoreConfig {
            db: PathBuf::from("shared_items.db"),
            import: None,
            change_poll_interval: Duration::from_secs(2),
            max_change_age: Duration::from_secs(24*60*60),
            change_queue: 1024,
        }
    }
}

impl SharedStoreConfig {
    pub fn with_db (db: impl Into<PathBuf>)->Self { SharedStoreConfig { db: db.into(), ..Default::default() } }

    pub fn db_path (&self)->PathBuf { resolve_data_path( &self.db) }
    pub fn import_path (&self)->Option<PathBuf> { self.import.as_ref().map( |p| resolve_data_path(p)) }
}

fn resolve_data_path (p: &Path)->PathBuf {
    if p.is_absolute() { p.to_path_buf() } else { pkg_data_dir!().join(p) }
}

//--- items

/// optional item meta data
#[derive(Debug,Clone,Default,PartialEq,Serialize,Deserialize)]
pub struct ItemMeta {
    pub comment: Option<String>,
    pub owner: Option<String>,
}

impl ItemMeta {
    pub fn new (comment: Option<String>, owner: Option<String>)->Self { ItemMeta { comment, owner } }
    pub fn comment (comment: impl ToString)->Self { ItemMeta { comment: Some(comment.to_string()), owner: None } }
    pub fn owner (owner: impl ToString)->Self { ItemMeta { comment: None, owner: Some(owner.to_string()) } }
}

/// a stored item. Times are epoch milliseconds
#[derive(Debug,Clone,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="camelCase")]
pub struct SharedItem<T> {
    pub key: String,
    #[serde(rename="type")]
    pub item_type: String,
    pub data: T,
    #[serde(skip_serializing_if="Option::is_none", default)]
    pub comment: Option<String>,
    #[serde(skip_serializing_if="Option::is_none", default)]
    pub owner: Option<String>,
    pub created: i64,
    pub modified: i64,
}

/// an item with untyped (JSON) data
pub type RawItem = SharedItem<Value>;

impl<T> SharedItem<T> {
    pub fn created_time (&self)->DateTime<Utc> { DateTime::from_timestamp_millis( self.created).unwrap_or_default() }
    pub fn modified_time (&self)->DateTime<Utc> { DateTime::from_timestamp_millis( self.modified).unwrap_or_default() }
}

impl RawItem {
    fn from_row (row: &Row)->Result<Self> {
        let data: String = row.get("data")?;
        Ok( SharedItem {
            key: row.get("key")?,
            item_type: row.get("type")?,
            data: serde_json::from_str( &data)?,
            comment: row.get("comment")?,
            owner: row.get("owner")?,
            created: row.get("created")?,
            modified: row.get("modified")?,
        })
    }

    /// convert into a typed item, checking the type name
    pub fn into_typed<T: ShareValue> (self)->Result<SharedItem<T>> {
        if T::TYPE_NAME != Value::TYPE_NAME && self.item_type != T::TYPE_NAME {
            return Err( OdinShareError::InvalidValue( format!("item '{}' is a {} not a {}", self.key, self.item_type, T::TYPE_NAME)))
        }
        Ok( SharedItem {
            data: serde_json::from_value( self.data)?,
            key: self.key, item_type: self.item_type, comment: self.comment, owner: self.owner, created: self.created, modified: self.modified
        })
    }
}

/// node in the key hierarchy as returned by [`SharedStore::children`]
#[derive(Debug,Clone,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="camelCase")]
pub struct PathNode {
    /// last key element
    pub name: String,
    /// full key path of this node
    pub path: String,
    /// number of items at or below this node
    pub n_items: usize,
    /// type of the item stored at exactly this path (if any)
    #[serde(skip_serializing_if="Option::is_none", default)]
    pub item_type: Option<String>,
}

//--- changes

#[derive(Debug,Clone,Copy,PartialEq,Eq,Serialize,Deserialize)]
#[serde(rename_all="lowercase")]
pub enum ChangeOp { Set, Remove }

/// a change record (published to subscribers)
#[derive(Debug,Clone,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="camelCase")]
pub struct Change {
    pub seq: i64,
    pub key: String,
    #[serde(rename="type")]
    pub item_type: String,
    pub op: ChangeOp,
    pub time: i64,
}

//--- queries

/// item query. All set constraints have to be satisfied
#[derive(Debug,Clone,Default,PartialEq,Serialize,Deserialize)]
#[serde(rename_all="camelCase",default)]
pub struct Query {
    /// key pattern (see [`crate::key`])
    pub key: Option<String>,
    /// accepted type names (all if empty)
    pub types: Vec<String>,
    /// geographic bounds the item bounds have to intersect (only matches geo items)
    pub bbox: Option<GeoBounds>,
    /// only items modified after this epoch millis
    pub modified_after: Option<i64>,
    /// max number of returned items
    pub limit: Option<usize>,
}

impl Query {
    pub fn all ()->Self { Query::default() }
    pub fn key (pattern: impl ToString)->Self { Query { key: Some(pattern.to_string()), ..Default::default() } }

    pub fn with_type (mut self, type_name: impl ToString)->Self { self.types.push( type_name.to_string()); self }
    pub fn of_type<T: ShareValue> (self)->Self { self.with_type( T::TYPE_NAME) }
    pub fn within (mut self, bbox: GeoBounds)->Self { self.bbox = Some(bbox); self }
    pub fn modified_after (mut self, epoch_millis: i64)->Self { self.modified_after = Some(epoch_millis); self }
    pub fn limit (mut self, n: usize)->Self { self.limit = Some(n); self }

    pub fn key_pattern (&self)->Result<Option<KeyPattern>> {
        self.key.as_ref().map( |k| KeyPattern::new(k)).transpose()
    }

    /// check if a change could affect the result of this query (only checks key and type, bounds have to be checked
    /// by re-querying the item)
    pub fn matches_change (&self, pattern: Option<&KeyPattern>, change: &Change)->bool {
        (self.types.is_empty() || self.types.iter().any( |t| *t == change.item_type))
            && pattern.map( |p| p.matches( &change.key)).unwrap_or(true)
    }

    /// SQL `where` clause (including the `where`, empty if unconstrained) and its parameters
    fn sql_where (&self)->Result<(String,Vec<Box<dyn ToSql + Send>>)> {
        let mut conds: Vec<String> = Vec::new();
        let mut params: Vec<Box<dyn ToSql + Send>> = Vec::new();

        if let Some(pattern) = self.key_pattern()? {
            conds.push( pattern.sql_condition("key"));
            for g in pattern.globs() { params.push( Box::new( g.clone())) }
        }
        if !self.types.is_empty() {
            let ph: Vec<&str> = self.types.iter().map( |_| "?").collect();
            conds.push( format!("type in ({})", ph.join(",")));
            for t in &self.types { params.push( Box::new( t.clone())) }
        }
        if let Some(b) = &self.bbox {
            conds.push( "west <= ? and east >= ? and south <= ? and north >= ?".to_string());
            for v in [b.east, b.west, b.north, b.south] { params.push( Box::new(v)) }
        }
        if let Some(t) = self.modified_after {
            conds.push( "modified > ?".to_string());
            params.push( Box::new(t));
        }

        let clause = if conds.is_empty() { String::new() } else { format!(" where {}", conds.join(" and ")) };
        Ok( (clause, params))
    }
}

//--- the store

struct Notifier {
    last_seq: Mutex<i64>,
    tx: broadcast::Sender<Change>,
}

impl Notifier {
    /// publish all changes after our last seen seq. Executed in the connection thread
    fn publish (&self, conn: &rusqlite::Connection)->Result<usize> {
        let mut last_seq = self.last_seq.lock().unwrap();
        let mut stmt = conn.prepare_cached( "select seq,key,type,op,time from changes where seq > ? order by seq")?;
        let mut rows = stmt.query( [*last_seq])?;
        let mut n = 0;
        while let Some(row) = rows.next()? {
            let op: String = row.get(3)?;
            let change = Change {
                seq: row.get(0)?,
                key: row.get(1)?,
                item_type: row.get(2)?,
                op: if op == "remove" { ChangeOp::Remove } else { ChangeOp::Set },
                time: row.get(4)?
            };
            *last_seq = change.seq;
            let _ = self.tx.send( change); // no receivers is not an error
            n += 1;
        }
        Ok(n)
    }
}

struct Inner {
    conn: tokio_rusqlite::Connection,
    notifier: Arc<Notifier>,
    path: PathBuf,
}

/// thread safe handle for a SQLite based shared item store. Clones refer to the same store
#[derive(Clone)]
pub struct SharedStore {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for SharedStore {
    fn fmt (&self, f: &mut std::fmt::Formatter<'_>)->std::fmt::Result {
        f.debug_struct("SharedStore").field("path", &self.inner.path).finish()
    }
}

impl SharedStore {
    /// open (and if necessary create, migrate and populate) the store specified by `config`. Note this has to be called
    /// from within a tokio runtime since it spawns the change poll task
    pub async fn open (config: &SharedStoreConfig)->Result<Self> {
        let path = config.db_path();
        let is_new = !path.exists();
        let store = Self::open_db( &path, config).await?;

        if is_new {
            if let Some(import) = config.import_path() {
                if import.is_file() {
                    let n = store.import_json( &import).await?;
                    println!("imported {n} shared items from {import:?} into {path:?}");
                } else {
                    odin_common::report_config_error( format!("shared item import file {import:?} not found"));
                }
            }
        }
        Ok(store)
    }

    /// open the store at the given path with default config values
    pub async fn open_path (path: impl AsRef<Path>)->Result<Self> {
        let path = path.as_ref();
        Self::open_db( path, &SharedStoreConfig::with_db(path)).await
    }

    async fn open_db (path: &Path, config: &SharedStoreConfig)->Result<Self> {
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                fs::create_dir_all( dir).map_err( |e| OdinShareError::Db( format!("cannot create dir {dir:?}: {e}")))?;
            }
        }
        let conn = tokio_rusqlite::Connection::open( path).await
            .map_err( |e| OdinShareError::Db( format!("cannot open shared item db {path:?}: {e}")))?;

        let last_seq = conn.call( |conn| -> Result<i64> {
            conn.query_row( "pragma journal_mode = wal", [], |_| Ok(()))?;
            conn.busy_timeout( Duration::from_secs(5))?;
            migrate( conn)?;
            Ok( conn.query_row( "select coalesce(max(seq),0) from changes", [], |r| r.get(0))?)
        }).await.map_err( |e| match OdinShareError::from(e) {
            OdinShareError::Db(msg) => OdinShareError::Db( format!("cannot initialize shared item db {path:?}: {msg}")),
            e => e
        })?;

        let (tx,_) = broadcast::channel( config.change_queue.max(1));
        let notifier = Arc::new( Notifier { last_seq: Mutex::new(last_seq), tx });
        let inner = Arc::new( Inner { conn, notifier, path: path.to_path_buf() });

        spawn_poll_task( Arc::downgrade(&inner), config.change_poll_interval, config.max_change_age);
        Ok( SharedStore { inner })
    }

    pub fn path (&self)->&Path { &self.inner.path }

    /// receiver for change notifications
    pub fn subscribe (&self)->broadcast::Receiver<Change> { self.inner.notifier.tx.subscribe() }

    //--- low level API

    /// the underlying connection (use [`SharedStore::call`] to execute closures that also publish changes)
    pub fn connection (&self)->&tokio_rusqlite::Connection { &self.inner.conn }

    /// execute `f` in the connection thread and publish resulting changes afterwards
    pub async fn call<R,F> (&self, f: F)->Result<R>
        where F: FnOnce(&mut rusqlite::Connection)->Result<R> + Send + 'static, R: Send + 'static
    {
        let notifier = self.inner.notifier.clone();
        Ok( self.inner.conn.call( move |conn| {
            let res = f(conn);
            notifier.publish( conn)?;
            res
        }).await?)
    }

    /// publish pending changes (e.g. after modifications through [`SharedStore::connection`])
    pub async fn notify_changes (&self)->Result<usize> {
        let notifier = self.inner.notifier.clone();
        Ok( self.inner.conn.call( move |conn| notifier.publish(conn)).await?)
    }

    //--- high level API

    /// get item with given key and type `T` (use `serde_json::Value` for any type). Returns `Ok(None)` if there is no
    /// such item and an `InvalidValue` error if it has a different type
    pub async fn get<T: ShareValue> (&self, key: &str)->Result<Option<SharedItem<T>>> {
        self.get_raw( key).await?.map( |item| item.into_typed()).transpose()
    }

    /// get just the value of an item
    pub async fn get_value<T: ShareValue> (&self, key: &str)->Result<Option<T>> {
        Ok( self.get::<T>( key).await?.map( |item| item.data))
    }

    pub async fn get_raw (&self, key: &str)->Result<Option<RawItem>> {
        let key = canonical_key( key)?;
        self.call( move |conn| {
            let mut stmt = conn.prepare_cached( "select * from items where key = ?")?;
            let mut rows = stmt.query( [&key])?;
            match rows.next()? {
                Some(row) => Ok( Some( RawItem::from_row(row)?)),
                None => Ok(None)
            }
        }).await
    }

    /// store (insert or replace) a typed value
    pub async fn set<T: ShareValue> (&self, key: &str, value: &T, meta: ItemMeta)->Result<()> {
        self.set_raw( key, T::TYPE_NAME, serde_json::to_value( value)?, meta, true).await
    }

    /// store a typed value, failing with `KeyExists` if there already is an item for `key`
    pub async fn create<T: ShareValue> (&self, key: &str, value: &T, meta: ItemMeta)->Result<()> {
        self.set_raw( key, T::TYPE_NAME, serde_json::to_value( value)?, meta, false).await
    }

    /// store an untyped value. Values of known types are checked. If `overwrite` is false the operation fails with a
    /// `KeyExists` error if there already is an item for `key`
    pub async fn set_raw (&self, key: &str, type_name: &str, data: Value, meta: ItemMeta, overwrite: bool)->Result<()> {
        let key = canonical_key( key)?;
        let bounds = check_value( type_name, &data)?;
        let type_name = type_name.to_string();
        let data = serde_json::to_string( &data)?;
        let now = Utc::now().timestamp_millis();
        let (w,s,e,n) = bounds.map( |b| (Some(b.west),Some(b.south),Some(b.east),Some(b.north))).unwrap_or_default();

        self.call( move |conn| {
            let sql = if overwrite {
                "insert into items (key,type,data,comment,owner,created,modified,west,south,east,north) values (?1,?2,?3,?4,?5,?6,?6,?7,?8,?9,?10)
                 on conflict(key) do update set type=excluded.type, data=excluded.data, comment=excluded.comment, owner=excluded.owner,
                 modified=excluded.modified, west=excluded.west, south=excluded.south, east=excluded.east, north=excluded.north"
            } else {
                "insert into items (key,type,data,comment,owner,created,modified,west,south,east,north) values (?1,?2,?3,?4,?5,?6,?6,?7,?8,?9,?10)"
            };
            conn.prepare_cached( sql)?
                .execute( params![key, type_name, data, meta.comment, meta.owner, now, w, s, e, n])
                .map_err( |err| if is_unique_violation(&err) { OdinShareError::KeyExists( key.clone()) } else { err.into() })?;
            Ok(())
        }).await
    }

    /// get typed items matching `query` (the type constraint is set to `T` unless it is `serde_json::Value`)
    pub async fn query<T: ShareValue> (&self, query: &Query)->Result<Vec<SharedItem<T>>> {
        let mut query = query.clone();
        if T::TYPE_NAME != Value::TYPE_NAME { query.types = vec![T::TYPE_NAME.to_string()] }
        self.query_raw( &query).await?.into_iter().map( |item| item.into_typed()).collect()
    }

    /// get untyped items matching `query`, ordered by key
    pub async fn query_raw (&self, query: &Query)->Result<Vec<RawItem>> {
        let (clause, params) = query.sql_where()?;
        let limit = query.limit.map( |n| format!(" limit {n}")).unwrap_or_default();
        let sql = format!("select * from items{clause} order by key{limit}");

        self.call( move |conn| {
            let mut stmt = conn.prepare_cached( &sql)?;
            let mut rows = stmt.query( params_from_iter( params.iter()))?;
            let mut list = Vec::new();
            while let Some(row) = rows.next()? { list.push( RawItem::from_row(row)?) }
            Ok(list)
        }).await
    }

    /// number of items matching `query`
    pub async fn count (&self, query: &Query)->Result<usize> {
        let (clause, params) = query.sql_where()?;
        let sql = format!("select count(*) from items{clause}");
        self.call( move |conn| {
            let n: i64 = conn.prepare_cached( &sql)?.query_row( params_from_iter( params.iter()), |r| r.get(0))?;
            Ok( n as usize)
        }).await
    }

    /// the direct child nodes of `prefix` (use "" for the root), ordered by name. This is used to lazily walk the key
    /// hierarchy without loading items
    pub async fn children (&self, prefix: &str)->Result<Vec<PathNode>> {
        let prefix = canonical_prefix( prefix)?;
        let (pattern, path_prefix) = if prefix.is_empty() { ("*".to_string(), String::new()) } else { (format!("{prefix}/*"), format!("{prefix}/")) };
        let offset = path_prefix.chars().count() as i64 + 1;

        self.call( move |conn| {
            let mut stmt = conn.prepare_cached(
                "select name, count(*), max(case when instr(rest,'/') = 0 then type end) from (
                    select case when instr(rest,'/') > 0 then substr(rest, 1, instr(rest,'/') - 1) else rest end as name, rest, type
                    from (select substr(key, ?1) as rest, type from items where key glob ?2)
                 ) group by name order by name")?;
            let mut rows = stmt.query( params![offset, pattern])?;
            let mut list = Vec::new();
            while let Some(row) = rows.next()? {
                let name: String = row.get(0)?;
                let n: i64 = row.get(1)?;
                list.push( PathNode { path: format!("{path_prefix}{name}"), name, n_items: n as usize, item_type: row.get(2)? });
            }
            Ok(list)
        }).await
    }

    /// remove item with given key, returning true if there was one
    pub async fn remove (&self, key: &str)->Result<bool> {
        let key = canonical_key( key)?;
        self.call( move |conn| Ok( conn.prepare_cached( "delete from items where key = ?")?.execute( [key])? > 0)).await
    }

    /// remove all items matching `query`, returning the number of removed items
    pub async fn remove_matching (&self, query: &Query)->Result<usize> {
        let (clause, params) = query.sql_where()?;
        let sql = format!("delete from items{clause}");
        self.call( move |conn| Ok( conn.prepare_cached( &sql)?.execute( params_from_iter( params.iter()))?)).await
    }

    //--- JSON import/export

    /// import items from a JSON file with format `{ <key>: { type, data, comment?, owner? }, .. }` (the format of the
    /// legacy `shared_items.json`), replacing existing items with the same keys. Invalid entries are reported and
    /// skipped. Returns the number of imported items
    pub async fn import_json (&self, path: &Path)->Result<usize> {
        let text = fs::read_to_string( path)?;
        let map: serde_json::Map<String,Value> = serde_json::from_str( &text)
            .map_err( |e| OdinShareError::InvalidValue( format!("invalid shared items file {path:?}: {e}")))?;

        let mut n = 0;
        for (key, entry) in map {
            match self.import_entry( &key, entry).await {
                Ok(()) => n += 1,
                Err(e) => eprintln!("skipping shared item '{key}' from {path:?}: {e}")
            }
        }
        Ok(n)
    }

    async fn import_entry (&self, key: &str, entry: Value)->Result<()> {
        let Value::Object(mut o) = entry else { return Err( OdinShareError::InvalidValue( "not an object".into())) };
        let mut type_name = o.get("type").and_then(|v| v.as_str()).ok_or_else( || OdinShareError::InvalidValue("no type".into()))?.to_string();
        let mut data = o.remove("data").ok_or_else( || OdinShareError::InvalidValue("no data".into()))?;
        let str_field = |o: &serde_json::Map<String,Value>, k: &str| o.get(k).and_then(|v| v.as_str()).map(|s| s.to_string());
        let meta = ItemMeta::new( str_field( &o, "comment"), str_field( &o, "owner"));

        match type_name.as_str() { // legacy types
            "U64" => type_name = "I64".to_string(),
            "Json" => if let Value::String(s) = &data { if let Ok(v) = serde_json::from_str( s) { data = v } },
            _ => {}
        }
        self.set_raw( key, &type_name, data, meta, true).await
    }

    /// export all items matching `query` into a JSON file that can be read by [`SharedStore::import_json`]
    pub async fn export_json (&self, path: &Path, query: &Query)->Result<usize> {
        let items = self.query_raw( query).await?;
        let mut map: BTreeMap<String,Value> = BTreeMap::new();
        for item in &items {
            let mut o = serde_json::Map::new();
            o.insert( "type".into(), Value::String( item.item_type.clone()));
            if let Some(c) = &item.comment { o.insert( "comment".into(), Value::String( c.clone())); }
            if let Some(ow) = &item.owner { o.insert( "owner".into(), Value::String( ow.clone())); }
            o.insert( "data".into(), item.data.clone());
            map.insert( item.key.clone(), Value::Object(o));
        }
        fs::write( path, serde_json::to_string_pretty( &map)?)?;
        Ok( items.len())
    }
}

fn is_unique_violation (e: &rusqlite::Error)->bool {
    matches!( e, rusqlite::Error::SqliteFailure( err, _) if err.code == rusqlite::ErrorCode::ConstraintViolation)
}

/// bring the db schema up to [`SCHEMA_VERSION`]
fn migrate (conn: &mut rusqlite::Connection)->Result<()> {
    let version: i64 = conn.query_row( "pragma user_version", [], |r| r.get(0))?;
    if version > SCHEMA_VERSION {
        return Err( OdinShareError::Db( format!("db schema version {version} is newer than supported version {SCHEMA_VERSION}")))
    }
    if version < 1 {
        let tx = conn.transaction()?;
        tx.execute_batch( &schema_v1())?;
        tx.pragma_update( None, "user_version", 1)?;
        tx.commit()?;
    }
    // future migrations go here (`if version < 2 {..}`)
    Ok(())
}

/// periodically publish external changes and prune the change log. Terminates when the store is dropped
fn spawn_poll_task (inner: Weak<Inner>, interval: Duration, max_age: Duration) {
    let max_age_ms = max_age.as_millis() as i64;
    tokio::spawn( async move {
        let mut timer = tokio::time::interval( interval.max( Duration::from_millis(10)));
        timer.set_missed_tick_behavior( tokio::time::MissedTickBehavior::Delay);
        timer.tick().await; // first tick is immediate
        let mut n_ticks: u64 = 0;
        loop {
            timer.tick().await;
            let Some(inner) = inner.upgrade() else { break };
            let notifier = inner.notifier.clone();
            let prune = n_ticks % 30 == 0;
            let res = inner.conn.call( move |conn| -> Result<()> {
                notifier.publish( conn)?;
                if prune {
                    let cutoff = Utc::now().timestamp_millis() - max_age_ms;
                    conn.execute( "delete from changes where time < ?", [cutoff])?;
                }
                Ok(())
            }).await;
            drop(inner);
            match res {
                Ok(()) => {}
                Err(tokio_rusqlite::Error::ConnectionClosed) | Err(tokio_rusqlite::Error::Close(_)) => break,
                Err(e) => eprintln!("shared store change poll failed: {e}")
            }
            n_ticks += 1;
        }
    });
}

/// read a single optional value from the db (low level helper)
pub fn query_opt<T: rusqlite::types::FromSql> (conn: &rusqlite::Connection, sql: &str, params: impl rusqlite::Params)->Result<Option<T>> {
    Ok( conn.query_row( sql, params, |r| r.get(0)).optional()?)
}
