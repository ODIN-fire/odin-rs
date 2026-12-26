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

//! the [`OrbitalMosaicActor`] builds true color mosaics for the completed overpasses of (possibly several) satellites
//! and publishes them as WMS layers. It is a downstream actor of the [`crate::OverpassActor`]s of its satellites, which
//! send it completed overpasses ([`MosaicOverpasses`]). The sensor specific parts (which satellites, how to find the
//! tiles of an overpass) are provided by a [`MosaicSource`] (e.g. [`crate::sentinel2::Sentinel2MosaicSource`]).
//!
//! Since tiles become available over several hours (and possibly out of order) we use an early availability policy:
//!  - polling for tiles starts `initial_delay` after the overpass end and is repeated every `poll_interval`
//!  - new tiles are imported and the mosaic is rebuilt (with a new version)
//!  - a mosaic is published once it has at least `min_tile_fraction` of the expected tiles (or at the end of polling),
//!    after that each new version is re-published
//!  - polling stops once we have `complete_tile_fraction` of the expected tiles and `quiet_polls` consecutive polls did
//!    not find new tiles, or `max_poll_duration` after the overpass end
//!
//! Mosaics are kept for `max_age` after the overpass end, after which the WMS layer and the mosaic directory are removed.
//! Imports are processed sequentially in a background task (one overpass at a time, with concurrent tile imports) so that
//! the actor stays responsive. Existing mosaics are re-used when the actor is restarted.

use std::{collections::HashSet, fs, path::{Path, PathBuf}, sync::Arc, time::Duration};
use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use odin_build::pkg_cache_dir;
use odin_actor::prelude::*;
use odin_job::JobScheduler;
use odin_common::{datetime::{self, deserialize_duration}, fs::EnvPathBuf};
use odin_gdal::wms_srv::{WmsConfig, WmsLayer, WmsLayerConfig, WmsService, WmsStyleConfig};
use crate::{
    Overpass,
    errors::{OdinOrbitalError, Result, op_failed},
    mosaic::{MosaicOptions, MosaicTileSource, build_mosaic, find_latest_mosaic, get_tile_paths, import_tiles, remove_old_versions, res_deg}
};

/// how often we check for due polls and expired mosaics
const CHECK_INTERVAL: Duration = Duration::from_secs(60);

/* #region config and source *****************************************************************************************/

#[derive(Deserialize, Debug, Clone)]
pub struct OrbitalMosaicConfig {
    /// optional area of interest \[west,south,east,north\] in degrees - if not set we import the whole overpass
    pub bbox: Option<[f64;4]>,

    /// delay after overpass end until we start polling for tiles
    #[serde(deserialize_with="deserialize_duration")]
    pub initial_delay: Duration,

    /// interval between polls for new tiles
    #[serde(deserialize_with="deserialize_duration")]
    pub poll_interval: Duration,

    /// max time after overpass end we poll for new tiles
    #[serde(deserialize_with="deserialize_duration")]
    pub max_poll_duration: Duration,

    /// how long after overpass end we keep mosaics (older overpasses are ignored)
    #[serde(deserialize_with="deserialize_duration")]
    pub max_age: Duration,

    /// fraction of expected tiles we need to publish a mosaic
    pub min_tile_fraction: f64,

    /// fraction of expected tiles after which we stop polling once there are no new tiles
    pub complete_tile_fraction: f64,

    /// number of consecutive polls without new tiles after which a (complete) mosaic is final
    pub quiet_polls: usize,

    /// lossy WEBP quality [1-100] of stored tiles
    pub quality: u8,

    /// max number of concurrent tile imports
    pub max_jobs: usize,

    /// the WMS for the mosaic layers
    pub wms: WmsConfig,
}

/// the sensor specific parts of mosaic construction
#[async_trait]
pub trait MosaicSource: Send + Sync + 'static {
    /// short name of the source (used as the name of the mosaic root directory)
    fn name (&self)->&str;

    /// do we build mosaics for this satellite
    fn handles (&self, sat_id: u32)->bool;

    /// can this overpass have data (e.g. passive optical instruments only acquire during daytime)
    fn has_data (&self, overpass: &Overpass)->bool;

    /// unique name of the mosaic (and WMS layer) for an overpass
    fn mosaic_name (&self, overpass: &Overpass)->String;

    /// human readable title for the WMS layer
    fn mosaic_title (&self, overpass: &Overpass)->String;

    /// resolution of the tiles in meters
    fn res_m (&self)->f64;

    /// number of tiles we expect for the overpass (inside of the optional bbox), if known
    fn expected_tiles (&self, overpass: &Overpass, bbox: Option<[f64;4]>)->Option<usize>;

    /// the currently available tiles of the overpass (inside of the optional bbox)
    async fn get_tile_sources (&self, client: &reqwest::Client, overpass: &Overpass, bbox: Option<[f64;4]>)->Result<Vec<MosaicTileSource>>;
}

/* #endregion config and source */

/* #region published data ********************************************************************************************/

/// client visible information about a published mosaic
#[derive(Serialize, Debug, Clone)]
#[serde(rename_all="camelCase")]
pub struct MosaicInfo {
    pub sat_id: u32,
    pub start: i64, // overpass start (epoch millis) - together with sat_id this identifies the overpass
    pub end: i64,   // overpass end (epoch millis)
    pub layer: String, // WMS layer name
    pub version: u32,  // increases with each rebuild (clients have to reload images)
    pub n_tiles: usize,
    pub n_expected: Option<usize>,
    pub bounds: [f64;4], // west, south, east, north in degrees
    pub complete: bool, // no more updates expected
}

/// snapshot of all published mosaics
pub struct MosaicStore {
    pub mosaics: Vec<MosaicInfo>,
}

impl MosaicStore {
    pub fn to_json (&self)->String { serde_json::to_string( &self.mosaics).unwrap_or_else( |_| "[]".to_string()) }
}

/// changes of published mosaics
#[derive(Serialize, Debug, Clone, Default)]
pub struct MosaicUpdate {
    pub updated: Vec<MosaicInfo>,
    pub removed: Vec<String>, // layer names
}

impl MosaicUpdate {
    pub fn is_empty (&self)->bool { self.updated.is_empty() && self.removed.is_empty() }
    pub fn to_json (&self)->String { serde_json::to_string( self).unwrap_or_else( |_| "{}".to_string()) }
}

/* #endregion published data */

/// internal state of a mosaic
struct MosaicEntry {
    overpass: Arc<Overpass>,
    name: String,
    dir: PathBuf,
    n_expected: Option<usize>,
    n_tiles: usize,
    built: Option<(u32,PathBuf)>, // latest built version and its GTI
    info: Option<MosaicInfo>,     // set once published
    next_poll: DateTime<Utc>,
    quiet: usize,  // consecutive polls without new tiles
    done: bool,    // no more polling
}

impl MosaicEntry {
    fn end (&self)->DateTime<Utc> { self.overpass.end }
}

/// result of a background import task
#[derive(Debug)]
pub struct ImportResult {
    n_found: usize,     // tiles found for the overpass
    n_new: usize,       // successfully imported new tiles
    n_failed: usize,
    n_tiles: usize,     // tiles in the mosaic dir
    built: Option<(u32,PathBuf)>,
}

pub struct OrbitalMosaicActor<S,I,U> where S: MosaicSource, I: DataRefAction<MosaicStore>, U: DataRefAction<MosaicUpdate> {
    config: OrbitalMosaicConfig,
    source: Arc<S>,
    wms: Arc<WmsService>,
    client: reqwest::Client,
    root_dir: PathBuf,

    entries: Vec<MosaicEntry>, // sorted by overpass end
    busy: Option<String>,      // name of the mosaic that is currently imported
    scheduler: JobScheduler,

    init_action: I,
    update_action: U,
}

impl<S,I,U> OrbitalMosaicActor<S,I,U> where S: MosaicSource, I: DataRefAction<MosaicStore>, U: DataRefAction<MosaicUpdate> {
    pub fn new (config: OrbitalMosaicConfig, source: S, wms: Arc<WmsService>, init_action: I, update_action: U)->Self {
        let root_dir = pkg_cache_dir!().join("mosaics").join( source.name());
        Self::with_root_dir( config, source, wms, root_dir, init_action, update_action)
    }

    pub fn with_root_dir (config: OrbitalMosaicConfig, source: S, wms: Arc<WmsService>, root_dir: PathBuf, init_action: I, update_action: U)->Self {
        OrbitalMosaicActor {
            config, source: Arc::new( source), wms, client: reqwest::Client::new(), root_dir,
            entries: Vec::new(), busy: None, scheduler: JobScheduler::new(), init_action, update_action
        }
    }

    fn snapshot (&self)->MosaicStore {
        MosaicStore { mosaics: self.entries.iter().filter_map( |e| e.info.clone()).collect() }
    }

    async fn start (&mut self, hself: ActorHandle<OrbitalMosaicActorMsg>)->Result<()> {
        if let Err(e) = fs::create_dir_all( &self.root_dir) {
            eprintln!("ERROR: cannot create mosaic dir {:?}: {e}", self.root_dir);
            return Err( e.into())
        }
        self.scheduler.run()?;
        self.scheduler.schedule_repeated( CHECK_INTERVAL, CHECK_INTERVAL, move |_ctx| {
            hself.try_send_msg( CheckMosaics{});
        })?;

        self.init_action.execute( &self.snapshot()).await;
        Ok(())
    }

    /// add new completed overpasses (from any of our OverpassActors)
    async fn add_overpasses (&mut self, overpasses: Vec<Arc<Overpass>>) {
        let now = datetime::utc_now();
        let min_end = now - delta( self.config.max_age);
        let mut update = MosaicUpdate::default();

        for o in overpasses {
            if !self.source.handles( o.sat_id) || !self.source.has_data( &o) || o.end < min_end { continue }
            let name = self.source.mosaic_name( &o);
            if self.entries.iter().any( |e| e.name == name) { continue }

            let dir = self.root_dir.join( &name);
            let n_expected = self.source.expected_tiles( &o, self.config.bbox);
            let mut entry = MosaicEntry {
                overpass: o.clone(), name, dir, n_expected, n_tiles: 0, built: None, info: None,
                next_poll: (o.end + delta( self.config.initial_delay)).max( now), quiet: 0, done: false
            };

            // re-use an existing mosaic (e.g. after restart)
            if let Some((version, gti)) = find_latest_mosaic( &entry.dir) {
                entry.n_tiles = get_tile_paths( &entry.dir).map( |ts| ts.len()).unwrap_or(0);
                entry.built = Some( (version, gti));
                entry.done = now > o.end + delta( self.config.max_poll_duration);
                match self.publish( &mut entry) {
                    Ok(()) => if let Some(info) = &entry.info { update.updated.push( info.clone()) },
                    Err(e) => eprintln!("ERROR: failed to publish existing mosaic {}: {e}", entry.name)
                }
            }

            info!("new mosaic entry {} (expected tiles: {:?})", entry.name, entry.n_expected);
            self.entries.push( entry);
        }

        self.entries.sort_by_key( |e| e.end());
        if !update.is_empty() { self.update_action.execute( &update).await; }
    }

    /// add (or replace) the WMS layer for the latest built version and update the published info
    fn publish (&self, entry: &mut MosaicEntry)->Result<()> {
        let Some((version, gti)) = &entry.built else { return Err( op_failed!("no mosaic built for {}", entry.name)) };

        let layer = WmsLayer::new( &WmsLayerConfig {
            name: entry.name.clone(),
            title: self.source.mosaic_title( &entry.overpass),
            descr: None,
            path: EnvPathBuf( gti.clone()),
            nodata: vec![],
            styles: vec![ WmsStyleConfig::Rgba ],
        }, None)?;
        let bounds = layer.geo_bounds;
        self.wms.add_layer( layer); // replaces previous version and removes its cached images
        remove_old_versions( &entry.dir, *version);

        entry.info = Some( MosaicInfo {
            sat_id: entry.overpass.sat_id,
            start: entry.overpass.start.timestamp_millis(),
            end: entry.overpass.end.timestamp_millis(),
            layer: entry.name.clone(),
            version: *version,
            n_tiles: entry.n_tiles,
            n_expected: entry.n_expected,
            bounds,
            complete: entry.done,
        });
        info!("published mosaic {} version {} with {} tiles", entry.name, version, entry.n_tiles);
        Ok(())
    }

    /// periodic check: remove expired mosaics and start the next due import
    async fn check (&mut self, hself: ActorHandle<OrbitalMosaicActorMsg>) {
        let now = datetime::utc_now();
        let min_end = now - delta( self.config.max_age);
        let mut update = MosaicUpdate::default();

        // remove expired mosaics (unless we are importing them)
        let busy = self.busy.clone();
        let (expired, keep): (Vec<MosaicEntry>, Vec<MosaicEntry>) = std::mem::take( &mut self.entries).into_iter()
            .partition( |e| e.end() < min_end && busy.as_ref() != Some(&e.name));
        self.entries = keep;
        for e in expired {
            if self.wms.remove_layer( &e.name) { update.removed.push( e.name.clone()) }
            remove_mosaic_dir( &e.dir);
            info!("removed expired mosaic {}", e.name);
        }
        self.remove_orphan_dirs( min_end);

        if !update.is_empty() { self.update_action.execute( &update).await; }

        // start the next due import
        if self.busy.is_none() {
            let due = self.entries.iter().filter( |e| !e.done && e.next_poll <= now).min_by_key( |e| e.next_poll).map( |e| e.name.clone());
            if let Some(name) = due {
                self.start_import( &name, hself);
            }
        }
    }

    /// remove mosaic dirs we don't have entries for and that have not been modified within max_age
    fn remove_orphan_dirs (&self, min_end: DateTime<Utc>) {
        let Ok(rd) = fs::read_dir( &self.root_dir) else { return };
        for e in rd.filter_map( |e| e.ok()) {
            let path = e.path();
            if !path.is_dir() || self.entries.iter().any( |m| m.dir == path) { continue }
            let modified = e.metadata().and_then( |m| m.modified()).map( |t| DateTime::<Utc>::from(t)).unwrap_or( min_end);
            if modified < min_end {
                remove_mosaic_dir( &path);
                info!("removed orphan mosaic dir {:?}", path);
            }
        }
    }

    fn start_import (&mut self, name: &str, hself: ActorHandle<OrbitalMosaicActorMsg>) {
        let Some(entry) = self.entries.iter().find( |e| e.name == name) else { return };
        let task = ImportTask {
            source: self.source.clone(),
            client: self.client.clone(),
            overpass: entry.overpass.clone(),
            dir: entry.dir.clone(),
            bbox: self.config.bbox,
            n_tiles: entry.n_tiles,
            version: entry.built.as_ref().map( |(v,_)| v + 1).unwrap_or(0),
            opts: MosaicOptions { quality: self.config.quality, max_jobs: self.config.max_jobs, ..MosaicOptions::default() },
        };
        info!("start import of mosaic {name}");
        self.busy = Some( name.to_string());

        let name = name.to_string();
        tokio::spawn( async move {
            let result = task.run().await.map_err( |e| e.to_string());
            if let Err(e) = hself.send_msg( MosaicImported { name, result }).await {
                eprintln!("ERROR: failed to report mosaic import result: {e}");
            }
        });
    }

    async fn import_done (&mut self, msg: MosaicImported) {
        self.busy = None;
        let now = datetime::utc_now();
        let config = self.config.clone();
        let Some(idx) = self.entries.iter().position( |e| e.name == msg.name) else { return };
        let mut entry = self.entries.remove( idx);

        match msg.result {
            Ok(r) => {
                info!("import of {}: {} found, {} new, {} failed, {} total", entry.name, r.n_found, r.n_new, r.n_failed, r.n_tiles);
                if r.n_new == 0 { entry.quiet += 1 } else { entry.quiet = 0 }
                entry.n_tiles = r.n_tiles;
                let new_version = r.built.is_some();
                if r.built.is_some() { entry.built = r.built }

                let past_deadline = now > entry.end() + delta( config.max_poll_duration);
                let fraction = |f: f64| entry.n_expected.map( |n| entry.n_tiles as f64 >= f * n as f64).unwrap_or( entry.n_tiles > 0);
                let enough = fraction( config.min_tile_fraction);
                let complete = fraction( config.complete_tile_fraction);

                let was_done = entry.done;
                entry.done = past_deadline || (entry.info.is_some() && complete && entry.quiet >= config.quiet_polls);

                let should_publish = entry.built.is_some() && (
                    (new_version && (entry.info.is_some() || enough || past_deadline)) ||  // new version
                    (entry.info.is_none() && past_deadline) ||                             // publish what we have at the end
                    (entry.info.is_some() && entry.done && !was_done)                      // final update
                );
                if should_publish {
                    match self.publish( &mut entry) {
                        Ok(()) => if let Some(info) = &entry.info {
                            self.update_action.execute( &MosaicUpdate { updated: vec![info.clone()], removed: vec![] }).await;
                        },
                        Err(e) => { eprintln!("ERROR: failed to publish mosaic {}: {e}", entry.name); }
                    }
                }
            }
            Err(e) => {
                eprintln!("ERROR: mosaic import of {} failed: {e}", entry.name);
                error!("mosaic import of {} failed: {e}", entry.name);
                if now > entry.end() + delta( config.max_poll_duration) { entry.done = true }
            }
        }

        entry.next_poll = now + delta( config.poll_interval);
        self.entries.insert( idx, entry);
    }

    async fn exec_snapshot (&mut self, action: DynDataRefAction<MosaicStore>) {
        action.execute( &self.snapshot()).await;
    }
}

fn delta (d: Duration)->TimeDelta { TimeDelta::from_std( d).unwrap_or( TimeDelta::zero()) }

fn remove_mosaic_dir (dir: &Path) {
    if let Err(e) = fs::remove_dir_all( dir) { eprintln!("ERROR: failed to remove mosaic dir {:?}: {e}", dir) }
}

/// the background task to import new tiles of an overpass and rebuild its mosaic
struct ImportTask<S: MosaicSource> {
    source: Arc<S>,
    client: reqwest::Client,
    overpass: Arc<Overpass>,
    dir: PathBuf,
    bbox: Option<[f64;4]>,
    n_tiles: usize, // tiles in the current mosaic
    version: u32,   // version to build
    opts: MosaicOptions,
}

impl<S: MosaicSource> ImportTask<S> {
    async fn run (self)->Result<ImportResult> {
        let sources = self.source.get_tile_sources( &self.client, &self.overpass, self.bbox).await?;
        let n_found = sources.len();
        if n_found == 0 && !self.dir.is_dir() { // nothing yet
            return Ok( ImportResult { n_found, n_new: 0, n_failed: 0, n_tiles: 0, built: None })
        }
        fs::create_dir_all( &self.dir)?;

        let existing: HashSet<String> = get_tile_paths( &self.dir)?.iter()
            .filter_map( |p| p.file_stem().and_then( |s| s.to_str()).map( |s| s.to_string())).collect();
        let new_sources: Vec<MosaicTileSource> = sources.into_iter().filter( |s| !existing.contains( &s.id)).collect();

        let (mut n_new, mut n_failed) = (0, 0);
        if !new_sources.is_empty() {
            for (src, res) in import_tiles( &self.client, &new_sources, &self.dir, &self.opts, |_,_| {}).await {
                match res {
                    Ok(_) => n_new += 1,
                    Err(e) => { n_failed += 1; eprintln!("ERROR: failed to import mosaic tile {} from {}: {e}", src.id, src.url) }
                }
            }
        }

        let tiles = get_tile_paths( &self.dir)?;
        let n_tiles = tiles.len();
        let built = if n_tiles > 0 && (n_tiles != self.n_tiles || find_latest_mosaic( &self.dir).is_none()) {
            let lat = self.bbox.or_else( || self.overpass.swath_bbox()).map( |b| (b[1] + b[3]) / 2.0).unwrap_or(0.0);
            let res = res_deg( self.source.res_m(), lat);
            let (dir, quality, version) = (self.dir.clone(), self.opts.quality, self.version);
            let gti = tokio::task::spawn_blocking( move || build_mosaic( &dir, &tiles, res, quality, version)).await
                .map_err( |e| op_failed!("mosaic build task failed: {e}"))??;
            Some( (version, gti))
        } else {
            None
        };

        Ok( ImportResult { n_found, n_new, n_failed, n_tiles, built })
    }
}

/* #region messages **************************************************************************************************/

/// completed overpasses from an OverpassActor
#[derive(Debug,Clone)] pub struct MosaicOverpasses( pub Vec<Arc<Overpass>>);

/// internal periodic check message
#[derive(Debug,Clone)] pub struct CheckMosaics{}

/// internal message from import tasks
#[derive(Debug)] pub struct MosaicImported { name: String, result: std::result::Result<ImportResult,String> }

/// external message to execute an action with the current published mosaics
#[derive(Debug)] pub struct ExecMosaicSnapshotAction( pub DynDataRefAction<MosaicStore>);

define_actor_msg_set! { pub OrbitalMosaicActorMsg = MosaicOverpasses | CheckMosaics | MosaicImported | ExecMosaicSnapshotAction }

impl_actor! { match msg for Actor<OrbitalMosaicActor<S,I,U>, OrbitalMosaicActorMsg>
    where S: MosaicSource, I: DataRefAction<MosaicStore>, U: DataRefAction<MosaicUpdate>
    as

    _Start_ => cont! {
        let hself = self.hself.clone();
        if let Err(e) = self.start( hself).await { error!("mosaic actor start failed: {e}") }
    }

    MosaicOverpasses => cont! {
        self.add_overpasses( msg.0).await;
        let hself = self.hself.clone();
        self.check( hself).await; // start imports that are due right away (e.g. after restart)
    }

    CheckMosaics => cont! {
        let hself = self.hself.clone();
        self.check( hself).await;
    }

    MosaicImported => cont! {
        self.import_done( msg).await;
        let hself = self.hself.clone();
        self.check( hself).await; // start the next due import right away
    }

    ExecMosaicSnapshotAction => cont! {
        self.exec_snapshot( msg.0).await;
    }

    _Terminate_ => stop! {
        self.scheduler.abort();
    }
}

/* #endregion messages */
