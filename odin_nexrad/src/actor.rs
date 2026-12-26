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

//! the actor that imports NEXRAD Level II volumes of active stations and keeps the store of available product time
//! steps, the per-connection station subscriptions and the mosaic regions.
//!
//! Stations are active (imported) while they are pre-configured (`stations`) or subscribed by at least one client
//! connection. Once the last subscriber is gone a station keeps being imported for `linger` (page reloads, short
//! disconnects), after which its import task is stopped and its time steps are dropped. Each active station is handled
//! by its own task, which
//!
//! 1. retrieves the most recent volumes we don't have yet (`backfill`, newest first)
//! 2. checks for new volumes at the expected availability time (last scan + last interval + median publication delay
//!    + check_delay, see [`VolumeTiming`]), retrying every `retry_delay` until there is a new volume
//!
//! New volumes are downloaded, decoded and turned into product GeoTIFFs (at most `max_jobs` at a time), which are sent
//! to the actor. The actor updates its store, executes its update_action (WMS layers), sends the update to the
//! subscribers of the station and then removes the files of dropped time steps.
//!
//! If configured, the actor also checks every `mosaic.interval` which mosaic regions (connected groups of active
//! stations, see [`crate::mosaic`]) had updates since their last mosaic and computes new mosaics for them. New regions
//! get their mosaic history computed from the stored station time steps once their stations finished their backfill.
//!
//! All client messages are sent as one [`WsBatch`] per processed actor message through the injected `send_action`.
//! Load bounds (subscriptions per connection, large subscriptions, active stations, concurrent volume processing,
//! mosaic regions) are configured in the [`NexradConfig`]

use std::{collections::{HashMap,HashSet}, net::SocketAddr, path::{Path,PathBuf}, sync::Arc, time::{Duration, Instant}};
use chrono::{DateTime, TimeDelta, Utc};
use tokio::{sync::Semaphore, task::{AbortHandle, JoinHandle}};

use odin_actor::prelude::*;
use odin_actor::{error, warn, info, debug};
use odin_common::s3::S3Client;
use odin_server::{spa::{SpaServerMsg, DataAvailable}, subscriptions::{Subscriptions, WsBatch}};

use crate::{
    CACHE_DIR, DATA_DIR, NexradConfig, NexradEntry, NexradProduct, RadarKind, Station, VolumeInfo, VolumeTiming,
    available_stations, create_s3_client, list_volumes, list_volumes_between, download_volume, decode_volume, volume_path,
    errors::{Result, op_failed},
    product::compute_products,
    mosaic::{MosaicBuilder, MosaicRegion, NexradMosaic, compute_regions, history_inputs, mosaic_inputs, load_cached_mosaics, remove_mosaic_files},
    store::{NexradStore, NexradUpdate, load_cached_store, remove_files},
    service::{NexradWms, init_msg, subscriptions_msg, update_msg, regions_msg, mosaic_msg, error_msg, volume_msg, volumes_msg},
    volume::{VolumeResult, compute_volume, list_all_volume_files, remove_volume_file, save_volume_file},
};

pub use odin_server::subscriptions::server_send_action;

/// defaults for the next volume estimate if a station does not have enough volumes for timing statistics
const DEFAULT_INTERVAL: Duration = Duration::from_secs(360);
const DEFAULT_DELAY: Duration = Duration::from_secs(360);

/// number of recent volumes we use for timing statistics
const TIMING_WINDOW: usize = 10;

/// timer ids
const MOSAIC_TIMER: i64 = 1;
const LINGER_TIMER: i64 = 2;

//--- messages from the NexradService (client requests)
#[derive(Debug)] pub struct AddConnection( pub SocketAddr);
#[derive(Debug)] pub struct RemoveConnection( pub SocketAddr);
/// subscribe stations. If `replace` is set the stations replace all current subscriptions of the connection (e.g. when
/// switching regions). Requests that would exceed subscription limits are rejected as a whole
#[derive(Debug)] pub struct Subscribe { pub remote_addr: SocketAddr, pub stations: Vec<String>, pub replace: bool }
#[derive(Debug)] pub struct Unsubscribe { pub remote_addr: SocketAddr, pub stations: Vec<String> }
/// compute a volumetric reflectivity grid for a bbox \[west,south,east,north\] from the newest volumes at `date`
/// (default now) of the stations in range (see [`crate::volume`])
#[derive(Debug)] pub struct ComputeVolume { pub remote_addr: SocketAddr, pub name: String, pub bbox: [f64;4], pub date: Option<DateTime<Utc>> }

/// make a transient volume grid permanent (move it from the cache to the data dir)
#[derive(Debug)] pub struct SaveVolume { pub remote_addr: SocketAddr, pub file: String }

/// remove a (transient or permanent) volume grid
#[derive(Debug)] pub struct RemoveVolume { pub remote_addr: SocketAddr, pub file: String }

//--- external messages
#[derive(Debug)] pub struct ExecSnapshotAction( pub DynDataRefAction<NexradStore> );

//--- internal messages (from our station and mosaic tasks)
#[derive(Debug)] pub struct ProductsComputed { pub(crate) station: String, pub(crate) entries: Vec<NexradEntry> }
#[derive(Debug)] pub struct BackfillDone( pub(crate) String );
#[derive(Debug)] pub struct MosaicsComputed { pub(crate) mosaics: Vec<NexradMosaic> }
#[derive(Debug)] pub struct VolumeComputed { pub(crate) remote_addr: SocketAddr, pub(crate) result: std::result::Result<VolumeResult,String> }

define_actor_msg_set! { pub NexradActorMsg =
    AddConnection | RemoveConnection | Subscribe | Unsubscribe | ComputeVolume | SaveVolume | RemoveVolume | ExecSnapshotAction |
    ProductsComputed | BackfillDone | MosaicsComputed | VolumeComputed
}

/// max number of volume grids that are computed at the same time (each one is parallelized)
const MAX_VOLUME_JOBS: usize = 2;

/// the import task of an active (or lingering) station
struct StationTask {
    handle: JoinHandle<()>,
    is_backfilled: bool, // initial backfill done
}

/// a mosaic region and its computation state
struct RegionState {
    region: Arc<MosaicRegion>,
    is_outdated: bool,        // there were updates since the last mosaic
    is_history_pending: bool, // mosaic history not computed yet (new region)
}

/// a mosaic computation job: the input sets (oldest first) of a region product
type MosaicJob = (Arc<MosaicRegion>, NexradProduct, Vec<Vec<NexradEntry>>);

pub struct NexradActor<I,U,A> where I: DataRefAction<NexradStore>, U: DataRefAction<NexradUpdate>, A: DataAction<WsBatch> {
    config: Arc<NexradConfig>,
    cache_dir: PathBuf,
    catalog: Vec<Station>,              // all stations clients can subscribe to
    configured: HashSet<String>,        // pre-subscribed stations (always active)
    store: Option<NexradStore>,         // initialized from our cache when we start

    subscriptions: Subscriptions<String>, // station id <-> subscribed connections
    connections: HashSet<SocketAddr>,
    large_conns: HashSet<SocketAddr>,     // connections with more than max_subscriptions stations

    client: Option<S3Client>,
    permits: Arc<Semaphore>,            // bounds concurrent volume processing (max_jobs)
    tasks: HashMap<String,StationTask>, // import tasks of active and lingering stations
    idle_since: HashMap<String,Instant>,// stations that are not wanted anymore but still have tasks or time steps

    mosaic_builder: Option<Arc<std::sync::Mutex<MosaicBuilder>>>, // if configured (keeps reduced station grids)
    regions: Vec<RegionState>,
    conn_regions: HashMap<SocketAddr,Vec<String>>, // region ids last sent to each connection
    is_mosaic_running: bool,
    volume_jobs: HashSet<SocketAddr>,   // connections with running volume computations
    timers: Vec<AbortHandle>,

    init_action: I,   // executed once the store is initialized from the cache (before any import)
    update_action: U, // executed for each store change (WMS layers)
    send_action: A,   // sends client messages
}

impl<I,U,A> NexradActor<I,U,A> where I: DataRefAction<NexradStore>, U: DataRefAction<NexradUpdate>, A: DataAction<WsBatch> {
    pub fn new (config: NexradConfig, init_action: I, update_action: U, send_action: A)->Self {
        Self::with_cache_dir( config, CACHE_DIR.clone(), init_action, update_action, send_action)
    }

    pub fn with_cache_dir (config: NexradConfig, cache_dir: PathBuf, init_action: I, update_action: U, send_action: A)->Self {
        let permits = Arc::new( Semaphore::new( config.max_jobs.max(1)));
        NexradActor {
            config: Arc::new(config), cache_dir, catalog: Vec::new(), configured: HashSet::new(), store: None,
            subscriptions: Subscriptions::new(), connections: HashSet::new(), large_conns: HashSet::new(),
            client: None, permits, tasks: HashMap::new(), idle_since: HashMap::new(),
            mosaic_builder: None, regions: Vec::new(), conn_regions: HashMap::new(), is_mosaic_running: false,
            volume_jobs: HashSet::new(), timers: Vec::new(),
            init_action, update_action, send_action
        }
    }

    fn station (&self, id: &str)->Option<&Station> {
        self.catalog.iter().find( |s| s.id == id)
    }

    /// station is pre-configured or subscribed
    fn is_wanted (&self, id: &str)->bool {
        self.configured.contains( id) || self.subscriptions.has_subscribers( &id.to_string())
    }

    async fn send (&self, batch: WsBatch) {
        if !batch.is_empty() {
            if let Err(e) = self.send_action.execute( batch).await { warn!("failed to send NEXRAD ws batch: {e:?}"); }
        }
    }

    async fn start (&mut self, hself: ActorHandle<NexradActorMsg>)->Result<()> {
        let config = self.config.clone();
        self.catalog = available_stations( &config);
        info!("{} available NEXRAD stations", self.catalog.len());

        self.configured = config.stations.iter().filter( |id| self.station( id).is_some()).cloned().collect();
        if self.configured.len() > config.max_active_stations {
            odin_common::report_config_error( format!("more pre-configured NEXRAD stations ({}) than max_active_stations ({})",
                                                      self.configured.len(), config.max_active_stations));
        }
        if let Some(vc) = &config.volume && let Err(e) = vc.check() {
            odin_common::report_config_error( format!("invalid NEXRAD volume config: {e}"));
        }
        for r in &config.regions {
            if r.stations.len() > config.max_subscriptions && r.stations.len() > config.max_large_subscriptions {
                odin_common::report_config_error( format!("NEXRAD region {} has more stations ({}) than max_large_subscriptions ({})",
                                                          r.name, r.stations.len(), config.max_large_subscriptions));
            }
        }

        let mut store = load_cached_store( self.catalog.clone(), &config.products, config.max_downloads, &self.cache_dir);
        info!("initialized NEXRAD store with {} cached product time steps", store.entries().count());
        let now = Instant::now();
        for se in &store.stations { // cached stations that are not pre-configured linger until somebody subscribes them
            if !se.is_empty() && !self.configured.contains( &se.station.id) { self.idle_since.insert( se.station.id.clone(), now); }
        }

        if let Some(mc) = &config.mosaic {
            let builder = MosaicBuilder::new( mc.clone(), config.min_dbz, &self.cache_dir);
            let dir = builder.dir().to_path_buf();
            self.mosaic_builder = Some( Arc::new( std::sync::Mutex::new( builder)));
            self.update_regions( &mut Vec::new());
            let region_ids: Vec<String> = self.regions.iter().map( |r| r.region.id.clone()).collect();
            store.mosaics = load_cached_mosaics( &dir, &region_ids, &config.products, mc.max_mosaics);
            for r in self.regions.iter_mut() { // regions with restored mosaics already have a history
                if store.mosaics.iter().any( |m| m.region == r.region.id) { r.is_history_pending = false; }
            }
            info!("restored {} cached NEXRAD mosaics", store.mosaics.len());
        }
        self.init_action.execute( &store).await;
        self.store = Some(store);

        self.client = Some( create_s3_client( &config).await?);
        let ids: Vec<String> = self.configured.iter().cloned().collect();
        for id in ids { self.start_task( &id, &hself); }

        if let Some(mc) = &config.mosaic {
            self.timers.push( hself.start_repeat_timer( MOSAIC_TIMER, mc.interval, true)?);
        }
        let linger_check = (config.linger / 4).clamp( Duration::from_secs(5), Duration::from_secs(60));
        self.timers.push( hself.start_repeat_timer( LINGER_TIMER, linger_check, false)?);
        Ok(())
    }

    /* #region station tasks *****************************************************************/

    fn start_task (&mut self, id: &str, hself: &ActorHandle<NexradActorMsg>) {
        if self.tasks.contains_key( id) { return }
        let (Some(station), Some(client), Some(store)) = (self.station( id).cloned(), self.client.clone(), &self.store) else { return };

        let known = store.scan_times( id);
        let name = format!("nexrad-{id}");
        match spawn( &name, run_station( hself.clone(), self.config.clone(), client, self.cache_dir.clone(), station, known, self.permits.clone())) {
            Ok(handle) => { info!("started NEXRAD import of {id}"); self.tasks.insert( id.to_string(), StationTask { handle, is_backfilled: false }); }
            Err(e) => error!("failed to start NEXRAD import of {id}: {e:?}")
        }
    }

    /// make sure wanted stations are imported. If this exceeds max_active_stations we stop the oldest idle (lingering) tasks
    async fn activate (&mut self, ids: &[String], hself: &ActorHandle<NexradActorMsg>) {
        for id in ids {
            self.idle_since.remove( id);
            self.start_task( id, hself);
        }

        while self.tasks.len() > self.config.max_active_stations {
            let oldest_idle = self.idle_since.iter().filter( |(id,_)| self.tasks.contains_key( *id)).min_by_key( |(_,t)| **t).map( |(id,_)| id.clone());
            match oldest_idle {
                Some(id) => self.drop_station( &id).await,
                None => break
            }
        }
    }

    /// stations that are not wanted anymore start lingering
    fn deactivate (&mut self, ids: &[String]) {
        let now = Instant::now();
        for id in ids {
            if !self.is_wanted( id) { self.idle_since.insert( id.clone(), now); }
        }
    }

    /// stop the import of a station and drop its time steps
    async fn drop_station (&mut self, id: &str) {
        if let Some(task) = self.tasks.remove( id) {
            task.handle.abort();
            info!("stopped NEXRAD import of {id}");
        }
        self.idle_since.remove( id);

        if let Some(store) = &mut self.store {
            let update = store.remove_station_entries( id);
            if !update.is_empty() {
                self.update_action.execute( &update).await;
                remove_files( &update.removed);
                if self.config.keep_volumes { let _ = std::fs::remove_dir_all( self.cache_dir.join( id).join( "volumes")); }
            }
        }
    }

    /// drop stations that lingered long enough
    async fn check_linger (&mut self) {
        let linger = self.config.linger;
        let expired: Vec<String> = self.idle_since.iter().filter( |(_,t)| t.elapsed() >= linger).map( |(id,_)| id.clone()).collect();
        for id in expired {
            if self.is_wanted( &id) { self.idle_since.remove( &id); } else { self.drop_station( &id).await; }
        }
    }

    /* #endregion station tasks */

    /* #region subscriptions *****************************************************************/

    fn add_connection (&mut self, remote_addr: SocketAddr, batch: &mut WsBatch) {
        self.connections.insert( remote_addr);
        batch.push( (vec![remote_addr], init_msg( &self.config, &self.catalog, &self.configured, self.mosaic_builder.is_some())));
        if self.config.volume.is_some() {
            batch.push( (vec![remote_addr], volumes_msg( &self.volume_list())));
        }
    }

    fn remove_connection (&mut self, remote_addr: &SocketAddr, batch: &mut WsBatch) {
        let unsubscribed = self.subscriptions.remove_connection( remote_addr);
        self.deactivate( &unsubscribed);
        self.large_conns.remove( remote_addr);
        self.connections.remove( remote_addr);
        self.conn_regions.remove( remote_addr);
        if !unsubscribed.is_empty() { self.update_regions( batch); }
    }

    async fn subscribe (&mut self, remote_addr: SocketAddr, stations: Vec<String>, replace: bool, hself: &ActorHandle<NexradActorMsg>, batch: &mut WsBatch) {
        let config = self.config.clone();
        let (requested, unknown): (Vec<String>,Vec<String>) = stations.into_iter().partition( |id| self.station( id).is_some());
        if !unknown.is_empty() {
            batch.push( (vec![remote_addr], error_msg( &format!("unknown NEXRAD stations: {}", unknown.join(", ")))));
        }

        let current: HashSet<String> = self.subscriptions.connection_keys( &remote_addr).into_iter().collect();
        let target: HashSet<String> = if replace { requested.iter().cloned().collect() } else { current.iter().chain( requested.iter()).cloned().collect() };
        let n = target.len();

        //--- per connection limits (requests are rejected as a whole, e.g. we don't want partial regions)
        if n > config.max_subscriptions {
            let is_large_possible = n <= config.max_large_subscriptions
                && (self.large_conns.contains( &remote_addr) || self.large_conns.len() < config.max_large_connections);
            if !is_large_possible {
                let msg = if n > config.max_large_subscriptions || config.max_large_connections == 0 {
                    let max = if config.max_large_connections > 0 { config.max_large_subscriptions.max( config.max_subscriptions) } else { config.max_subscriptions };
                    format!("max number of NEXRAD station subscriptions ({max}) exceeded")
                } else {
                    format!("subscriptions of more than {} NEXRAD stations are currently not available (in use by other users)", config.max_subscriptions)
                };
                batch.push( (vec![remote_addr], error_msg( &msg)));
                batch.push( (vec![remote_addr], subscriptions_msg( self.store.as_ref(), &[], &current)));
                return
            }
        }

        //--- global limit on active stations (only checked if we would add stations)
        let others_want = |id: &String| self.configured.contains( id) || self.subscriptions.subscribers( id).iter().any( |a| *a != remote_addr);
        let wanted_after: HashSet<&String> = self.subscriptions.keys().filter( |id| others_want( id))
            .chain( self.configured.iter()).chain( target.iter()).collect();
        let n_new = target.iter().filter( |id| !self.is_wanted( id)).count();
        if n_new > 0 && wanted_after.len() > config.max_active_stations {
            batch.push( (vec![remote_addr], error_msg( &format!("max number of active NEXRAD stations ({}) reached", config.max_active_stations))));
            batch.push( (vec![remote_addr], subscriptions_msg( self.store.as_ref(), &[], &current)));
            return
        }

        //--- apply
        let removed: Vec<String> = current.difference( &target).cloned().collect();
        let added: Vec<String> = target.difference( &current).cloned().collect();
        for id in &removed { self.subscriptions.unsubscribe( &remote_addr, id); }
        self.deactivate( &removed);
        for id in &added { self.subscriptions.subscribe( remote_addr, id.clone()); }
        self.activate( &added, hself).await;

        if n > config.max_subscriptions { self.large_conns.insert( remote_addr); } else { self.large_conns.remove( &remote_addr); }
        if !added.is_empty() || !removed.is_empty() {
            info!("NEXRAD subscriptions of {remote_addr}: {n} stations (+{} -{}), {} active", added.len(), removed.len(), self.tasks.len());
        }

        let mut reply: Vec<String> = requested.into_iter().filter( |id| target.contains( id)).collect();
        reply.sort();
        reply.dedup();
        batch.push( (vec![remote_addr], subscriptions_msg( self.store.as_ref(), &reply, &target)));
        self.update_regions( batch);
    }

    fn unsubscribe (&mut self, remote_addr: SocketAddr, stations: Vec<String>, batch: &mut WsBatch) {
        let removed: Vec<String> = stations.into_iter().filter( |id| self.subscriptions.is_subscribed( &remote_addr, id)).collect();
        for id in &removed { self.subscriptions.unsubscribe( &remote_addr, id); }
        self.deactivate( &removed);
        if self.subscriptions.connection_count( &remote_addr) <= self.config.max_subscriptions { self.large_conns.remove( &remote_addr); }

        let current: HashSet<String> = self.subscriptions.connection_keys( &remote_addr).into_iter().collect();
        batch.push( (vec![remote_addr], subscriptions_msg( self.store.as_ref(), &[], &current)));
        if !removed.is_empty() { self.update_regions( batch); }
    }

    /* #endregion subscriptions */

    /* #region volumes ***********************************************************************/

    /// start a volume grid computation for a connection (at most one per connection and MAX_VOLUME_JOBS overall).
    /// The result is sent back to us as a VolumeComputed message
    fn compute_volume (&mut self, msg: ComputeVolume, hself: ActorHandle<NexradActorMsg>, batch: &mut WsBatch) {
        let remote_addr = msg.remote_addr;
        let reject = |batch: &mut WsBatch, text: &str| batch.push( (vec![remote_addr], error_msg( text)));

        let (Some(cfg), Some(client)) = (self.config.volume.clone(), self.client.clone()) else {
            return reject( batch, "NEXRAD volumes are not available")
        };
        if self.volume_jobs.contains( &remote_addr) { return reject( batch, "NEXRAD volume computation already in progress") }
        if self.volume_jobs.len() >= MAX_VOLUME_JOBS { return reject( batch, "NEXRAD volume computation busy - try again later") }

        let (config, cache_dir, catalog) = (self.config.clone(), self.cache_dir.clone(), self.catalog.clone());
        let date = msg.date.unwrap_or_else( Utc::now);
        let (name, bbox) = (msg.name, msg.bbox);
        let res = spawn( "nexrad-volume", async move {
            let permanent_dir = DATA_DIR.join( "volume");
            let result = compute_volume( &config, &cfg, &client, &cache_dir, Some(&permanent_dir), &catalog, &name, bbox, date).await
                .map_err( |e| e.to_string());
            let _ = hself.send_msg( VolumeComputed{ remote_addr, result }).await;
        });
        match res {
            Ok(_) => { self.volume_jobs.insert( remote_addr); }
            Err(e) => reject( batch, &format!("failed to start NEXRAD volume computation: {e:?}"))
        }
    }

    /// the requesting connection gets the new volume (to show it), all connections get the updated list of volumes
    /// (volume grids are shared between users)
    fn volume_computed (&mut self, remote_addr: SocketAddr, result: std::result::Result<VolumeResult,String>, batch: &mut WsBatch) {
        self.volume_jobs.remove( &remote_addr);
        match result {
            Ok(res) => {
                info!("NEXRAD volume {} ({}x{}x{}, {} stations) in {:?}", res.file, res.nx, res.ny, res.nz, res.sources.len(), res.compute_time);
                self.broadcast_volumes( batch);
                if self.connections.contains( &remote_addr) { batch.push( (vec![remote_addr], volume_msg( &res))); }
            }
            Err(e) => if self.connections.contains( &remote_addr) {
                batch.push( (vec![remote_addr], error_msg( &format!("NEXRAD volume computation failed: {e}"))))
            }
        }
    }

    fn save_volume (&mut self, msg: SaveVolume, batch: &mut WsBatch) {
        let (cache_dir, data_dir) = (self.volume_dir(), self.permanent_volume_dir());
        match save_volume_file( &msg.file, &cache_dir, &data_dir) {
            Ok(()) => {
                info!("NEXRAD volume {} saved to {:?}", msg.file, data_dir);
                self.broadcast_volumes( batch);
            }
            Err(e) => batch.push( (vec![msg.remote_addr], error_msg( &format!("failed to save NEXRAD volume: {e}"))))
        }
    }

    fn remove_volume (&mut self, msg: RemoveVolume, batch: &mut WsBatch) {
        let (cache_dir, data_dir) = (self.volume_dir(), self.permanent_volume_dir());
        if remove_volume_file( &msg.file, &[&cache_dir, &data_dir]) {
            info!("NEXRAD volume {} removed", msg.file);
        }
        self.broadcast_volumes( batch); // also if it was already removed (the client list might be outdated)
    }

    /// send the list of available volumes to all connections (volume grids are shared between users)
    fn broadcast_volumes (&self, batch: &mut WsBatch) {
        let all: Vec<SocketAddr> = self.connections.iter().cloned().collect();
        if !all.is_empty() { batch.push( (all, volumes_msg( &self.volume_list()))); }
    }

    fn volume_list (&self)->Vec<VolumeResult> {
        list_all_volume_files( &self.volume_dir(), &self.permanent_volume_dir())
    }

    /// transient volume grids (purged if there are more than `max_files`)
    fn volume_dir (&self)->PathBuf { self.cache_dir.join( "volume") }

    /// saved (permanent) volume grids
    fn permanent_volume_dir (&self)->PathBuf { DATA_DIR.join( "volume") }

    /* #endregion volumes */

    /* #region products **********************************************************************/

    /// update the store and execute the update_action, send the update to the subscribers of the station and then
    /// remove the files of dropped time steps (which are not referenced anymore after the update_action was executed)
    async fn add_products (&mut self, station: String, entries: Vec<NexradEntry>, batch: &mut WsBatch) {
        let Some(store) = &mut self.store else { return };
        let update = store.insert( &station, entries);
        if update.is_empty() { return }

        info!("new {} products (dropped {})", station, update.removed.len());
        self.update_action.execute( &update).await;

        let receivers = self.subscriptions.subscribers( &station);
        if !receivers.is_empty() { batch.push( (receivers, update_msg( &update))); }
        remove_files( &update.removed);

        if self.config.keep_volumes { // remove volumes that are not referenced by any product anymore
            if let Some(se) = store.station( &station) {
                for e in &update.removed {
                    if !se.has_scan( &e.scan_time) { remove_volume( &self.cache_dir, &station, &e.scan_time) }
                }
            }
        }

        for r in self.regions.iter_mut() {
            if r.region.contains( &station) { r.is_outdated = true; }
        }
    }

    /* #endregion products */

    /* #region mosaics ***********************************************************************/

    /// re-compute the mosaic regions from the wanted stations. Regions with the same stations keep their state and
    /// mosaics, mosaics of dropped regions are removed. Connections whose regions changed get a `regions` message
    fn update_regions (&mut self, batch: &mut WsBatch) {
        let Some(mc) = self.config.mosaic.clone() else { return };
        let eligible: Vec<Station> = self.catalog.iter()
            .filter( |s| self.is_wanted( &s.id) && (mc.include_tdwr || s.kind != RadarKind::Tdwr)).cloned().collect();
        let named: Vec<(String,Vec<String>)> = self.config.regions.iter().map( |r| (r.name.clone(), r.stations.clone())).collect();

        let mut old: Vec<RegionState> = std::mem::take( &mut self.regions);
        let mut regions: Vec<RegionState> = Vec::new();
        for group in compute_regions( &eligible, mc.region_link_m) {
            let ids: Vec<&str> = group.iter().map( |s| s.id.as_str()).collect();
            let id = crate::mosaic::region_id( &ids);
            if let Some(i) = old.iter().position( |r| r.region.id == id) {
                regions.push( old.swap_remove( i));
            } else {
                match MosaicRegion::new( group, mc.resolution_m, &named) {
                    Ok(region) => {
                        info!("new NEXRAD mosaic region {} ({} stations)", region.label, region.stations.len());
                        regions.push( RegionState { region: Arc::new(region), is_outdated: true, is_history_pending: true });
                    }
                    Err(e) => warn!("failed to create NEXRAD mosaic region: {e}")
                }
            }
        }
        for r in old { // dropped regions
            if let Some(store) = &mut self.store {
                let removed = store.remove_region_mosaics( &r.region.id);
                remove_mosaic_files( &removed);
            }
        }
        self.regions = regions;

        //--- notify connections whose regions changed
        let conns: Vec<SocketAddr> = self.connections.iter().copied().collect();
        for addr in conns {
            let keys = self.subscriptions.connection_keys( &addr);
            let mut rids: Vec<String> = self.regions.iter().filter( |r| keys.iter().any( |k| r.region.contains( k))).map( |r| r.region.id.clone()).collect();
            rids.sort();
            if self.conn_regions.get( &addr) != Some( &rids) {
                let regions: Vec<&MosaicRegion> = self.regions.iter().filter( |r| rids.contains( &r.region.id)).map( |r| r.region.as_ref()).collect();
                batch.push( (vec![addr], regions_msg( &regions, self.store.as_ref())));
                self.conn_regions.insert( addr, rids);
            }
        }
    }

    /// connections that were notified about a region
    fn region_receivers (&self, region: &str)->Vec<SocketAddr> {
        self.conn_regions.iter().filter( |(_,rids)| rids.iter().any( |r| r == region)).map( |(a,_)| *a).collect()
    }

    /// compute new mosaics in a blocking task for the regions (with the most subscribers, max_regions) that have updates
    /// since their last mosaics or need their history. Results are sent back to us as a MosaicsComputed message
    fn check_mosaics (&mut self, hself: ActorHandle<NexradActorMsg>) {
        let (Some(builder), Some(store), Some(mc)) = (&self.mosaic_builder, &self.store, &self.config.mosaic) else { return };
        if self.is_mosaic_running { return }

        // region priorities: number of connections that subscribed region stations (pre-configured count as one)
        let mut prio: Vec<(usize,usize)> = self.regions.iter().enumerate()
            .filter( |(_,r)| r.region.stations.len() <= mc.max_region_stations)
            .map( |(i,r)| {
                let ids = r.region.station_ids();
                let n = self.subscriptions.subscribers_of( ids.iter()).len() + if ids.iter().any( |id| self.configured.contains( id)) { 1 } else { 0 };
                (i, n)
            }).collect();
        prio.sort_by( |a,b| b.1.cmp( &a.1));
        prio.truncate( mc.max_regions);

        let mut jobs: Vec<MosaicJob> = Vec::new();
        for (i,_) in prio {
            let r = &self.regions[i];
            let is_backfilled = r.region.stations.iter().all( |s| self.tasks.get( &s.id).map( |t| t.is_backfilled).unwrap_or(true));
            let do_history = r.is_history_pending && is_backfilled;
            if !(do_history || r.is_outdated) { continue }

            for product in &self.config.products {
                let station_entries: Vec<Vec<NexradEntry>> = r.region.stations.iter()
                    .filter_map( |s| store.station( &s.id).and_then( |se| se.product( *product)).map( |pe| pe.entries.iter().cloned().collect()))
                    .collect();
                let input_sets = if do_history {
                    history_inputs( &station_entries, mc.interval, mc.max_age, mc.max_mosaics)
                } else {
                    let latest = station_entries.iter().filter_map( |es| es.last());
                    let inputs = mosaic_inputs( latest, mc.max_age);
                    if inputs.is_empty() { vec![] } else { vec![inputs] }
                };
                if !input_sets.is_empty() { jobs.push( (r.region.clone(), *product, input_sets)); }
            }

            let r = &mut self.regions[i];
            r.is_outdated = false;
            if do_history { r.is_history_pending = false; }
        }
        if jobs.is_empty() { return }

        self.is_mosaic_running = true;
        let builder = builder.clone();
        let paths = store.entry_paths();
        let res = spawn( "nexrad-mosaic", async move {
            let mosaics = tokio::task::spawn_blocking( move || {
                let mut builder = builder.lock().unwrap();
                builder.retain_cached( &paths);
                let mut mosaics = Vec::new();
                for (region, product, input_sets) in jobs {
                    for inputs in input_sets {
                        match builder.build( &region, product, &inputs) {
                            Ok(m) => mosaics.push(m),
                            Err(e) => warn!("failed to compute {} {} mosaic: {e}", region.label, product.name())
                        }
                    }
                }
                mosaics
            }).await.unwrap_or_default();
            let _ = hself.send_msg( MosaicsComputed{ mosaics }).await;
        });
        if let Err(e) = res { warn!("failed to spawn mosaic task: {e}"); self.is_mosaic_running = false; }
    }

    fn add_mosaics (&mut self, mosaics: Vec<NexradMosaic>, batch: &mut WsBatch) {
        self.is_mosaic_running = false;
        let max_mosaics = self.config.mosaic.as_ref().map( |mc| mc.max_mosaics).unwrap_or(1);

        for m in mosaics {
            let Some(region) = self.regions.iter().find( |r| r.region.id == m.region).map( |r| r.region.clone()) else {
                remove_mosaic_files( &[m]); // region was dropped while we were computing
                continue
            };
            let Some(store) = &mut self.store else { return };
            info!("new {} {} mosaic {} ({} stations, {} polygons, {} vertices, {:?})", region.label, m.product.name(), m.date.format("%H:%M:%SZ"),
                  m.stations.len(), m.n_polygons, m.n_vertices, m.compute_time);
            let update = store.add_mosaic( m, max_mosaics);
            let is_dropped = update.removed.iter().any( |r| r.path == update.added.path);
            let receivers = self.region_receivers( &region.id);
            if !is_dropped && !receivers.is_empty() { batch.push( (receivers, mosaic_msg( &update))); }
            let removed: Vec<NexradMosaic> = update.removed.into_iter().filter( |r| is_dropped || r.path != update.added.path).collect();
            remove_mosaic_files( &removed);
        }
    }

    /* #endregion mosaics */
}

impl_actor! { match msg for Actor<NexradActor<I,U,A>, NexradActorMsg>
    where I: DataRefAction<NexradStore> + Send + Sync, U: DataRefAction<NexradUpdate> + Send + Sync, A: DataAction<WsBatch> + Send + Sync
    as

    AddConnection => cont! {
        let mut batch = Vec::new();
        self.add_connection( msg.0, &mut batch);
        self.send( batch).await;
    }

    RemoveConnection => cont! {
        let mut batch = Vec::new();
        self.remove_connection( &msg.0, &mut batch);
        self.send( batch).await;
    }

    Subscribe => cont! {
        let mut batch = Vec::new();
        let hself = self.hself.clone();
        self.subscribe( msg.remote_addr, msg.stations, msg.replace, &hself, &mut batch).await;
        self.send( batch).await;
    }

    Unsubscribe => cont! {
        let mut batch = Vec::new();
        self.unsubscribe( msg.remote_addr, msg.stations, &mut batch);
        self.send( batch).await;
    }

    ComputeVolume => cont! {
        let mut batch = Vec::new();
        let hself = self.hself.clone();
        self.compute_volume( msg, hself, &mut batch);
        self.send( batch).await;
    }

    SaveVolume => cont! {
        let mut batch = Vec::new();
        self.save_volume( msg, &mut batch);
        self.send( batch).await;
    }

    RemoveVolume => cont! {
        let mut batch = Vec::new();
        self.remove_volume( msg, &mut batch);
        self.send( batch).await;
    }

    VolumeComputed => cont! {
        let mut batch = Vec::new();
        self.volume_computed( msg.remote_addr, msg.result, &mut batch);
        self.send( batch).await;
    }

    ExecSnapshotAction => cont! {
        if let Some(store) = &self.store {
            msg.0.execute( store).await;
        } else {
            warn!("ignoring snapshot request for uninitialized NEXRAD store");
        }
    }

    ProductsComputed => cont! {
        let mut batch = Vec::new();
        self.add_products( msg.station, msg.entries, &mut batch).await;
        self.send( batch).await;
    }

    BackfillDone => cont! {
        if let Some(task) = self.tasks.get_mut( &msg.0) { task.is_backfilled = true; }
    }

    MosaicsComputed => cont! {
        let mut batch = Vec::new();
        self.add_mosaics( msg.mosaics, &mut batch);
        self.send( batch).await;
    }

    _Timer_ => cont! {
        match msg.id {
            MOSAIC_TIMER => { let hself = self.hself.clone(); self.check_mosaics( hself); }
            LINGER_TIMER => self.check_linger().await,
            _ => {}
        }
    }

    _Start_ => cont! {
        let hself = self.hself.clone();
        if let Err(e) = self.start( hself).await {
            error!("failed to start NEXRAD import: {e}");
            odin_common::report_config_error( format!("failed to start NEXRAD import: {e}"));
        }
    }

    _Terminate_ => stop! {
        for task in self.tasks.values() { task.handle.abort() }
        for timer in &self.timers { timer.abort() }
    }
}

/* #region station tasks **********************************************************************************************/

/// the import task of a single station. `known` are the scan times of volumes we already have (from our cache)
async fn run_station (hself: ActorHandle<NexradActorMsg>, config: Arc<NexradConfig>, client: S3Client, cache_dir: PathBuf,
                      station: Station, mut known: Vec<DateTime<Utc>>, permits: Arc<Semaphore>) {
    let id = station.id.clone();
    let now = Utc::now();

    //--- initial listing and backfill (volumes are at least 3.5min apart, so 2*backfill*10min is more than enough).
    // We import the newest volume first so that clients get a current time step as soon as possible
    let window = TimeDelta::minutes( (20 * config.backfill.max(1) as i64).max(60));
    let mut recent: Vec<VolumeInfo> = match list_volumes_between( &client, &config.bucket, &id, now - window, now).await {
        Ok(vs) => vs,
        Err(e) => { warn!("failed to list {id} volumes: {e}"); Vec::new() }
    };

    let n = recent.len();
    for v in recent[n.saturating_sub( config.backfill.max(1))..].iter().rev() {
        if !known.contains( &v.scan_time) {
            known.push( v.scan_time);
            if !import_volume( &hself, &config, &client, &cache_dir, &station, v, &permits).await { return } // actor gone
        }
    }
    if hself.send_msg( BackfillDone( id.clone())).await.is_err() { return }

    let mut last: Option<VolumeInfo> = recent.last().cloned();
    truncate_front( &mut recent, TIMING_WINDOW);

    //--- periodic updates
    loop {
        let next = VolumeTiming::from_volumes( &recent)
            .map( |t| t.next_expected( DEFAULT_INTERVAL, DEFAULT_DELAY) + config.check_delay)
            .unwrap_or_else( || Utc::now() + config.retry_delay);
        sleep_until( next).await;

        loop { // poll until there is a new volume
            match list_new_volumes( &client, &config.bucket, &id, last.as_ref()).await {
                Ok(vs) if !vs.is_empty() => {
                    for v in vs {
                        if !known.contains( &v.scan_time) {
                            known.push( v.scan_time);
                            if !import_volume( &hself, &config, &client, &cache_dir, &station, &v, &permits).await { return }
                        }
                        last = Some( v.clone());
                        recent.push( v);
                    }
                    truncate_front( &mut recent, TIMING_WINDOW);
                    truncate_front( &mut known, 4 * config.max_downloads.max( TIMING_WINDOW));
                    break
                }
                Ok(_) => debug!("no new {id} volume yet"),
                Err(e) => warn!("failed to list {id} volumes: {e}")
            }
            tokio::time::sleep( config.retry_delay).await;
        }
    }
}

/// volumes after `last` (sorted by scan time). This also lists dates after the date of `last` (UTC day boundaries)
async fn list_new_volumes (client: &S3Client, bucket: &str, id: &str, last: Option<&VolumeInfo>)->Result<Vec<VolumeInfo>> {
    let today = Utc::now().date_naive();
    match last {
        Some(last) => {
            let mut date = last.scan_time.date_naive();
            let mut volumes = list_volumes( client, bucket, id, date, Some( &last.key)).await?;
            while date < today {
                date = date.succ_opt().ok_or( op_failed!("invalid date"))?;
                volumes.extend( list_volumes( client, bucket, id, date, None).await?);
            }
            Ok(volumes)
        }
        None => list_volumes( client, bucket, id, today, None).await
    }
}

/// download, decode and process a volume (bounded by `permits`), sending the computed products to the actor. Returns
/// false if the actor does not accept messages anymore. Processing errors are reported but don't stop the station task
async fn import_volume (hself: &ActorHandle<NexradActorMsg>, config: &Arc<NexradConfig>, client: &S3Client, cache_dir: &Path,
                        station: &Station, volume: &VolumeInfo, permits: &Arc<Semaphore>)->bool {
    let Ok(_permit) = permits.acquire().await else { return false };
    match process_volume( config, client, cache_dir, station, volume).await {
        Ok(entries) => hself.send_msg( ProductsComputed{ station: station.id.clone(), entries }).await.is_ok(),
        Err(e) => { warn!("failed to import {}: {e}", volume.name()); true }
    }
}

async fn process_volume (config: &Arc<NexradConfig>, client: &S3Client, cache_dir: &Path, station: &Station, volume: &VolumeInfo)->Result<Vec<NexradEntry>> {
    let data = download_volume( client, &config.bucket, volume).await?;
    if config.keep_volumes {
        let path = volume_path( cache_dir, volume);
        if let Some(dir) = path.parent() { std::fs::create_dir_all( dir)?; }
        std::fs::write( &path, &data)?;
    }

    let (config, cache_dir, station, scan_time) = (config.clone(), cache_dir.to_path_buf(), station.clone(), volume.scan_time);
    tokio::task::spawn_blocking( move || {
        let scan = decode_volume( data)?;
        compute_products( &scan, &station, &config.products, scan_time, config.resolution_m, config.min_dbz, &cache_dir)
    }).await.map_err( |e| op_failed!("processing task failed: {e}"))?
}

/// remove a kept volume (we don't know the version suffix of the volume name, i.e. we match the station/time prefix)
fn remove_volume (cache_dir: &Path, station: &str, scan_time: &DateTime<Utc>) {
    let dir = cache_dir.join( station).join( "volumes");
    let prefix = format!("{station}{}", scan_time.format("%Y%m%d_%H%M%S"));
    if let Ok(rd) = std::fs::read_dir( &dir) {
        for de in rd.flatten() {
            if de.file_name().to_str().map( |n| n.starts_with( &prefix)).unwrap_or(false) { let _ = std::fs::remove_file( de.path()); }
        }
    }
}

async fn sleep_until (t: DateTime<Utc>) {
    if let Ok(d) = (t - Utc::now()).to_std() { tokio::time::sleep( d).await; }
}

fn truncate_front<T> (v: &mut Vec<T>, max_len: usize) {
    if v.len() > max_len { v.drain( ..v.len() - max_len); }
}

/* #endregion station tasks */

/* #region server actions *********************************************************************************************/

/// init_action for SpaServer integration: registers the WMS layers of all cached time steps and notifies the server
pub fn server_init_action (hserver: ActorHandle<SpaServerMsg>, actor_id: &str, wms: Arc<NexradWms>)->impl DataRefAction<NexradStore> {
    dataref_action!(
        let sender_id: Arc<String> = Arc::new( actor_id.to_string()),
        let wms: Arc<NexradWms> = wms,
        let hserver: ActorHandle<SpaServerMsg> = hserver => |store: &NexradStore| {
            for e in store.entries() {
                if let Err(err) = wms.add_entry( e) { eprintln!("failed to add NEXRAD WMS layer {}: {err}", e.layer_name()) }
            }
            Ok( hserver.try_send_msg( DataAvailable::new::<NexradStore>(sender_id) )? )
        }
    )
}

/// update_action for SpaServer integration: adds and removes WMS layers (clients are notified by the actor through
/// its send_action)
pub fn server_update_action (wms: Arc<NexradWms>)->impl DataRefAction<NexradUpdate> {
    dataref_action!( let wms: Arc<NexradWms> = wms => |update: &NexradUpdate| {
        wms.apply_update( update);
        Ok(())
    })
}

/* #endregion server actions */
