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

//! micro service for true color snapshots of Sentinel-2 overpasses (see [`crate::sentinel2_snapshot`]). Snapshots are
//! stored permanently as `$ODIN_ROOT/data/odin_orbital/snapshot/<dataset-path>/<filename>.*` and can be annotated by
//! users (label rectangles and attributes), e.g. to collect training data for AI models. Dataset paths have max
//! [`MAX_SNAPSHOT_PATH_DEPTH`] levels. This service requires the [`crate::overpass_service::OrbitalOverpassService`]
//! (JS module, satellites and overpasses).
//!
//! HTTP routes (relative to the app):
//!   - POST `orbital-snapshot` (`{overpass, bbox, path, filename}`): capture a snapshot. `overpass` is the (cache)
//!     filename of the overpass, `bbox` is `[west,south,east,north]` (degrees), `path` an existing dataset path and
//!     `filename` the stem of the snapshot files. Errors are returned to the requester, the new snapshot is broadcast
//!     to all clients
//!   - GET `orbital-snapshot/<path>/<filename>.<ext>`: snapshot files (jpg, json, txt, yaml)
//!   - POST `orbital-snapshot-annotation` (`{file, rects, attributes}`): store annotations of a snapshot (broadcast)
//!   - POST `orbital-snapshot-remove` (`{file}` or `{path}`): remove a snapshot with all its files or a dataset path
//!     with all its contents (broadcast)
//!   - GET `get-paths/<mod-path>/snapshot` and POST `add-path/<mod-path>/snapshot` (`{path}`): list and add dataset
//!     paths (see [`odin_server::add_snapshot_path_routes`])
//!
//! Websocket messages: "snapshots" (`{maxSize, satIds, snapshots:[..]}` on connection), "paths" (`{root,maxDepth,paths}`
//! on connection and when paths are added or removed), "snapshot" (new or updated snapshot entry), "snapshotRemoved"
//! (`{file}`) and "snapshotPathRemoved" (`{path}`). Snapshot entries are [`SnapshotInfo`] objects plus `url`, `labels`
//! and `attributes` fields. Snapshot `file` references are snapshot dir relative paths without extension

use std::{collections::{HashMap, HashSet}, path::{Path, PathBuf}, sync::{Arc, Mutex}};
use async_trait::async_trait;
use axum::{extract::Path as AxumPath, http::StatusCode, response::{IntoResponse, Response}, routing::{get, post}, Json};
use reqwest::Client;
use serde::Deserialize;
use tokio::sync::Semaphore;
use odin_actor::prelude::*;
use odin_build::{pkg_cache_dir, pkg_data_dir};
use odin_common::{datetime, fs::{ensure_writable_dir, is_canonical_rel_path, sanitize_filename}, label::{annotation_paths, annotation_stamp, annotation_status, LabelRect}};
use odin_server::{prelude::*, SNAPSHOT_ROOT, add_snapshot_path_routes, broadcast_paths, paths_ws_msg, is_snapshot_file, is_snapshot_file_with_ext, list_snapshot_files, snapshot_file, store_snapshot_annotation, check_new_snapshot};
use crate::{
    HotspotList, Overpass, OrbitalSatelliteInfo,
    copernicus::{load_kdtree, TileKdTree},
    errors::{Result, OdinOrbitalError, op_failed},
    mosaic::ToneCorrection,
    sentinel2::platform_for_sat_id,
    sentinel2_l1c::{AwsL1cSource, L1cSource},
    sentinel2_snapshot::{
        Sentinel2SnapshotConfig, SnapshotGrid, SnapshotInfo, get_overpass_tone, get_snapshot_tiles, image_filename,
        metadata_filename, render_snapshot, snapshot_hotspots
    },
    sentinel2::TCI_RES_M,
};

/// the directory where snapshots are stored: `$ODIN_ROOT/data/odin_orbital/snapshot/`
pub fn snapshot_dir ()->PathBuf { pkg_data_dir!().join( SNAPSHOT_ROOT) }

/// max number of dataset directory levels below the snapshot dir (e.g. `<dataset>/<event>`)
pub const MAX_SNAPSHOT_PATH_DEPTH: usize = 2;

/// max length of user provided snapshot filenames
const MAX_NAME_LEN: usize = 120;

/// the snapshot store and capture resources (shared between route handlers)
pub struct Sentinel2Snapshots {
    config: Sentinel2SnapshotConfig,
    dir: PathBuf,
    cache_dir: PathBuf, // where computed overpasses and hotspot lists are stored
    sat_names: HashMap<u32,String>,
    client: Client,
    l1c: Arc<dyn L1cSource>,
    kdtree: TileKdTree,
    tones: Mutex<HashMap<String,Option<ToneCorrection>>>, // overpass fname -> tone correction
    jobs: Semaphore,
    pending: Mutex<HashSet<String>>, // files that are currently captured
}

impl Sentinel2Snapshots {
    /// create the snapshot store for the Sentinel-2 satellites of `sat_infos`. Returns None if there are none
    pub fn new (config: Sentinel2SnapshotConfig, sat_infos: &[Arc<OrbitalSatelliteInfo>])->Result<Option<Self>> {
        let sat_names: HashMap<u32,String> = sat_infos.iter()
            .filter( |si| platform_for_sat_id( si.sat_id).is_some())
            .map( |si| (si.sat_id, si.name.clone())).collect();
        if sat_names.is_empty() { return Ok(None) }

        if config.max_size <= 0.0 { return Err( op_failed!("invalid snapshot max_size: {}", config.max_size)) }
        let dir = snapshot_dir();
        ensure_writable_dir( &dir).map_err( |e| op_failed!("snapshot dir {dir:?} not writable: {e}"))?;
        let kdtree = load_kdtree().map_err( |e| op_failed!("failed to load Sentinel-2 tile kd-tree: {e}"))?;
        let l1c: Arc<dyn L1cSource> = Arc::new( AwsL1cSource::new()?);
        let jobs = Semaphore::new( config.max_jobs.max(1));

        Ok( Some( Sentinel2Snapshots {
            config, dir, cache_dir: pkg_cache_dir!(), sat_names, client: Client::new(), l1c, kdtree,
            tones: Mutex::new( HashMap::new()), jobs, pending: Mutex::new( HashSet::new())
        }))
    }

    /// the metadata of all stored snapshots, with `file` set from their location. Snapshots without image or with
    /// non-canonical paths (e.g. manually copied files) are ignored
    fn infos (&self)->Vec<SnapshotInfo> {
        let mut infos = Vec::new();
        for (file, _) in list_snapshot_files( &self.dir, MAX_SNAPSHOT_PATH_DEPTH, &["json"]) {
            let path = self.dir.join( metadata_filename( &file));
            if !self.dir.join( image_filename( &file)).is_file() { continue }
            match std::fs::read_to_string( &path).map_err( |e| e.to_string())
                .and_then( |s| serde_json::from_str::<SnapshotInfo>( &s).map_err( |e| e.to_string())) {
                Ok(mut info) => { info.file = file; infos.push( info) }
                Err(e) => eprintln!("ignoring invalid snapshot metadata {path:?}: {e}")
            }
        }
        infos
    }

    /// all stored snapshots (newest overpass first)
    pub fn entries (&self)->Vec<serde_json::Value> {
        let mut infos = self.infos();
        infos.sort_by( |a,b| b.overpass_start.cmp( &a.overpass_start).then( a.file.cmp( &b.file)));
        infos.iter().map( |i| self.entry( i)).collect()
    }

    /// the client entry for a snapshot: [`SnapshotInfo`] plus `url` and annotation status
    pub fn entry (&self, info: &SnapshotInfo)->serde_json::Value {
        let img_path = self.dir.join( info.image_name());
        let (labels, attributes) = annotation_status( &img_path);
        let mut v = serde_json::to_value( info).unwrap_or_default();
        if let Some(o) = v.as_object_mut() {
            o.insert( "url".into(), format!("orbital-snapshot/{}", info.image_name()).into());
            o.insert( "labels".into(), labels.into());
            o.insert( "attributes".into(), attributes.into());
            o.insert( "stamp".into(), annotation_stamp( &img_path).into());
        }
        v
    }

    fn read_info (&self, file: &str)->Option<SnapshotInfo> {
        let s = std::fs::read_to_string( self.dir.join( metadata_filename( file))).ok()?;
        let mut info: SnapshotInfo = serde_json::from_str( &s).ok()?;
        info.file = file.to_string();
        Some(info)
    }

    /// the websocket message with the current dataset paths
    pub fn paths_ws_msg (&self)->String {
        paths_ws_msg( OrbitalSnapshotService::mod_path(), SNAPSHOT_ROOT, &self.dir, MAX_SNAPSHOT_PATH_DEPTH)
    }

    /// remove all files of a snapshot (image, metadata and annotations)
    pub async fn remove (&self, file: &str)->std::result::Result<(),(StatusCode,String)> {
        if !is_snapshot_file( file, MAX_SNAPSHOT_PATH_DEPTH) { return Err( (StatusCode::BAD_REQUEST, "invalid snapshot".into())) }
        if self.pending.lock().unwrap().contains( file) { return Err( (StatusCode::CONFLICT, format!("snapshot {file} is still being captured"))) }

        let img_path = self.dir.join( image_filename( file));
        let meta_path = self.dir.join( metadata_filename( file));
        if !img_path.is_file() && !meta_path.is_file() { return Err( (StatusCode::NOT_FOUND, "unknown snapshot".into())) }

        let (labels_path, attrs_path) = annotation_paths( &img_path);
        for path in [&meta_path, &labels_path, &attrs_path, &img_path] { // image last since it determines if a snapshot is listed
            if path.is_file() {
                tokio::fs::remove_file( path).await
                    .map_err( |e| (StatusCode::INTERNAL_SERVER_ERROR, format!("failed to remove {:?}: {e}", path.file_name().unwrap_or_default())))?;
            }
        }
        Ok(())
    }

    /// remove a dataset path with all its contents (sub-paths and snapshots)
    pub async fn remove_path (&self, path: &str)->std::result::Result<(),(StatusCode,String)> {
        let prefix = format!("{path}/");
        if self.pending.lock().unwrap().iter().any( |f| f.starts_with( &prefix)) {
            return Err( (StatusCode::CONFLICT, format!("path {path} has snapshots that are still being captured")))
        }
        odin_server::remove_path( &self.dir, path, MAX_SNAPSHOT_PATH_DEPTH).await
    }

    /// the tone correction of an overpass - estimated once (this requires the previews of all overpass tiles) and
    /// then re-used from memory or from stored snapshots of the same overpass
    async fn overpass_tone (&self, overpass: &Overpass)->Option<ToneCorrection> {
        if let Some(tone) = self.tones.lock().unwrap().get( &overpass.fname) { return *tone }

        let stored = self.infos().into_iter()
            .find_map( |info| (info.sat_id == overpass.sat_id && info.overpass_start == overpass.start).then_some( info.tone).flatten());
        let tone = match stored {
            Some(tone) => Some(tone),
            None => match get_overpass_tone( &self.client, &self.l1c, &self.kdtree, overpass).await {
                Ok(tone) => tone,
                Err(e) => { eprintln!("failed to estimate tone of overpass {}: {e}", overpass.fname); return None } // not cached
            }
        };
        self.tones.lock().unwrap().insert( overpass.fname.clone(), tone);
        tone
    }

    /// capture and store a snapshot, returning its metadata
    pub async fn capture (&self, req: &CaptureRequest)->std::result::Result<SnapshotInfo,(StatusCode,String)> {
        let bad = |msg: String| (StatusCode::BAD_REQUEST, msg);
        let failed = |msg: String| (StatusCode::INTERNAL_SERVER_ERROR, msg);

        if req.filename.is_empty() || req.filename.len() > MAX_NAME_LEN { return Err( bad( format!("invalid snapshot filename (1-{MAX_NAME_LEN} chars)"))) }
        let Some(file) = snapshot_file( &req.path, &req.filename, MAX_SNAPSHOT_PATH_DEPTH) else {
            return Err( bad( format!("invalid snapshot path '{}/{}' (max {MAX_SNAPSHOT_PATH_DEPTH} dataset levels, [A-Za-z0-9_-] names)", req.path, req.filename)))
        };
        if !self.dir.join( &req.path).is_dir() { return Err( bad( format!("unknown dataset path {}", req.path))) }

        let ofn = req.overpass.as_str();
        if ofn != sanitize_filename( ofn) || ofn.starts_with('.') || !ofn.ends_with(".json") { return Err( bad( "invalid overpass".into())) }
        let s = std::fs::read_to_string( self.cache_dir.join( ofn)).map_err( |_| bad( format!("unknown overpass {ofn}")))?;
        let overpass = Overpass::from_full_json( &s).map_err( |e| failed( e.to_string()))?;

        let Some(sat_name) = self.sat_names.get( &overpass.sat_id).cloned() else {
            return Err( bad( format!("no snapshots for satellite {}", overpass.sat_id)))
        };
        if !overpass.is_descending() { return Err( bad( "no Sentinel-2 imagery for night time overpasses".into())) }

        let grid = SnapshotGrid::for_bbox( &req.bbox, TCI_RES_M).map_err( |e| bad( e.to_string()))?;
        let max = self.config.max_size;
        if grid.width_m() > max || grid.height_m() > max {
            return Err( bad( format!("snapshot area too large ({:.1} x {:.1} km, max {:.1} km)", grid.width_m()/1000.0, grid.height_m()/1000.0, max/1000.0)))
        }

        check_new_snapshot( &self.dir, &file)?; // snapshots are never overwritten (other users might have annotated them)
        if !self.pending.lock().unwrap().insert( file.clone()) {
            return Err( (StatusCode::CONFLICT, format!("snapshot {file} is already being captured")))
        }
        let res = self.capture_file( &overpass, &sat_name, &file, req.bbox, grid).await;
        self.pending.lock().unwrap().remove( &file);
        res
    }

    async fn capture_file (&self, overpass: &Overpass, sat_name: &str, file: &str, bbox: [f64;4], grid: SnapshotGrid)->std::result::Result<SnapshotInfo,(StatusCode,String)> {
        let failed = |msg: String| (StatusCode::INTERNAL_SERVER_ERROR, msg);
        let _permit = self.jobs.acquire().await.map_err( |e| failed( e.to_string()))?;

        let tiles = get_snapshot_tiles( &self.client, &self.l1c, &self.kdtree, overpass, Some(bbox)).await
            .map_err( |e| (StatusCode::BAD_GATEWAY, format!("tile lookup failed: {e}")))?;
        if tiles.is_empty() { return Err( (StatusCode::NOT_FOUND, "no Sentinel-2 tiles available (yet) for this area and overpass".into())) }

        let tone = self.overpass_tone( overpass).await;

        let img_path = self.dir.join( image_filename( file));
        let (l1c, tiles_c, quality, path_c) = (self.l1c.clone(), tiles.clone(), self.config.quality, img_path.clone());
        tokio::task::spawn_blocking( move || render_snapshot( &l1c, &tiles_c, &grid, tone.as_ref(), quality, &path_c)).await
            .map_err( |e| failed( e.to_string()))?
            .map_err( |e| { let _ = std::fs::remove_file( &img_path); failed( format!("rendering snapshot failed: {e}")) })?;

        let hs_path = self.cache_dir.join( HotspotList::filename( overpass));
        let hotspots = match std::fs::read_to_string( &hs_path) {
            Ok(s) => snapshot_hotspots( &s, &grid).unwrap_or_else( |e| { eprintln!("ignoring hotspots of {hs_path:?}: {e}"); Vec::new() }),
            Err(_) => Vec::new() // no hotspots (yet)
        };

        let info = SnapshotInfo {
            file: file.to_string(), sat_id: overpass.sat_id, sat_name: sat_name.to_string(),
            overpass_start: overpass.start, overpass_end: overpass.end, captured: datetime::utc_now(),
            bbox, epsg: grid.epsg(), geo_transform: grid.geo_transform(), width: grid.width, height: grid.height,
            corners: grid.corners(), sources: tiles.iter().map( |t| t.product_name.clone()).collect(),
            tone, hotspots
        };
        let json = serde_json::to_string_pretty( &info).map_err( |e| failed( e.to_string()))?;
        if let Err(e) = tokio::fs::write( self.dir.join( info.metadata_name()), json).await {
            let _ = std::fs::remove_file( &img_path);
            return Err( failed( format!("failed to store snapshot metadata: {e}")))
        }
        Ok(info)
    }
}

/// POST payload of capture requests
#[derive(Deserialize,Debug)]
pub struct CaptureRequest {
    /// the (cache) filename of the overpass
    pub overpass: String,
    /// \[west,south,east,north\] (degrees)
    pub bbox: [f64;4],
    /// existing dataset path (relative to the snapshot dir)
    pub path: String,
    /// user provided filename stem of the snapshot files
    pub filename: String,
}

/// POST payload to remove a snapshot (`file`) or a dataset path with all its contents (`path`)
#[derive(Deserialize)]
struct RemovePayload { #[serde(default)] file: Option<String>, #[serde(default)] path: Option<String> }

/// POST payload to store annotations of a snapshot. If `stamp` is set the update is rejected (409) if the annotation
/// was changed since the client loaded it (see [`odin_server::store_snapshot_annotation`])
#[derive(Deserialize)]
struct AnnotationPayload {
    file: String,
    #[serde(default)] rects: Option<Vec<LabelRect>>,
    #[serde(default)] attributes: Option<String>,
    #[serde(default)] stamp: Option<u64>
}

pub struct OrbitalSnapshotService {
    snapshots: Arc<Sentinel2Snapshots>,
    hserver: ActorHandle<SpaServerMsg>, // to broadcast new and updated snapshots from route handlers
}

impl OrbitalSnapshotService {
    pub fn new (snapshots: Arc<Sentinel2Snapshots>, hserver: ActorHandle<SpaServerMsg>)->Self {
        OrbitalSnapshotService { snapshots, hserver }
    }

    async fn broadcast_entry (hserver: &ActorHandle<SpaServerMsg>, entry: &serde_json::Value) {
        let ws_msg = ws_msg_from_json( Self::mod_path(), "snapshot", &entry.to_string());
        if let Err(e) = hserver.send_msg( BroadcastWsMsg{ws_msg}).await { eprintln!("failed to broadcast snapshot: {e:?}") }
    }

    async fn capture_handler (snapshots: Arc<Sentinel2Snapshots>, hserver: ActorHandle<SpaServerMsg>, Json(req): Json<CaptureRequest>)->Response {
        match snapshots.capture( &req).await {
            Ok(info) => {
                let entry = snapshots.entry( &info);
                Self::broadcast_entry( &hserver, &entry).await;
                Json( entry).into_response()
            }
            Err((status, msg)) => {
                eprintln!("snapshot {}/{} of {} failed: {msg}", req.path, req.filename, req.overpass);
                (status, msg).into_response()
            }
        }
    }

    async fn file_handler (snapshots: Arc<Sentinel2Snapshots>, path: AxumPath<String>)->Response {
        let fname = path.as_str();
        if !is_snapshot_file_with_ext( fname, MAX_SNAPSHOT_PATH_DEPTH, &["jpg", "json", "txt", "yaml"]) {
            return (StatusCode::BAD_REQUEST, "invalid snapshot file").into_response()
        }
        odin_server::file_response( snapshots.dir.join( fname), false).await.into_response()
    }

    async fn remove_handler (snapshots: Arc<Sentinel2Snapshots>, hserver: ActorHandle<SpaServerMsg>, Json(p): Json<RemovePayload>)->Response {
        let (res, msg_type, msg) = match (&p.file, &p.path) {
            (Some(file), None) => (snapshots.remove( file).await, "snapshotRemoved", serde_json::json!({ "file": file })),
            (None, Some(path)) => (snapshots.remove_path( path).await, "snapshotPathRemoved", serde_json::json!({ "path": path })),
            _ => return (StatusCode::BAD_REQUEST, "either file or path required").into_response()
        };
        match res {
            Ok(()) => {
                let ws_msg = ws_msg_from_json( Self::mod_path(), msg_type, &msg.to_string());
                if let Err(e) = hserver.send_msg( BroadcastWsMsg{ws_msg}).await { eprintln!("failed to broadcast snapshot removal: {e:?}") }
                if p.path.is_some() {
                    broadcast_paths( &hserver, Self::mod_path(), SNAPSHOT_ROOT, &snapshots.dir, MAX_SNAPSHOT_PATH_DEPTH).await;
                }
                Json( msg).into_response()
            }
            Err((status, msg)) => (status, msg).into_response()
        }
    }

    async fn annotation_handler (snapshots: Arc<Sentinel2Snapshots>, hserver: ActorHandle<SpaServerMsg>, Json(p): Json<AnnotationPayload>)->Response {
        if !is_snapshot_file( &p.file, MAX_SNAPSHOT_PATH_DEPTH) { return (StatusCode::BAD_REQUEST, "invalid snapshot").into_response() }
        let Some(info) = snapshots.read_info( &p.file) else { return (StatusCode::NOT_FOUND, "unknown snapshot").into_response() };

        let what = format!("annotation of {}", p.file);
        match store_snapshot_annotation( &snapshots.dir.join( info.image_name()), p.rects.as_deref(), p.attributes.as_deref(), p.stamp, &what).await {
            Ok(_) => {
                let entry = snapshots.entry( &info);
                Self::broadcast_entry( &hserver, &entry).await;
                Json( entry).into_response()
            }
            Err(resp) => resp
        }
    }
}

#[async_trait]
impl SpaService for OrbitalSnapshotService {

    fn add_components (&self, spa: &mut SpaComponents) -> OdinServerResult<()>  {
        // the JS module is provided by the OrbitalOverpassService

        let (snapshots, hserver) = (self.snapshots.clone(), self.hserver.clone());
        spa.add_route( move |router, spa_server_state| {
            router.route( &format!("/{}/orbital-snapshot", spa_server_state.name.as_str()),
                          post( move |req: Json<CaptureRequest>| Self::capture_handler( snapshots, hserver, req)))
        });

        let snapshots = self.snapshots.clone();
        spa.add_route( move |router, spa_server_state| {
            router.route( &format!("/{}/orbital-snapshot/{{*unmatched}}", spa_server_state.name.as_str()),
                          get( move |path: AxumPath<String>| Self::file_handler( snapshots, path)))
        });

        let (snapshots, hserver) = (self.snapshots.clone(), self.hserver.clone());
        spa.add_route( move |router, spa_server_state| {
            router.route( &format!("/{}/orbital-snapshot-annotation", spa_server_state.name.as_str()),
                          post( move |p: Json<AnnotationPayload>| Self::annotation_handler( snapshots, hserver, p)))
        });

        let (snapshots, hserver) = (self.snapshots.clone(), self.hserver.clone());
        spa.add_route( move |router, spa_server_state| {
            router.route( &format!("/{}/orbital-snapshot-remove", spa_server_state.name.as_str()),
                          post( move |p: Json<RemovePayload>| Self::remove_handler( snapshots, hserver, p)))
        });

        add_snapshot_path_routes( spa, Self::mod_path(), SNAPSHOT_ROOT, self.snapshots.dir.clone(), MAX_SNAPSHOT_PATH_DEPTH);
        Ok(())
    }

    async fn init_connection (&mut self, hself: &ActorHandle<SpaServerMsg>, _is_data_available: bool, conn: &mut WsConnection) -> OdinServerResult<()> {
        let snapshots = self.snapshots.clone();
        let entries = tokio::task::spawn_blocking( move || snapshots.entries()).await.unwrap_or_default();
        let mut sat_ids: Vec<u32> = self.snapshots.sat_names.keys().copied().collect();
        sat_ids.sort();

        let msg = serde_json::json!({ "maxSize": self.snapshots.config.max_size, "satIds": sat_ids, "snapshots": entries });
        let ws_msg = ws_msg_from_json( Self::mod_path(), "snapshots", &msg.to_string());
        hself.send_msg( SendWsMsg{ remote_addr: conn.remote_addr, ws_msg }).await?;

        let ws_msg = self.snapshots.paths_ws_msg();
        hself.send_msg( SendWsMsg{ remote_addr: conn.remote_addr, ws_msg }).await?;
        Ok(())
    }
}
