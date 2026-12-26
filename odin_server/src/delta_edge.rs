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

//! a *delta edge server* publishes temporally sparse data products (e.g. satellite hotspots) as immutable chunks
//! that clients retrieve with a two stage protocol:
//!
//! 1. **manifest query** - `GET /<name>/<product>/manifest?from=<date>&to=<date>&since=<seq>&epoch=<epoch>`
//!    returns the [`Manifest`] of partitions (e.g. overpasses) that changed after the client cursor (`since`).
//!    Each partition has a [`PartitionState`] (pending, partial, complete, expired), estimated update times and the
//!    keys of its new chunks. If nothing changed the server responds with `304 Not Modified`. All responses have a
//!    `Retry-After` header that tells clients when to query again
//! 2. **content query** - `GET /<name>/<product>/data/<key>` serves the (immutable, client independent) chunk files
//!    as static files with `Cache-Control: immutable`
//!
//! Chunks are either deltas (items added since the last chunk of the partition) or snapshots (replacing all previous
//! items of the partition, e.g. if items were changed or removed). Deltas and snapshots are computed by the server
//! from the complete item sets of partitions it gets from publishers ([`UpdatePartition`]), i.e. publishers don't
//! have to keep track of what they already published.
//!
//! The product state (index) is persisted so that server restarts do not invalidate client cursors. Each product
//! store has an `epoch` (creation time) - if a store is re-created clients get a `reset` flag and reload all data

#![allow(unused)]

use std::{
    collections::{HashMap, HashSet}, fs, io, path::{Path, PathBuf}, sync::{Arc, RwLock}, time::Duration
};
use axum::{
    Router, body::Body,
    extract::{Path as AxumPath, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::task::{AbortHandle, JoinHandle};
use tower_http::{services::ServeDir, set_header::SetResponseHeaderLayer};

use odin_actor::prelude::*;
use odin_common::{datetime::{self, deserialize_duration, serialize_duration, secs}, net::{ApiKey, WithApiKey}};

use crate::{ServerConfig, spawn_server_task, errors::{OdinServerError, OdinServerResult, op_failed}};

type Result<T> = OdinServerResult<T>;

/// name of the persisted product index file (in the product directory)
pub const INDEX_FILE: &str = "index.json";

/// name of the product sub-directory that holds the chunk files (this is what the content route serves)
pub const DATA_DIR: &str = "data";

const PRUNE_TIMER_ID: i64 = 1;

//--- config

#[derive(Debug,Clone,Serialize,Deserialize)]
#[serde(default)]
pub struct DeltaEdgeConfig {
    /// partitions (and their chunk files) are removed if their end is older than this
    #[serde(serialize_with = "serialize_duration", deserialize_with = "deserialize_duration")]
    pub max_age: Duration,

    /// lower bound for `Retry-After` hints
    #[serde(serialize_with = "serialize_duration", deserialize_with = "deserialize_duration")]
    pub min_retry_after: Duration,

    /// upper bound (and default if there are no estimates) for `Retry-After` hints
    #[serde(serialize_with = "serialize_duration", deserialize_with = "deserialize_duration")]
    pub max_retry_after: Duration,

    /// interval in which we check for partitions to prune
    #[serde(serialize_with = "serialize_duration", deserialize_with = "deserialize_duration")]
    pub prune_interval: Duration,
}

impl Default for DeltaEdgeConfig {
    fn default()->Self {
        DeltaEdgeConfig {
            max_age: Duration::from_secs( 10*24*3600),
            min_retry_after: Duration::from_secs( 60),
            max_retry_after: Duration::from_secs( 3600),
            prune_interval: Duration::from_secs( 3600),
        }
    }
}

//--- public protocol types (manifest)

/// processing state of a partition. Partitions that are not yet observed are only reported through the
/// `next_partition` estimate of the [`Manifest`]
#[derive(Debug,Clone,Copy,PartialEq,Eq,Serialize,Deserialize)]
#[serde(rename_all="lowercase")]
pub enum PartitionState {
    /// observed but no data processed yet
    Pending,
    /// some data available, server still processing (more chunks to come)
    Partial,
    /// all data available (chunks can still be replaced by snapshots, e.g. for reclassification)
    Complete,
    /// server gave up processing (e.g. input data not available within max processing time)
    Expired,
}

impl PartitionState {
    pub fn is_final (&self)->bool { matches!( self, PartitionState::Complete | PartitionState::Expired) }
}

#[derive(Debug,Clone,Copy,PartialEq,Eq,Serialize,Deserialize)]
#[serde(rename_all="lowercase")]
pub enum ChunkKind {
    /// items added since the previous chunk of the partition
    Delta,
    /// complete item set of the partition, replaces all previous chunks
    Snapshot,
}

#[derive(Debug,Clone,PartialEq,Serialize,Deserialize)]
pub struct ChunkInfo {
    /// path of the chunk file relative to the product data route
    pub key: String,
    pub seq: u64,
    pub kind: ChunkKind,
    /// number of items in the chunk
    pub n: usize,
    pub date: DateTime<Utc>,
}

#[derive(Debug,Clone,PartialEq,Serialize,Deserialize)]
pub struct Progress {
    pub done: usize,
    pub expected: Option<usize>,
}

#[derive(Debug,Clone,PartialEq,Serialize,Deserialize)]
pub struct PartitionInfo {
    /// partition id - has to be a valid filename (alphanumeric chars, '-', '_' and '.')
    pub id: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    /// product specific partition data (e.g. satellite id)
    #[serde(default, skip_serializing_if="Option::is_none")]
    pub meta: Option<serde_json::Value>,

    pub state: PartitionState,
    /// product sequence number of the last change of this partition
    pub seq: u64,
    #[serde(default, skip_serializing_if="Option::is_none")]
    pub progress: Option<Progress>,
    /// estimated time of the next change (for pending and partial partitions)
    #[serde(default, skip_serializing_if="Option::is_none")]
    pub next_update: Option<DateTime<Utc>>,
    /// current chunks of the partition (starting with the last snapshot). Manifests only include chunks that are
    /// newer than the client cursor
    pub chunks: Vec<ChunkInfo>,
}

impl PartitionInfo {
    pub fn overlaps (&self, from: Option<DateTime<Utc>>, to: Option<DateTime<Utc>>)->bool {
        from.map( |d| self.end >= d).unwrap_or(true) && to.map( |d| self.start <= d).unwrap_or(true)
    }
}

/// the stage 1 response
#[derive(Debug,Clone,PartialEq,Serialize,Deserialize)]
pub struct Manifest {
    pub product: String,
    /// creation time (epoch millis) of the product store. Changes if the store is re-created
    pub epoch: i64,
    /// current product sequence number (the client cursor for the next query)
    pub seq: u64,
    pub now: DateTime<Utc>,
    /// set if the client cursor is not valid anymore (different epoch or future seq) - clients have to drop their
    /// data and use this manifest as a full update
    pub reset: bool,
    /// estimated time when the next partition becomes available
    #[serde(default, skip_serializing_if="Option::is_none")]
    pub next_partition: Option<DateTime<Utc>>,
    /// suggested time (in seconds) until the next query (also sent as `Retry-After` header)
    pub retry_after: u64,
    pub partitions: Vec<PartitionInfo>,
}

impl Manifest {
    pub fn etag (&self)->String { etag( self.epoch, self.seq) }
}

fn etag (epoch: i64, seq: u64)->String { format!("\"{epoch}-{seq}\"") }

/// stage 1 query parameters
#[derive(Debug,Clone,Default,Serialize,Deserialize)]
pub struct ManifestQuery {
    /// only partitions that end at or after this date
    pub from: Option<DateTime<Utc>>,
    /// only partitions that start at or before this date
    pub to: Option<DateTime<Utc>>,
    /// client cursor (the `seq` of the last processed manifest) - only partitions/chunks that changed after this
    pub since: Option<u64>,
    /// epoch of the last processed manifest
    pub epoch: Option<i64>,
}

//--- publisher input

/// a single (pre-serialized) data item with a unique key within its partition (e.g. a hotspot position). The key is
/// used to compute deltas, the JSON text to detect changes of published items
#[derive(Debug,Clone)]
pub struct EdgeItem {
    pub key: String,
    pub json: String,
}

impl EdgeItem {
    pub fn new (key: impl ToString, json: impl ToString)->Self { EdgeItem { key: key.to_string(), json: json.to_string() } }

    pub fn from_serializable<T: Serialize> (key: impl ToString, item: &T)->Result<Self> {
        Ok( EdgeItem { key: key.to_string(), json: serde_json::to_string( item)? })
    }
}

#[derive(Debug,Clone)]
pub struct PartitionSpec {
    pub id: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub meta: Option<serde_json::Value>,
}

/// publisher update of a partition. `items` is the *complete* current item set of the partition (if `None` only
/// state, progress and next_update are updated)
#[derive(Debug,Clone)]
pub struct PartitionUpdate {
    pub spec: PartitionSpec,
    pub state: PartitionState,
    pub items: Option<Vec<EdgeItem>>,
    pub progress: Option<Progress>,
    pub next_update: Option<DateTime<Utc>>,
}

//--- the store

#[derive(Debug,Clone,Serialize,Deserialize)]
struct Partition {
    info: PartitionInfo,
    /// key -> hash of serialized item for all published items (since the last snapshot)
    items: HashMap<String,u64>,
}

#[derive(Debug,Clone,Serialize,Deserialize)]
struct ProductIndex {
    product: String,
    epoch: i64,
    seq: u64,
    next_partition: Option<DateTime<Utc>>,
    partitions: Vec<Partition>, // ordered by start
}

struct ProductStore {
    dir: PathBuf,
    index: ProductIndex,
}

impl ProductStore {
    fn open (dir: PathBuf, product: &str)->Result<Self> {
        let data_dir = dir.join( DATA_DIR);
        fs::create_dir_all( &data_dir).map_err( |e| op_failed( format!("failed to create delta edge store {data_dir:?}: {e}")))?;

        let path = dir.join( INDEX_FILE);
        let index = if path.is_file() {
            let bytes = fs::read( &path)?;
            serde_json::from_slice::<ProductIndex>( &bytes).map_err( |e| op_failed( format!("invalid delta edge index {path:?}: {e}")))?
        } else {
            ProductIndex { product: product.to_string(), epoch: datetime::epoch_millis(), seq: 0, next_partition: None, partitions: Vec::new() }
        };
        let store = ProductStore { dir, index };
        store.save()?;
        Ok(store)
    }

    fn save (&self)->Result<()> {
        write_atomic( &self.dir.join( INDEX_FILE), serde_json::to_string( &self.index)?.as_bytes())
    }

    fn update (&mut self, upd: PartitionUpdate, now: DateTime<Utc>)->Result<bool> {
        let PartitionUpdate { spec, state, items, progress, next_update } = upd;
        check_partition_id( &spec.id)?;

        let idx = match self.index.partitions.iter().position( |p| p.info.id == spec.id) {
            Some(idx) => idx,
            None => {
                let info = PartitionInfo {
                    id: spec.id.clone(), start: spec.start, end: spec.end, meta: spec.meta.clone(),
                    state, seq: 0, progress: None, next_update: None, chunks: Vec::new()
                };
                let idx = self.index.partitions.partition_point( |p| p.info.start <= spec.start);
                self.index.partitions.insert( idx, Partition { info, items: HashMap::new() });
                idx
            }
        };

        let seq = self.index.seq + 1;
        let mut modified = self.index.partitions[idx].info.seq == 0; // new partition

        if let Some(items) = items {
            if let Some(chunk) = self.write_chunk( idx, seq, &items, now)? {
                let p = &mut self.index.partitions[idx];
                if chunk.kind == ChunkKind::Snapshot { p.info.chunks.clear(); p.items.clear(); }
                for it in &items { p.items.insert( it.key.clone(), hash_str( &it.json)); }
                p.info.chunks.push( chunk);
                modified = true;
            }
        }

        let p = &mut self.index.partitions[idx];
        if p.info.state != state || p.info.progress != progress || p.info.next_update != next_update
           || p.info.end != spec.end || p.info.meta != spec.meta {
            p.info.state = state;
            p.info.progress = progress;
            p.info.next_update = next_update;
            p.info.end = spec.end;
            p.info.meta = spec.meta;
            modified = true;
        }

        if modified {
            p.info.seq = seq;
            self.index.seq = seq;
            self.save()?;
        }
        Ok(modified)
    }

    /// compute and write the delta or snapshot chunk for the new item set (if it differs from what we published)
    fn write_chunk (&self, idx: usize, seq: u64, items: &Vec<EdgeItem>, now: DateTime<Utc>)->Result<Option<ChunkInfo>> {
        let p = &self.index.partitions[idx];

        let mut keys: HashSet<&str> = HashSet::with_capacity( items.len());
        let mut added: Vec<&EdgeItem> = Vec::new();
        let mut changed = false;
        for it in items {
            if !keys.insert( it.key.as_str()) { return Err( op_failed( format!("duplicate item key '{}' in partition {}", it.key, p.info.id))) }
            match p.items.get( &it.key) {
                Some(h) => if *h != hash_str( &it.json) { changed = true }
                None => added.push( it)
            }
        }
        if p.items.keys().any( |k| !keys.contains( k.as_str())) { changed = true } // removed items

        let (kind, chunk_items): (ChunkKind, Vec<&EdgeItem>) = if changed {
            (ChunkKind::Snapshot, items.iter().collect())
        } else if !added.is_empty() {
            if p.info.chunks.is_empty() { (ChunkKind::Snapshot, added) } else { (ChunkKind::Delta, added) }
        } else if p.info.chunks.is_empty() { // first (empty) result - clients should know it was processed
            (ChunkKind::Snapshot, added)
        } else {
            return Ok(None)
        };

        let key = format!("{}/{:010}.json", p.info.id, seq);
        let mut json = String::with_capacity( chunk_items.iter().map( |it| it.json.len() + 1).sum::<usize>() + 2);
        json.push('[');
        for (i,it) in chunk_items.iter().enumerate() {
            if i > 0 { json.push(',') }
            json.push_str( &it.json);
        }
        json.push(']');

        let path = self.dir.join( DATA_DIR).join( &key);
        if let Some(parent) = path.parent() { fs::create_dir_all( parent)? }
        write_atomic( &path, json.as_bytes())?;

        Ok( Some( ChunkInfo { key, seq, kind, n: chunk_items.len(), date: now }))
    }

    fn set_next_partition (&mut self, date: Option<DateTime<Utc>>)->Result<bool> {
        if self.index.next_partition != date {
            self.index.next_partition = date;
            self.index.seq += 1;
            self.save()?;
            Ok(true)
        } else { Ok(false) }
    }

    /// remove partitions (and their chunk files) that ended before `cutoff`
    fn prune (&mut self, cutoff: DateTime<Utc>)->Result<usize> {
        let (old, keep): (Vec<Partition>, Vec<Partition>) = std::mem::take( &mut self.index.partitions).into_iter().partition( |p| p.info.end < cutoff);
        self.index.partitions = keep;
        for p in &old {
            let pdir = self.dir.join( DATA_DIR).join( &p.info.id);
            if let Err(e) = fs::remove_dir_all( &pdir) { if e.kind() != io::ErrorKind::NotFound { eprintln!("failed to remove {pdir:?}: {e}") } }
        }
        if !old.is_empty() { self.save()? }
        Ok( old.len())
    }

    /// the manifest for the given query, or `None` if the client is up to date
    fn manifest (&self, query: &ManifestQuery, config: &DeltaEdgeConfig, now: DateTime<Utc>)->Option<Manifest> {
        let index = &self.index;
        let reset = query.since.is_some() && (query.epoch != Some( index.epoch) || query.since.unwrap() > index.seq);
        if !reset && query.since == Some( index.seq) { return None }

        let since = if reset { 0 } else { query.since.unwrap_or(0) };
        let partitions: Vec<PartitionInfo> = index.partitions.iter()
            .filter( |p| p.info.seq > since && p.info.overlaps( query.from, query.to))
            .map( |p| {
                let mut info = p.info.clone();
                info.chunks.retain( |c| c.seq > since);
                info
            })
            .collect();

        Some( Manifest {
            product: index.product.clone(), epoch: index.epoch, seq: index.seq, now, reset,
            next_partition: index.next_partition,
            retry_after: self.retry_after( config, now).as_secs(),
            partitions
        })
    }

    /// estimated time until the next change, clamped to the configured bounds
    fn retry_after (&self, config: &DeltaEdgeConfig, now: DateTime<Utc>)->Duration {
        let next = self.index.partitions.iter()
            .filter( |p| !p.info.state.is_final())
            .filter_map( |p| p.info.next_update)
            .chain( self.index.next_partition)
            .filter( |d| *d > now)
            .min();

        match next {
            Some(d) => (d - now).to_std().unwrap_or( config.min_retry_after).clamp( config.min_retry_after, config.max_retry_after),
            None => config.max_retry_after
        }
    }
}

/// the persistent data store of a delta edge server. This is shared between the [`DeltaEdgeServer`] actor (which
/// updates it) and the http handlers (which read it)
pub struct DeltaEdgeStore {
    dir: PathBuf,
    config: DeltaEdgeConfig,
    products: HashMap<String,ProductStore>,
}

impl DeltaEdgeStore {
    /// open (or create) the stores for the given products in `dir/<product>/`
    pub fn open (dir: impl AsRef<Path>, config: DeltaEdgeConfig, products: &[&str])->Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        let mut stores = HashMap::new();
        for product in products {
            check_partition_id( product)?;
            stores.insert( product.to_string(), ProductStore::open( dir.join( product), product)?);
        }
        Ok( DeltaEdgeStore { dir, config, products: stores })
    }

    pub fn config (&self)->&DeltaEdgeConfig { &self.config }

    pub fn products (&self)->impl Iterator<Item=&String> { self.products.keys() }

    pub fn product_data_dir (&self, product: &str)->PathBuf { self.dir.join( product).join( DATA_DIR) }

    fn product_mut (&mut self, product: &str)->Result<&mut ProductStore> {
        self.products.get_mut( product).ok_or_else( || op_failed( format!("unknown delta edge product: {product}")))
    }

    /// update (or create) a partition. Returns true if anything changed
    pub fn update (&mut self, product: &str, upd: PartitionUpdate, now: DateTime<Utc>)->Result<bool> {
        self.product_mut( product)?.update( upd, now)
    }

    pub fn set_next_partition (&mut self, product: &str, date: Option<DateTime<Utc>>)->Result<bool> {
        self.product_mut( product)?.set_next_partition( date)
    }

    /// remove partitions that are older than the configured `max_age`. Returns the number of removed partitions
    pub fn prune (&mut self, now: DateTime<Utc>)->Result<usize> {
        let cutoff = now - TimeDelta::from_std( self.config.max_age).unwrap_or( TimeDelta::days(10));
        let mut n = 0;
        for ps in self.products.values_mut() { n += ps.prune( cutoff)? }
        Ok(n)
    }

    /// `Ok(None)` if the client is up to date
    pub fn manifest (&self, product: &str, query: &ManifestQuery, now: DateTime<Utc>)->Result<Option<Manifest>> {
        let ps = self.products.get( product).ok_or_else( || op_failed( format!("unknown delta edge product: {product}")))?;
        Ok( ps.manifest( query, &self.config, now))
    }

    pub fn current_etag (&self, product: &str)->Option<String> {
        self.products.get( product).map( |ps| etag( ps.index.epoch, ps.index.seq))
    }

    pub fn retry_after (&self, product: &str, now: DateTime<Utc>)->Option<Duration> {
        self.products.get( product).map( |ps| ps.retry_after( &self.config, now))
    }
}

fn check_partition_id (id: &str)->Result<()> {
    if !id.is_empty() && id != "." && id != ".." && id.chars().all( |c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.') {
        Ok(())
    } else {
        Err( op_failed( format!("invalid delta edge id (has to be a filename): '{id}'")))
    }
}

/// write to a temp file and then rename so that concurrent readers never see partial files
fn write_atomic (path: &Path, bytes: &[u8])->Result<()> {
    let tmp = path.with_extension( "tmp");
    fs::write( &tmp, bytes)?;
    fs::rename( &tmp, path)?;
    Ok(())
}

/// FNV-1a - we need a hash that is stable across toolchain versions since it is persisted
fn hash_str (s: &str)->u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul( 0x100000001b3);
    }
    h
}

//--- the server actor

/// update a partition of the given product (see [`PartitionUpdate`])
#[derive(Debug,Clone)] pub struct UpdatePartition { pub product: String, pub update: PartitionUpdate }

/// set the estimated time when the next partition of a product becomes available
#[derive(Debug,Clone)] pub struct SetNextPartition { pub product: String, pub date: Option<DateTime<Utc>> }

define_actor_msg_set! { pub DeltaEdgeServerMsg = UpdatePartition | SetNextPartition }

/// actor that serves the products of a [`DeltaEdgeStore`]
pub struct DeltaEdgeServer {
    config: ServerConfig,
    name: String,
    store: Arc<RwLock<DeltaEdgeStore>>,
    server_task: Option<JoinHandle<()>>,
    prune_timer: Option<AbortHandle>,
}

impl DeltaEdgeServer {
    pub fn new (config: ServerConfig, name: impl ToString, store: DeltaEdgeStore)->Self {
        DeltaEdgeServer { config, name: name.to_string(), store: Arc::new( RwLock::new( store)), server_task: None, prune_timer: None }
    }

    pub fn url (&self)->String { format!("{}/{}", self.config.url(), self.name) }

    async fn start_server (&mut self, hself: &ActorHandle<DeltaEdgeServerMsg>)->Result<()> {
        if self.server_task.is_some() { return Err( op_failed("server task already running")) }

        let prune_interval = {
            let mut store = self.store.write().unwrap();
            if let Err(e) = store.prune( datetime::utc_now()) { eprintln!("failed to prune delta edge store: {e}") }
            store.config.prune_interval
        };

        let router = build_router( &self.name, self.store.clone());
        self.server_task = Some( spawn_server_task( &self.config, router).await?);
        self.prune_timer = Some( hself.start_repeat_timer( PRUNE_TIMER_ID, prune_interval, false)?);

        let products: Vec<String> = self.store.read().unwrap().products().cloned().collect();
        println!("serving delta edge products {:?} on {}", products, self.url());
        Ok(())
    }

    fn update_partition (&mut self, msg: UpdatePartition) {
        let mut store = self.store.write().unwrap();
        if let Err(e) = store.update( &msg.product, msg.update, datetime::utc_now()) {
            eprintln!("delta edge update of {} failed: {e}", msg.product);
        }
    }

    fn set_next_partition (&mut self, msg: SetNextPartition) {
        let mut store = self.store.write().unwrap();
        if let Err(e) = store.set_next_partition( &msg.product, msg.date) {
            eprintln!("delta edge next partition update of {} failed: {e}", msg.product);
        }
    }

    fn stop_server (&mut self) {
        if let Some(t) = self.prune_timer.take() { t.abort() }
        if let Some(t) = self.server_task.take() { t.abort() }
    }
}

impl_actor! { match msg for Actor<DeltaEdgeServer,DeltaEdgeServerMsg> as
    _Start_ => cont! {
        let hself = self.hself.clone();
        if let Err(e) = self.start_server( &hself).await {
            eprintln!("failed to start delta edge server '{}': {e}, terminating", self.name);
            if let Err(e) = self.request_termination( secs(1)).await { eprintln!("failed to request termination: {e}") }
        }
    }
    _Timer_ => cont! {
        if msg.id == PRUNE_TIMER_ID {
            if let Err(e) = self.store.write().unwrap().prune( datetime::utc_now()) { eprintln!("failed to prune delta edge store: {e}") }
        }
    }
    UpdatePartition => cont! { self.update_partition( msg) }
    SetNextPartition => cont! { self.set_next_partition( msg) }
    _Terminate_ => stop! { self.stop_server() }
}

//--- http handlers

/// the router for all products of the store (mounted under `/<name>`)
pub fn build_router (name: &str, store: Arc<RwLock<DeltaEdgeStore>>)->Router {
    let mut router = Router::new()
        .route( &format!("/{name}/products"), get( products_handler))
        .route( &format!("/{name}/{{product}}/manifest"), get( manifest_handler))
        .with_state( store.clone());

    let immutable = SetResponseHeaderLayer::overriding( header::CACHE_CONTROL, HeaderValue::from_static( "public, max-age=31536000, immutable"));
    let s = store.read().unwrap();
    for product in s.products() {
        let svc = ServeDir::new( s.product_data_dir( product));
        router = router.nest_service( &format!("/{name}/{product}/{DATA_DIR}"), tower::ServiceBuilder::new().layer( immutable.clone()).service( svc));
    }
    router
}

async fn products_handler (State(store): State<Arc<RwLock<DeltaEdgeStore>>>)->Response {
    let mut products: Vec<String> = store.read().unwrap().products().cloned().collect();
    products.sort();
    axum::Json( products).into_response()
}

async fn manifest_handler (AxumPath(product): AxumPath<String>, Query(query): Query<ManifestQuery>, headers: HeaderMap,
                           State(store): State<Arc<RwLock<DeltaEdgeStore>>>)->Response {
    let now = datetime::utc_now();
    let store = store.read().unwrap();

    let Some(cur_etag) = store.current_etag( &product) else { return (StatusCode::NOT_FOUND, "unknown product").into_response() };
    let retry_after = store.retry_after( &product, now).unwrap_or( store.config.max_retry_after).as_secs().to_string();

    let if_none_match = headers.get( header::IF_NONE_MATCH).and_then( |v| v.to_str().ok());
    let unchanged = if_none_match == Some( cur_etag.as_str()) && query.since.is_none(); // same query w/o cursor

    let manifest = if unchanged { None } else {
        match store.manifest( &product, &query, now) {
            Ok(m) => m,
            Err(e) => return (StatusCode::BAD_REQUEST, e.to_string()).into_response()
        }
    };

    let mut resp = match manifest {
        Some(m) => axum::Json( m).into_response(),
        None => StatusCode::NOT_MODIFIED.into_response()
    };
    let h = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str( &cur_etag) { h.insert( header::ETAG, v); }
    if let Ok(v) = HeaderValue::from_str( &retry_after) { h.insert( header::RETRY_AFTER, v); }
    h.insert( header::CACHE_CONTROL, HeaderValue::from_static( "no-cache"));
    resp
}

//--- the client

/// update for a single partition as returned by [`DeltaEdgeClient::poll`]
#[derive(Debug,Clone)]
pub struct EdgePartitionData<T> {
    pub info: PartitionInfo,
    /// if true `items` replace all previous items of this partition, otherwise they are added
    pub replace: bool,
    /// new items (empty if only the partition state changed)
    pub items: Vec<T>,
}

#[derive(Debug,Clone)]
pub struct EdgePollResult<T> {
    /// the client has to drop all its data of this product (store was re-created)
    pub reset: bool,
    pub next_partition: Option<DateTime<Utc>>,
    /// server suggested time until the next poll
    pub retry_after: Option<Duration>,
    /// changed partitions (empty if there were no changes)
    pub partitions: Vec<EdgePartitionData<T>>,
}

/// client for a single product of a delta edge server. It keeps the cursor of the last successfully processed manifest
pub struct DeltaEdgeClient {
    client: reqwest::Client,
    product_url: String,
    api_key: Option<ApiKey>,
    epoch: Option<i64>,
    seq: Option<u64>,
}

impl DeltaEdgeClient {
    /// `server_url` is the delta edge server base url including its name (e.g. `"http://edge.local:9010/s2_hotspots"`)
    pub fn new (client: reqwest::Client, server_url: &str, product: &str)->Self {
        let product_url = format!("{}/{}", server_url.trim_end_matches('/'), product);
        DeltaEdgeClient { client, product_url, api_key: None, epoch: None, seq: None }
    }

    /// set the access key for protected edge servers (sent as bearer token with all requests)
    pub fn with_api_key (mut self, api_key: Option<ApiKey>)->Self {
        self.api_key = api_key;
        self
    }

    pub fn cursor (&self)->Option<(i64,u64)> { self.epoch.zip( self.seq) }

    /// forget the cursor - the next poll is a full update
    pub fn reset (&mut self) { self.epoch = None; self.seq = None; }

    /// get all changes since the last poll for partitions within the given time interval. The cursor is only
    /// advanced if all chunks could be retrieved, i.e. on error the next poll retries the same changes
    pub async fn poll<T: DeserializeOwned> (&mut self, from: Option<DateTime<Utc>>, to: Option<DateTime<Utc>>)->Result<EdgePollResult<T>> {
        let query = ManifestQuery { from, to, since: self.seq, epoch: self.epoch };
        let resp = self.client.get( format!("{}/manifest", self.product_url)).query( &query).with_api_key( self.api_key.as_ref()).send().await?;
        let retry_after = resp.headers().get( header::RETRY_AFTER)
            .and_then( |v| v.to_str().ok()).and_then( |s| s.parse::<u64>().ok()).map( Duration::from_secs);

        match resp.status() {
            StatusCode::NOT_MODIFIED => Ok( EdgePollResult { reset: false, next_partition: None, retry_after, partitions: Vec::new() }),
            StatusCode::OK => {
                let manifest: Manifest = resp.json().await?;
                let reset = manifest.reset || (self.epoch.is_some() && self.epoch != Some( manifest.epoch));
                let full = reset || self.seq.is_none();

                let mut partitions = Vec::with_capacity( manifest.partitions.len());
                for info in manifest.partitions {
                    let replace = full || info.chunks.first().map( |c| c.kind == ChunkKind::Snapshot).unwrap_or(false);
                    let mut items: Vec<T> = Vec::new();
                    for chunk in &info.chunks {
                        let mut chunk_items = self.get_chunk::<T>( &chunk.key).await?;
                        if chunk.kind == ChunkKind::Snapshot { items.clear() }
                        items.append( &mut chunk_items);
                    }
                    partitions.push( EdgePartitionData { info, replace, items });
                }

                self.epoch = Some( manifest.epoch);
                self.seq = Some( manifest.seq);
                Ok( EdgePollResult { reset, next_partition: manifest.next_partition, retry_after, partitions })
            }
            StatusCode::UNAUTHORIZED => Err( op_failed( format!("delta edge server {} requires a valid access key (api_key: {:?})", self.product_url, self.api_key))),
            status => Err( op_failed( format!("delta edge manifest query for {} failed: {status}", self.product_url)))
        }
    }

    async fn get_chunk<T: DeserializeOwned> (&self, key: &str)->Result<Vec<T>> {
        let resp = self.client.get( format!("{}/{DATA_DIR}/{key}", self.product_url)).with_api_key( self.api_key.as_ref()).send().await?;
        if resp.status() == StatusCode::OK {
            Ok( resp.json::<Vec<T>>().await?)
        } else {
            Err( op_failed( format!("failed to retrieve delta edge chunk {key}: {}", resp.status())))
        }
    }
}
