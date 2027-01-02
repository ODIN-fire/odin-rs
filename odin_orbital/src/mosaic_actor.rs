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
//!  - new tiles are imported and the mosaic is rebuilt (with a new version). Large imports are processed in chunks of
//!    `rebuild_tiles` tiles, i.e. the mosaic is rebuilt (and possibly re-published) after each chunk so that partial
//!    mosaics become visible while the import is still running
//!  - a mosaic is published once it has at least `min_tile_fraction` of the expected tiles (or at the end of polling),
//!    after that each new version is re-published
//!  - polling stops once we have `complete_tile_fraction` of the expected tiles and `quiet_polls` consecutive polls did
//!    not find new tiles, or `max_poll_duration` after the overpass end
//!
//! Mosaics are kept for `max_age` after the overpass end, after which the WMS layer and the mosaic directory are removed.
//! Imports are processed sequentially in a background task (one overpass at a time, with concurrent tile imports) so that
//! the actor stays responsive. If several imports are due the newest overpass goes first, a running import of an older
//! overpass yields at its next chunk boundary to a newer one that becomes due (and resumes after it). Existing mosaics are re-used
//! when the actor is restarted (left over temporary files of aborted imports are removed). Incomplete existing mosaics
//! that are past their poll deadline are polled once more.

use uom::si::f64::Length;
use odin_common::{angle::Latitude, geo::{GeoRect, wsen_degrees}};
use std::{collections::HashSet, fs, path::{Path, PathBuf}, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::Duration};
use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use odin_build::pkg_cache_dir;
use odin_actor::prelude::*;
use odin_job::JobScheduler;
use odin_common::{datetime::{self, deserialize_duration}, fs::EnvPathBuf};
use odin_gdal::{truecolor::TrueColorConfig, wms_srv::{WmsConfig, WmsLayer, WmsLayerConfig, WmsService, WmsStyleConfig}};
use crate::{
    Overpass,
    errors::{OdinOrbitalError, Result, op_failed},
    mosaic::{self, MosaicOptions, MosaicTileSource, TileImport, build_mosaic, find_latest_mosaic, get_tile_paths, import_tiles, remove_old_versions, remove_temp_files, res_deg}
};

/// how often we check for due polls and expired mosaics
const CHECK_INTERVAL: Duration = Duration::from_secs(60);

/* #region config and source *****************************************************************************************/

/// the sensor specific [`MosaicSource`] of an [`OrbitalMosaicConfig`]
#[derive(Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MosaicSourceKind {
    /// Sentinel-2 MSI (10m) tone corrected L1C TCI tiles ([`crate::sentinel2::Sentinel2L1cMosaicSource`])
    #[default] Sentinel2,
    /// Sentinel-3 OLCI (300m) granules rendered from L1 radiances ([`crate::sentinel3_olci::Sentinel3OlciMosaicSource`])
    Sentinel3Olci,
    /// JPSS (NOAA-20/21) VIIRS (400m) granules rendered from SDR reflectances ([`crate::jpss_viirs::JpssViirsMosaicSource`])
    JpssViirs,
}

#[derive(Deserialize, Debug, Clone)]
pub struct OrbitalMosaicConfig {
    /// the sensor specific source of the mosaics (default is Sentinel2)
    #[serde(default)]
    pub source: MosaicSourceKind,

    /// optional area of interest - if not set we import the whole overpass
    pub bbox: Option<GeoRect>,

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

    /// number of new tiles after which the mosaic is rebuilt (and re-published) during an import
    #[serde(default="default_rebuild_tiles")]
    pub rebuild_tiles: usize,

    /// render parameters for sources that compute true colors from radiances (e.g. Sentinel-3 OLCI)
    #[serde(default)]
    pub true_color: TrueColorConfig,

    /// the WMS for the mosaic layers. If there are several mosaic actors they share the WMS of the first config
    pub wms: WmsConfig,
}

fn default_rebuild_tiles ()->usize { 20 }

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

    /// (nominal) resolution of the tiles
    fn res (&self)->Length;

    /// number of tiles we expect for the overpass (inside of the optional bbox), if known
    fn expected_tiles (&self, overpass: &Overpass, bbox: Option<&GeoRect>)->Option<usize>;

    /// the currently available tiles of the overpass (inside of the optional bbox)
    async fn get_tile_sources (&self, client: &reqwest::Client, overpass: &Overpass, bbox: Option<&GeoRect>)->Result<Vec<MosaicTileSource>>;

    /// import a tile into `dir` as `<tile-id>.tif` (a RGBA GeoTIFF with alpha band and internal overviews, see
    /// [`crate::mosaic`]), unless it already exists. `res` is the (dx,dy) EPSG:4326 cell size \[deg\] of the mosaic,
    /// which has to be used by sources that render tiles in EPSG:4326 (cell edges aligned to multiples of `res`). The
    /// default implementation downloads a RGB raster from the tile URL and converts it
    async fn import_tile (&self, client: &reqwest::Client, src: &MosaicTileSource, dir: &Path, opts: &MosaicOptions, _res: (f64,f64))->Result<TileImport> {
        mosaic::import_tile( client, src, dir, opts).await
    }
}

/* #endregion config and source */

/* #region published data ********************************************************************************************/

/// client visible information about a published mosaic
#[derive(Serialize, Debug, Clone)]
#[serde(rename_all="camelCase")]
pub struct MosaicInfo {
    pub source: String, // name of the MosaicSource
    pub sat_id: u32,
    pub start: i64, // overpass start (epoch millis) - together with sat_id this identifies the overpass
    pub end: i64,   // overpass end (epoch millis)
    pub layer: String, // WMS layer name
    pub version: u32,  // increases with each rebuild (clients have to reload images)
    pub n_tiles: usize,
    pub n_expected: Option<usize>,
    #[serde(with="wsen_degrees")]
    pub bounds: GeoRect, // serialized as [west,south,east,north] degrees
    pub complete: bool, // no more updates expected
}

/// snapshot of all published mosaics of a source
#[derive(Serialize, Debug, Clone)]
pub struct MosaicStore {
    pub source: String,
    pub mosaics: Vec<MosaicInfo>,
}

impl MosaicStore {
    /// `{"source": <name>, "mosaics": [..]}`
    pub fn to_json (&self)->String { serde_json::to_string( self).unwrap_or_else( |_| "{}".to_string()) }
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
    yielded: bool,      // stopped before all new tiles were imported (a newer overpass is due)
}

pub struct OrbitalMosaicActor<S,I,U> where S: MosaicSource, I: DataRefAction<MosaicStore>, U: DataRefAction<MosaicUpdate> {
    config: OrbitalMosaicConfig,
    source: Arc<S>,
    wms: Arc<WmsService>,
    client: reqwest::Client,
    root_dir: PathBuf,

    entries: Vec<MosaicEntry>, // sorted by overpass end
    busy: Option<String>,      // name of the mosaic that is currently imported
    yield_import: Arc<AtomicBool>, // tells the running import to stop at the next chunk boundary (newer overpass is due)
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
            entries: Vec::new(), busy: None, yield_import: Arc::new( AtomicBool::new( false)), scheduler: JobScheduler::new(), init_action, update_action
        }
    }

    fn snapshot (&self)->MosaicStore {
        MosaicStore { source: self.source.name().to_string(), mosaics: self.entries.iter().filter_map( |e| e.info.clone()).collect() }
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
            let n_expected = self.source.expected_tiles( &o, self.config.bbox.as_ref());
            let mut entry = MosaicEntry {
                overpass: o.clone(), name, dir, n_expected, n_tiles: 0, built: None, info: None,
                next_poll: (o.end + delta( self.config.initial_delay)).max( now), quiet: 0, done: false
            };

            // re-use an existing mosaic (e.g. after restart)
            if let Some((version, gti)) = find_latest_mosaic( &entry.dir) {
                entry.n_tiles = get_tile_paths( &entry.dir).map( |ts| ts.len()).unwrap_or(0);
                entry.built = Some( (version, gti));
                // an incomplete mosaic past its poll deadline (e.g. an import interrupted by a server crash) gets one
                // more poll - the missing tiles are usually still available. That poll ends polling (past deadline)
                entry.done = now > o.end + delta( self.config.max_poll_duration)
                    && Self::has_fraction( &entry, self.config.complete_tile_fraction);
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
        let [w, s, e, n] = layer.geo_bounds; // mosaic cell edges can be (slightly) outside of the valid range
        let bounds = GeoRect::from_wsen_degrees( w.max(-180.0), s.max(-90.0), e.min(180.0), n.min(90.0));
        self.wms.add_layer( layer); // replaces previous version and removes its cached images
        remove_old_versions( &entry.dir, *version);

        entry.info = Some( MosaicInfo {
            source: self.source.name().to_string(),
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

        // start the next due import (newest overpass first - that's the one users are most likely interested in). A running
        // import of an older overpass is asked to yield at its next chunk boundary (it resumes after the newer one)
        if let Some(busy) = &self.busy {
            let busy_end = self.entries.iter().find( |e| &e.name == busy).map( |e| e.end());
            if let Some(busy_end) = busy_end {
                if let Some(newer) = self.entries.iter().find( |e| !e.done && e.next_poll <= now && e.end() > busy_end) {
                    if !self.yield_import.swap( true, Ordering::Relaxed) {
                        info!("import of mosaic {busy} yields to newer overpass {}", newer.name);
                    }
                }
            }
        } else {
            let due = self.entries.iter().filter( |e| !e.done && e.next_poll <= now).max_by_key( |e| e.end()).map( |e| e.name.clone());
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
            name: name.to_string(),
            hself: hself.clone(),
            source: self.source.clone(),
            client: self.client.clone(),
            overpass: entry.overpass.clone(),
            dir: entry.dir.clone(),
            bbox: self.config.bbox.clone(),
            n_tiles: entry.n_tiles,
            version: entry.built.as_ref().map( |(v,_)| v + 1).unwrap_or(0),
            rebuild_tiles: self.config.rebuild_tiles.max(1),
            yield_import: self.yield_import.clone(),
            opts: MosaicOptions { quality: self.config.quality, max_jobs: self.config.max_jobs, ..MosaicOptions::default() },
        };
        info!("start import of mosaic {name}");
        self.busy = Some( name.to_string());
        self.yield_import.store( false, Ordering::Relaxed);

        let name = name.to_string();
        tokio::spawn( async move {
            let result = task.run().await.map_err( |e| e.to_string());
            if let Err(e) = hself.send_msg( MosaicImported { name, result }).await {
                eprintln!("ERROR: failed to report mosaic import result: {e}");
            }
        });
    }

    /// has the mosaic at least `f` of its expected tiles (or any tiles if we don't know how many to expect)
    fn has_fraction (entry: &MosaicEntry, f: f64)->bool {
        entry.n_expected.map( |n| entry.n_tiles as f64 >= f * n as f64).unwrap_or( entry.n_tiles > 0)
    }

    /// intermediate build of a running import - publish if the mosaic is already published or has enough tiles
    async fn import_progress (&mut self, msg: MosaicProgress) {
        let min_fraction = self.config.min_tile_fraction;
        let Some(idx) = self.entries.iter().position( |e| e.name == msg.name) else { return };
        let mut entry = self.entries.remove( idx);
        entry.n_tiles = msg.n_tiles;
        entry.built = Some( msg.built);

        if entry.info.is_some() || Self::has_fraction( &entry, min_fraction) {
            match self.publish( &mut entry) {
                Ok(()) => if let Some(info) = &entry.info {
                    self.update_action.execute( &MosaicUpdate { updated: vec![info.clone()], removed: vec![] }).await;
                },
                Err(e) => { eprintln!("ERROR: failed to publish mosaic {}: {e}", entry.name); }
            }
        }
        self.entries.insert( idx, entry);
    }

    async fn import_done (&mut self, msg: MosaicImported) {
        self.busy = None;
        let now = datetime::utc_now();
        let config = self.config.clone();
        let Some(idx) = self.entries.iter().position( |e| e.name == msg.name) else { return };
        let mut entry = self.entries.remove( idx);
        let mut yielded = false;

        match msg.result {
            Ok(r) => {
                info!("import of {}: {} found, {} new, {} failed, {} total{}", entry.name, r.n_found, r.n_new, r.n_failed, r.n_tiles,
                      if r.yielded { " (yielded to newer overpass)" } else { "" });
                if r.n_new == 0 && !r.yielded { entry.quiet += 1 } else { entry.quiet = 0 }
                entry.n_tiles = r.n_tiles;
                let new_version = r.built.is_some() || r.n_new > 0; // intermediate builds might not have been published
                if r.built.is_some() { entry.built = r.built }

                let past_deadline = now > entry.end() + delta( config.max_poll_duration);
                let enough = Self::has_fraction( &entry, config.min_tile_fraction);
                let complete = Self::has_fraction( &entry, config.complete_tile_fraction);

                let was_done = entry.done;
                entry.done = !r.yielded && (past_deadline || (entry.info.is_some() && complete && entry.quiet >= config.quiet_polls));
                yielded = r.yielded;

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

        // a yielded import continues as soon as the newer overpass is done (no poll interval)
        entry.next_poll = if yielded { now } else { now + delta( config.poll_interval) };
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
    name: String,
    hself: ActorHandle<OrbitalMosaicActorMsg>, // to report intermediate builds
    source: Arc<S>,
    client: reqwest::Client,
    overpass: Arc<Overpass>,
    dir: PathBuf,
    bbox: Option<GeoRect>,
    n_tiles: usize, // tiles in the current mosaic
    version: u32,   // first version to build
    rebuild_tiles: usize, // chunk size of new tiles after which we rebuild the mosaic
    yield_import: Arc<AtomicBool>, // set by the actor if we should stop after the current chunk
    opts: MosaicOptions,
}

impl<S: MosaicSource> ImportTask<S> {
    async fn run (mut self)->Result<ImportResult> {
        let sources = self.source.get_tile_sources( &self.client, &self.overpass, self.bbox.as_ref()).await?;
        let n_found = sources.len();
        if n_found == 0 && !self.dir.is_dir() { // nothing yet
            return Ok( ImportResult { n_found, n_new: 0, n_failed: 0, n_tiles: 0, built: None, yielded: false })
        }
        fs::create_dir_all( &self.dir)?;
        remove_temp_files( &self.dir); // left over from aborted imports (we are the only writer of this dir)

        let existing: HashSet<String> = get_tile_paths( &self.dir)?.iter()
            .filter_map( |p| p.file_stem().and_then( |s| s.to_str()).map( |s| s.to_string())).collect();
        let new_sources: Vec<MosaicTileSource> = sources.into_iter().filter( |s| !existing.contains( &s.id)).collect();

        let lat = self.bbox.as_ref().map( |r| r.to_wsen_degrees()).or_else( || self.overpass.swath_bbox()).map( |b| (b[1] + b[3]) / 2.0).unwrap_or(0.0);
        let res = res_deg( self.source.res(), Latitude::from_degrees( lat));

        // import in chunks, rebuilding the mosaic after each chunk (except the last one) so that it can be published early
        let (mut n_new, mut n_failed, mut yielded) = (0, 0, false);
        let chunks: Vec<&[MosaicTileSource]> = new_sources.chunks( self.rebuild_tiles).collect();
        for (i, chunk) in chunks.iter().enumerate() {
            if i > 0 && self.yield_import.load( Ordering::Relaxed) { yielded = true; break } // resumed later
            let n_new_chunk = self.import_chunk( chunk, res, &mut n_failed).await;
            n_new += n_new_chunk;

            if i+1 < chunks.len() && n_new_chunk > 0 && !self.yield_import.load( Ordering::Relaxed) { // final build follows if we yield
                let tiles = get_tile_paths( &self.dir)?;
                let n_tiles = tiles.len();
                match self.build( tiles, res).await {
                    Ok(built) => {
                        self.n_tiles = n_tiles;
                        let msg = MosaicProgress { name: self.name.clone(), n_tiles, built };
                        if let Err(e) = self.hself.send_msg( msg).await { eprintln!("ERROR: failed to report mosaic progress: {e}") }
                    }
                    Err(e) => eprintln!("ERROR: intermediate build of mosaic {} failed: {e}", self.name) // try again at the end
                }
            }
        }

        let tiles = get_tile_paths( &self.dir)?;
        let n_tiles = tiles.len();
        let built = if n_tiles > 0 && (n_tiles != self.n_tiles || find_latest_mosaic( &self.dir).is_none()) {
            Some( self.build( tiles, res).await?)
        } else {
            None
        };

        Ok( ImportResult { n_found, n_new, n_failed, n_tiles, built, yielded })
    }

    /// import a chunk of new tiles, returning the number of successfully imported tiles
    async fn import_chunk (&self, chunk: &[MosaicTileSource], res: (f64,f64), n_failed: &mut usize)->usize {
        let mut n_new = 0;
        for (src, r) in import_tiles( &self.source, &self.client, chunk, &self.dir, &self.opts, res, |_,_| {}).await {
            match r {
                Ok(_) => n_new += 1,
                Err(e) => { *n_failed += 1; eprintln!("ERROR: failed to import mosaic tile {} from {}: {e}", src.id, src.url) }
            }
        }
        n_new
    }

    /// build the next mosaic version from `tiles`
    async fn build (&mut self, tiles: Vec<PathBuf>, res: (f64,f64))->Result<(u32,PathBuf)> {
        let (dir, quality, version) = (self.dir.clone(), self.opts.quality, self.version);
        let gti = tokio::task::spawn_blocking( move || build_mosaic( &dir, &tiles, res, quality, version)).await
            .map_err( |e| op_failed!("mosaic build task failed: {e}"))??;
        self.version += 1;
        Ok( (version, gti))
    }
}

/* #region messages **************************************************************************************************/

/// completed overpasses from an OverpassActor
#[derive(Debug,Clone)] pub struct MosaicOverpasses( pub Vec<Arc<Overpass>>);

/// internal periodic check message
#[derive(Debug,Clone)] pub struct CheckMosaics{}

/// internal message from import tasks for intermediate builds
#[derive(Debug)] pub struct MosaicProgress { name: String, n_tiles: usize, built: (u32,PathBuf) }

/// internal message from import tasks
#[derive(Debug)] pub struct MosaicImported { name: String, result: std::result::Result<ImportResult,String> }

/// external message to execute an action with the current published mosaics
#[derive(Debug)] pub struct ExecMosaicSnapshotAction( pub DynDataRefAction<MosaicStore>);

define_actor_msg_set! { pub OrbitalMosaicActorMsg = MosaicOverpasses | CheckMosaics | MosaicProgress | MosaicImported | ExecMosaicSnapshotAction }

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

    MosaicProgress => cont! {
        self.import_progress( msg).await;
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
