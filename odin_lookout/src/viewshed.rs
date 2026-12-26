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

//! on-demand, bounded viewshed computation for subscribed cameras.
//!
//! Viewsheds are computed when the first client requests one for a camera (not for all cameras), in a bounded number of
//! blocking worker tasks outside of the actor. Most of the cost is the extraction of the DEM area (~5s cold, see
//! `odin_lookout.md`), the viewshed itself takes <1s. To make DEM areas reusable (by nearby cameras and by mobile
//! cameras that move within an area) DEM areas are anchored at a grid of `max_dist/2` cells in UTM coordinates, each
//! one covering the max distance from all positions within its cell.
//!
//! Results of fixed (PTZ, static) cameras are kept in `$ODIN_ROOT/data/odin_lookout/vsh/<source>/` with a file name
//! that includes position and height (i.e. they are only re-computed if the camera moves or its configured height
//! changes). Results of mobile cameras are transient and stored in the cache dir. Mobile camera viewsheds are re-computed
//! while there is interest, if the camera moved more than `move_threshold` and the last computation is at least
//! `min_interval` old

use std::{collections::{HashMap,HashSet}, net::SocketAddr, path::PathBuf, sync::Arc, time::{Duration,Instant}};
use serde::Deserialize;
use tokio::sync::Semaphore;

use odin_build::{pkg_cache_dir, pkg_data_dir};
use odin_actor::prelude::*;
use odin_common::{BoundingBox, datetime::{EpochMillis, deserialize_duration}, fs::{ensure_writable_dir, gzip_path}, geo::GeoPoint,
    json_writer::JsonWriter, utm::geo_to_utm};
use odin_dem::{DemImgType, DemSRS, DemSource, ResampleAlg, dem_cache_dir, get_res_dem_filename};
use odin_gdal::{open_dataset, viewshed::{DEFAULT_CURV_COEFF, ViewshedParams, write_viewshed_geojson}};

use crate::{actor::{LookoutActorMsg, ViewshedResult}, errors::{op_failed, Result}, ws_msg, Camera};
use odin_common::{fs::sanitize_filename, fname::FilenameBuilder};

fn default_max_dist()->f64 { 40000.0 }
fn default_res()->f64 { 30.0 }
fn default_min_patch()->usize { 50 }
fn default_simplify()->f64 { 30.0 }
fn default_max_jobs()->usize { 1 }
fn default_move_threshold()->f64 { 250.0 }
fn default_min_interval()->Duration { Duration::from_secs(60) }

#[derive(Deserialize,Debug,Clone)]
pub struct ViewshedConfig {
    #[serde(default="default_max_dist")]
    pub max_dist: f64,        // [m] max viewshed distance
    #[serde(default="default_res")]
    pub res: f64,             // [m] DEM grid resolution
    #[serde(default)]
    pub target_height: f64,   // [m] height of visible targets above ground
    #[serde(default="default_min_patch")]
    pub min_patch: usize,     // min number of grid cells for visible/invisible patches (smaller ones get merged)
    #[serde(default="default_simplify")]
    pub simplify: f64,        // [m] polygon simplification tolerance
    #[serde(default="default_max_jobs")]
    pub max_jobs: usize,      // max concurrent viewshed computations (cold DEM extraction can take several GB of memory)
    #[serde(default="default_move_threshold")]
    pub move_threshold: f64,  // [m] min distance a mobile camera has to move before its viewshed is re-computed
    #[serde(default="default_min_interval", deserialize_with="deserialize_duration")]
    pub min_interval: Duration, // min time between viewshed computations of the same mobile camera
}

impl Default for ViewshedConfig {
    fn default()->Self {
        ViewshedConfig {
            max_dist: default_max_dist(), res: default_res(), target_height: 0.0, min_patch: default_min_patch(),
            simplify: default_simplify(), max_jobs: default_max_jobs(), move_threshold: default_move_threshold(),
            min_interval: default_min_interval()
        }
    }
}

/// the observer of a viewshed computation
#[derive(Debug,Clone,PartialEq)]
pub struct Observer {
    pub lon: f64,
    pub lat: f64,
    pub height: f64, // above ground [m]
}

impl Observer {
    pub fn of (camera: &Camera)->Self {
        Observer{ lon: camera.position.longitude_degrees(), lat: camera.position.latitude_degrees(), height: camera.height_above_ground }
    }

    /// approximate distance in meters (good enough for move thresholds)
    pub fn distance_to (&self, other: &Observer)->f64 {
        let dy = (self.lat - other.lat) * 111_320.0;
        let dx = (self.lon - other.lon) * 111_320.0 * self.lat.to_radians().cos();
        (dx*dx + dy*dy).sqrt()
    }
}

#[derive(Debug,Clone)]
pub enum VshStatus {
    Computing,
    Available{ url: String, date: EpochMillis },
    Unavailable(String),
}

impl VshStatus {
    pub fn is_computing (&self)->bool { matches!( self, VshStatus::Computing) }
}

struct VshEntry {
    status: VshStatus,
    interest: HashSet<SocketAddr>,
    observer: Option<Observer>,     // of last (or current) computation
    computed: Option<Instant>,      // start of last computation
    pending: Option<Observer>,      // re-computation request while computing (mobile cameras)
}

/// the per-camera viewshed states and the bounded job execution
pub struct ViewshedManager {
    config: ViewshedConfig,
    dem: Option<DemSource>,
    entries: HashMap<Arc<str>,VshEntry>,
    permits: Arc<Semaphore>,
}

impl ViewshedManager {
    pub fn new (config: ViewshedConfig, dem: Option<DemSource>)->Self {
        let permits = Arc::new( Semaphore::new( config.max_jobs.max(1)));
        ViewshedManager { config, dem, entries: HashMap::new(), permits }
    }

    /// a client requests the viewshed of `camera`. Returns the status message for the requesting client (other interested
    /// clients are notified once the computation is done)
    pub fn request (&mut self, remote_addr: SocketAddr, camera: &Camera, hself: &ActorHandle<LookoutActorMsg>)->String {
        let observer = Observer::of( camera);
        let entry = self.entries.entry( camera.key.clone()).or_insert_with( || {
            VshEntry{ status: VshStatus::Unavailable("not computed".into()), interest: HashSet::new(), observer: None, computed: None, pending: None }
        });
        entry.interest.insert( remote_addr);

        let is_current = entry.observer.as_ref().map( |o| *o == observer).unwrap_or(false);
        if !(is_current && !matches!( entry.status, VshStatus::Unavailable(_))) && !entry.status.is_computing() {
            self.start( camera, observer, hself);
        }
        status_msg( &camera.key, &self.entries[&camera.key].status)
    }

    pub fn release (&mut self, remote_addr: &SocketAddr, key: &str) {
        if let Some(e) = self.entries.get_mut( key) { e.interest.remove( remote_addr); }
    }

    pub fn remove_connection (&mut self, remote_addr: &SocketAddr) {
        for e in self.entries.values_mut() { e.interest.remove( remote_addr); }
    }

    /// the camera is no longer active - drop its state (results of fixed cameras are kept in files)
    pub fn remove_camera (&mut self, key: &str) {
        if let Some(e) = self.entries.get( key) && !e.status.is_computing() { self.entries.remove( key); }
    }

    /// the current status message of `key` if there is one
    pub fn current_status_msg (&self, key: &str)->Option<String> {
        self.entries.get( key).map( |e| status_msg( key, &e.status))
    }

    /// check if a camera update requires a re-computation (mobile cameras with interest that moved enough).
    /// Returns the receivers and status message if a computation was started
    pub fn camera_updated (&mut self, camera: &Camera, hself: &ActorHandle<LookoutActorMsg>)->Option<(Vec<SocketAddr>,String)> {
        if !camera.kind.is_mobile() { return None }
        let observer = Observer::of( camera);
        let entry = self.entries.get_mut( &camera.key)?;
        if entry.interest.is_empty() { return None }

        let moved = entry.observer.as_ref().map( |o| o.distance_to( &observer) > self.config.move_threshold || (o.height - observer.height).abs() > 0.1 * o.height.max(10.0)).unwrap_or(true);
        if !moved { return None }

        if entry.status.is_computing() {
            entry.pending = Some( observer);
            None
        } else if entry.computed.map( |t| t.elapsed() >= self.config.min_interval).unwrap_or(true) {
            self.start( camera, observer, hself);
            let e = &self.entries[&camera.key];
            Some( (e.interest.iter().copied().collect(), status_msg( &camera.key, &e.status)))
        } else {
            None
        }
    }

    /// a computation finished. Returns receivers and status message
    pub fn handle_result (&mut self, res: ViewshedResult, camera: Option<&Camera>, hself: &ActorHandle<LookoutActorMsg>)->Option<(Vec<SocketAddr>,String)> {
        let entry = self.entries.get_mut( &res.key)?;
        entry.status = match res.result {
            Ok(Some(url)) => VshStatus::Available{ url, date: EpochMillis::now() },
            Ok(None) => VshStatus::Unavailable("no visible terrain (outside of DEM coverage?)".into()),
            Err(e) => { eprintln!("viewshed computation for {} failed: {e}", res.key); VshStatus::Unavailable( e) }
        };
        let receivers: Vec<SocketAddr> = entry.interest.iter().copied().collect();
        let msg = status_msg( &res.key, &entry.status);

        // a mobile camera that moved while we were computing
        if let Some(observer) = entry.pending.take() && let Some(camera) = camera && !receivers.is_empty() {
            self.start( camera, observer, hself);
        }
        if receivers.is_empty() { None } else { Some( (receivers, msg)) }
    }

    fn start (&mut self, camera: &Camera, observer: Observer, hself: &ActorHandle<LookoutActorMsg>) {
        let Some(entry) = self.entries.get_mut( &camera.key) else { return };
        entry.observer = Some( observer.clone());
        entry.computed = Some( Instant::now());

        let Some(dem) = self.dem.clone() else {
            entry.status = VshStatus::Unavailable("no DEM configured".into());
            return
        };

        let job = VshJob::new( camera, observer, &self.config);

        // fixed camera viewsheds might already be stored
        if !job.is_mobile && job.result_path().is_file() {
            entry.status = VshStatus::Available{ url: job.url(), date: EpochMillis::now() };
            return
        }

        entry.status = VshStatus::Computing;
        let permits = self.permits.clone();
        let hself = hself.clone();
        let _ = spawn( "viewshed", async move {
            let Ok(_permit) = permits.acquire_owned().await else { return };
            let key = job.key.clone();
            let handle = tokio::runtime::Handle::current();
            let result = match tokio::task::spawn_blocking( move || job.compute( &dem, &handle)).await {
                Ok(Ok(res)) => Ok(res),
                Ok(Err(e)) => Err( e.to_string()),
                Err(e) => Err( format!("viewshed task failed: {e}"))
            };
            let _ = hself.send_msg( ViewshedResult{ key, result }).await;
        });
    }
}

/// the JSON status message for a camera viewshed: `{"viewshed":{"key":..,"status":"available","url":..,"date":..}}`
pub fn status_msg (key: &str, status: &VshStatus)->String {
    let mut w = JsonWriter::with_capacity(256);
    w.write_object( |w| {
        w.write_field("key", key);
        match status {
            VshStatus::Computing => w.write_field("status", "computing"),
            VshStatus::Available{url,date} => {
                w.write_field("status", "available");
                w.write_field("url", url.as_str());
                w.write_field("date", date.millis());
            }
            VshStatus::Unavailable(reason) => {
                w.write_field("status", "unavailable");
                w.write_field("reason", reason.as_str());
            }
        }
    });
    ws_msg( "viewshed", w.as_str())
}

/// the viewshed base dir for fixed cameras
pub fn fixed_vsh_dir ()->PathBuf { pkg_data_dir!().join("vsh") }

/// the viewshed base dir for mobile cameras
pub fn mobile_vsh_dir ()->PathBuf { pkg_cache_dir!().join("vsh") }

/// the path of the stored viewshed of a fixed (PTZ, static) camera, which might not exist yet. Stored viewsheds are
/// used by the server instead of computing them on demand
pub fn fixed_vsh_path (camera: &Camera)->PathBuf {
    VshJob::new( camera, Observer::of( camera), &ViewshedConfig::default()).result_path()
}

/// compute and store the viewshed of a fixed camera with the parameters of `config` (overwriting a stored viewshed).
/// This is blocking and has to be called from a thread outside the async runtime of `rt` (which is used to retrieve the
/// DEM area). Returns the path of the stored viewshed or None if there is no visible terrain (outside of DEM coverage).
/// Used to pre-compute the viewsheds of selected cameras (see `compute_vsh` tool)
pub fn compute_fixed_viewshed (camera: &Camera, config: &ViewshedConfig, dem: &DemSource, rt: &tokio::runtime::Handle)->Result<Option<PathBuf>> {
    if camera.kind.is_mobile() { return Err( op_failed!("no stored viewsheds for mobile camera {}", camera.key)) }

    let job = VshJob::new( camera, Observer::of( camera), config);
    let path = job.result_path();
    Ok( job.compute( dem, rt)?.map( |_| path))
}

struct VshJob {
    key: Arc<str>,
    source: String,
    id: String,
    is_mobile: bool,
    observer: Observer,
    config: ViewshedConfig,
}

impl VshJob {
    fn new (camera: &Camera, observer: Observer, config: &ViewshedConfig)->Self {
        VshJob {
            key: camera.key.clone(), source: camera.source.to_string(), id: camera.id.to_string(),
            is_mobile: camera.kind.is_mobile(), observer, config: config.clone()
        }
    }

    /// file name (without .gz) - fixed camera names include position and height (e.g. `2154__-121.8343_37.1193__8m.geojson`),
    /// mobile camera names the time (see [ODIN filename convention](https://odin-fire.org/book/conventions.html))
    fn filename (&self)->String {
        let fb = FilenameBuilder::new().push_str( &self.id);
        if self.is_mobile {
            fb.push_hmsfz_epoch_millis( EpochMillis::now()).finish( "geojson")
        } else {
            let pos = GeoPoint::from_lon_lat_degrees( self.observer.lon, self.observer.lat);
            fb.push_geo_point( &pos, 4).push_float_unit( self.observer.height, 0, "m").finish( "geojson")
        }
    }

    fn dir (&self)->PathBuf {
        let base = if self.is_mobile { mobile_vsh_dir() } else { fixed_vsh_dir() };
        base.join( sanitize_filename( &self.source))
    }

    fn result_path (&self)->PathBuf { self.dir().join( format!("{}.gz", self.filename())) }

    fn url (&self)->String { format!("lookout-vsh/{}/{}", sanitize_filename( &self.source), self.filename()) }

    /// compute the viewshed (blocking). Returns the URL of the result or None if there is no visible area
    fn compute (self, dem_src: &DemSource, rt: &tokio::runtime::Handle)->Result<Option<String>> {
        let filename = self.filename(); // mobile names are time based - compute once
        let dir = self.dir();
        ensure_writable_dir( &dir).map_err( |e| op_failed!("cannot write viewshed dir {dir:?}: {e}"))?;

        let pos = GeoPoint::from_lon_lat_degrees( self.observer.lon, self.observer.lat);
        let utm = geo_to_utm( &pos).ok_or( op_failed!("invalid camera position {pos:?}"))?;
        let (x, y) = (utm.easting.round(), utm.northing.round());
        let epsg = utm.utm_zone.epsg();
        let srs = DemSRS::from_epsg( epsg).ok_or( op_failed!("unsupported UTM zone {epsg}"))?;

        let bbox = dem_area( x, y, self.config.max_dist, self.config.res);
        let alg = ResampleAlg::Bilinear;
        let dem_path = dem_cache_dir().join( get_res_dem_filename( "lookout", epsg, &bbox, self.config.res, self.config.res, alg, "tif"));
        if !dem_path.is_file() {
            rt.block_on( dem_src.get_res_dem( &bbox, srs, self.config.res, self.config.res, alg, DemImgType::TIF, &dem_path))?;
        }
        let dem = open_dataset( &dem_path)?;

        let params = ViewshedParams {
            observer_height: self.observer.height,
            target_height: self.config.target_height,
            max_distance: self.config.max_dist,
            curv_coeff: DEFAULT_CURV_COEFF,
            min_patch_cells: self.config.min_patch,
            simplify: self.config.simplify,
            precision: 5,
        };
        let props = format!( r#"{{"key":"{}","lon":{:.5},"lat":{:.5},"height":{},"targetHeight":{},"maxDist":{}}}"#,
                             self.key, self.observer.lon, self.observer.lat, params.observer_height, params.target_height, params.max_distance);
        let path = dir.join( &filename);
        let n_polys = write_viewshed_geojson( &dem, x, y, &params, &props, &path)?;
        if n_polys == 0 {
            let _ = std::fs::remove_file( &path);
            return Ok(None)
        }

        gzip_path( &path).map_err( |e| op_failed!("failed to compress viewshed {path:?}: {e}"))?; // served as <name>.geojson
        std::fs::remove_file( &path)?;

        Ok( Some( format!("lookout-vsh/{}/{}", sanitize_filename( &self.source), filename)))
    }
}

/// the DEM area for an observer at UTM position (x,y). Areas are anchored at a grid with `max_dist/2` cell size and
/// cover `max_dist` from all positions within a cell, i.e. nearby (or moving) cameras share the same DEM file
pub fn dem_area (x: f64, y: f64, max_dist: f64, res: f64)->BoundingBox<f64> {
    let cell = (max_dist / 2.0).max( res);
    let cx = (x / cell).round() * cell;
    let cy = (y / cell).round() * cell;
    let d = (max_dist + cell / 2.0 + 2.0 * res).ceil();
    BoundingBox::new( cx - d, cy - d, cx + d, cy + d)
}
