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

//! micro service for true color snapshots of satellite overpasses (see [`crate::snapshot`]). Snapshots of all
//! [`SnapshotSource`]s (e.g. Sentinel-2 and Sentinel-3 OLCI) share the same store, each source has its own
//! [`SnapshotConfig`] (max size, JPEG quality and concurrent captures). Snapshots are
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
//!   - POST `orbital-snapshot-cut` (`{file, suffix, rect, rects, attributes}`): store the cut (sub-image) `rect` (pixels)
//!     of a snapshot as new snapshot `<file><suffix>` with adjusted metadata and the transferred annotation (broadcast,
//!     see [`SnapshotInfo::cut`] and [`odin_server::SnapshotCutPayload`])
//!   - POST `orbital-snapshot-remove` (`{file}` or `{path}`): remove a snapshot with all its files or a dataset path
//!     with all its contents (broadcast)
//!   - POST `orbital-snapshot-enhance` (`{file, name}`): the url (`{url}`) of the super resolution version of a snapshot
//!     image with model `name`, which is created if it does not exist yet (only if there are super resolution models
//!     for satellite images, see [`odin_image::super_res`] and [`odin_server::add_snapshot_super_res_route`])
//!   - GET `get-paths/<mod-path>/snapshot` and POST `add-path/<mod-path>/snapshot` (`{path}`): list and add dataset
//!     paths (see [`odin_server::add_snapshot_path_routes`])
//!
//! Websocket messages: "snapshots" (`{sources:[{name,maxSize,satIds}], snapshots:[..], enhancements:[{name,label,scale,info}]}` on connection), "paths" (`{root,maxDepth,paths}`
//! on connection and when paths are added or removed), "snapshot" (new or updated snapshot entry), "snapshotRemoved"
//! (`{file}`) and "snapshotPathRemoved" (`{path}`). Snapshot entries are [`SnapshotInfo`] objects plus `url`, `labels`
//! and `attributes` fields. Snapshot `file` references are snapshot dir relative paths without extension

use std::{collections::{HashMap, HashSet}, path::PathBuf, sync::{Arc, Mutex}};
use async_trait::async_trait;
use axum::{extract::Path as AxumPath, http::StatusCode, response::{IntoResponse, Response}, routing::{get, post}, Json};
use serde::Deserialize;
use tokio::sync::Semaphore;
use odin_actor::prelude::*;
use odin_build::{pkg_cache_dir, pkg_data_dir};
use uom::si::length::meter;
use odin_common::{datetime, geo::{GeoRect, wsen_degrees}, fs::{ensure_writable_dir, is_canonical_rel_path, sanitize_filename}, label::{annotation_paths, annotation_stamp, annotation_status, LabelRect}};
use odin_image::{cut_image_file, CUT_JPEG_QUALITY, OdinImageError, super_res::{SATELLITE_TARGET, super_res_registry}};
use odin_server::{prelude::*, SNAPSHOT_ROOT, add_snapshot_path_routes, add_snapshot_super_res_route, is_super_res_file_with_ext, remove_super_res_files, broadcast_paths, paths_ws_msg, is_snapshot_file, is_snapshot_file_with_ext, list_snapshot_files, snapshot_file, store_snapshot_annotation, check_new_snapshot, cut_snapshot_file, store_cut_annotation, SnapshotCutPayload};
use crate::{
    HotspotList, Overpass, OrbitalSatelliteInfo,
    errors::{Result, OdinOrbitalError, op_failed},
    snapshot::{SnapshotConfig, SnapshotInfo, SnapshotSource, image_filename, metadata_filename, snapshot_hotspots},
};

/// the directory where snapshots are stored: `$ODIN_ROOT/data/odin_orbital/snapshot/`
pub fn snapshot_dir ()->PathBuf { pkg_data_dir!().join( SNAPSHOT_ROOT) }

/// max number of dataset directory levels below the snapshot dir (e.g. `<dataset>/<event>`)
pub const MAX_SNAPSHOT_PATH_DEPTH: usize = 2;

/// max length of user provided snapshot filenames
const MAX_NAME_LEN: usize = 120;

/// a [`SnapshotSource`] of the store with its configuration and the satellites it handles
struct StoreSource {
    source: Arc<dyn SnapshotSource>,
    config: SnapshotConfig,
    sat_names: HashMap<u32,String>,
    jobs: Semaphore,
}

/// the snapshot store and capture resources (shared between route handlers)
pub struct OrbitalSnapshots {
    dir: PathBuf,
    cache_dir: PathBuf, // where computed overpasses and hotspot lists are stored
    sources: Vec<StoreSource>,
    pending: Mutex<HashSet<String>>, // files that are currently captured
}

impl OrbitalSnapshots {
    /// create the snapshot store for the given sources and the satellites of `sat_infos` they handle. Sources without
    /// satellites are ignored. Returns None if there are no sources left
    pub fn new (sources: Vec<(SnapshotConfig, Arc<dyn SnapshotSource>)>, sat_infos: &[Arc<OrbitalSatelliteInfo>])->Result<Option<Self>> {
        let mut store_sources = Vec::new();
        for (config, source) in sources {
            let sat_names: HashMap<u32,String> = sat_infos.iter()
                .filter( |si| source.handles( si.sat_id))
                .map( |si| (si.sat_id, si.name.clone())).collect();
            if sat_names.is_empty() { continue }
            let max_size_m = config.max_size.get::<meter>();
            if !(max_size_m > 0.0) {
                let msg = format!("invalid {} snapshot max_size: {max_size_m} m", source.name());
                odin_common::report_config_error( msg.clone());
                return Err( op_failed!("{msg}"))
            }
            let jobs = Semaphore::new( config.max_jobs.max(1));
            store_sources.push( StoreSource { source, config, sat_names, jobs });
        }
        if store_sources.is_empty() { return Ok(None) }

        let dir = snapshot_dir();
        ensure_writable_dir( &dir).map_err( |e| op_failed!("snapshot dir {dir:?} not writable: {e}"))?;
        Ok( Some( OrbitalSnapshots { dir, cache_dir: pkg_cache_dir!(), sources: store_sources, pending: Mutex::new( HashSet::new()) }))
    }

    /// the source for satellite `sat_id` (and its name)
    fn source_for (&self, sat_id: u32)->Option<(&StoreSource,&str)> {
        self.sources.iter().find_map( |s| s.sat_names.get( &sat_id).map( |n| (s, n.as_str())))
    }

    /// the client view of our sources: `[{name, maxSize, satIds}]`
    pub fn sources_json (&self)->serde_json::Value {
        let list: Vec<serde_json::Value> = self.sources.iter().map( |s| {
            let mut sat_ids: Vec<u32> = s.sat_names.keys().copied().collect();
            sat_ids.sort();
            serde_json::json!({ "name": s.source.name(), "maxSize": s.config.max_size.get::<meter>(), "satIds": sat_ids })
        }).collect();
        list.into()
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

        remove_super_res_files( &self.dir, file).await
            .map_err( |e| (StatusCode::INTERNAL_SERVER_ERROR, format!("failed to remove super resolution images of {file}: {e}")))?;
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

        let Some((src, sat_name)) = self.source_for( overpass.sat_id) else {
            return Err( bad( format!("no snapshots for satellite {}", overpass.sat_id)))
        };
        src.source.check_area( &req.bbox, src.config.max_size).map_err( bad)?;

        check_new_snapshot( &self.dir, &file)?; // snapshots are never overwritten (other users might have annotated them)
        if !self.pending.lock().unwrap().insert( file.clone()) {
            return Err( (StatusCode::CONFLICT, format!("snapshot {file} is already being captured")))
        }
        let res = self.capture_file( src, &overpass, sat_name, &file, &req.bbox).await;
        self.pending.lock().unwrap().remove( &file);
        res
    }

    async fn capture_file (&self, src: &StoreSource, overpass: &Overpass, sat_name: &str, file: &str, bbox: &GeoRect)->std::result::Result<SnapshotInfo,(StatusCode,String)> {
        let failed = |msg: String| (StatusCode::INTERNAL_SERVER_ERROR, msg);
        let _permit = src.jobs.acquire().await.map_err( |e| failed( e.to_string()))?;

        // tone correction of stored snapshots of the same overpass (so that snapshots of an overpass are consistent)
        let stored_tone = || self.infos().into_iter()
            .find_map( |info| (info.sat_id == overpass.sat_id && info.overpass_start == overpass.start).then_some( info.tone).flatten());

        let img_path = self.dir.join( image_filename( file));
        let image = match src.source.capture( overpass, bbox, src.config.quality, &img_path, &stored_tone).await {
            Ok(image) => image,
            Err(e) => { let _ = std::fs::remove_file( &img_path); return Err(e) }
        };
        let grid = image.grid.as_ref();

        let hs_path = self.cache_dir.join( HotspotList::filename( overpass));
        let hotspots = match std::fs::read_to_string( &hs_path) {
            Ok(s) => snapshot_hotspots( &s, grid).unwrap_or_else( |e| { eprintln!("ignoring hotspots of {hs_path:?}: {e}"); Vec::new() }),
            Err(_) => Vec::new() // no hotspots (yet)
        };

        let info = SnapshotInfo {
            file: file.to_string(), source: src.source.name().to_string(), sat_id: overpass.sat_id, sat_name: sat_name.to_string(),
            overpass_start: overpass.start, overpass_end: overpass.end, captured: datetime::utc_now(),
            bbox: bbox.clone(), epsg: grid.epsg(), geo_transform: grid.geo_transform(), width: grid.width(), height: grid.height(),
            corners: grid.corners(), sources: image.sources, tone: image.tone, hotspots
        };
        let json = serde_json::to_string_pretty( &info).map_err( |e| failed( e.to_string()))?;
        if let Err(e) = tokio::fs::write( self.dir.join( info.metadata_name()), json).await {
            let _ = std::fs::remove_file( &img_path);
            return Err( failed( format!("failed to store snapshot metadata: {e}")))
        }
        Ok(info)
    }
}

impl OrbitalSnapshots {
    /// store the cut `p.rect` of snapshot `p.file` as new snapshot `<file><suffix>`, returning its metadata
    pub async fn cut (&self, p: &SnapshotCutPayload)->std::result::Result<SnapshotInfo,(StatusCode,String)> {
        if !is_snapshot_file( &p.file, MAX_SNAPSHOT_PATH_DEPTH) { return Err( (StatusCode::BAD_REQUEST, "invalid snapshot".into())) }
        let Some(info) = self.read_info( &p.file) else { return Err( (StatusCode::NOT_FOUND, format!("unknown snapshot {}", p.file))) };
        let Some(file) = cut_snapshot_file( &p.file, &p.suffix, MAX_SNAPSHOT_PATH_DEPTH).filter( |_| p.suffix.len() <= MAX_NAME_LEN) else {
            return Err( (StatusCode::BAD_REQUEST, format!("invalid cut suffix '{}' (\"__<group>\" with [A-Za-z0-9-] words)", p.suffix)))
        };
        check_new_snapshot( &self.dir, &file)?;
        if !self.pending.lock().unwrap().insert( file.clone()) {
            return Err( (StatusCode::CONFLICT, format!("snapshot {file} is already being stored")))
        }
        let res = self.cut_file( &info, &file, p).await;
        self.pending.lock().unwrap().remove( &file);
        res
    }

    async fn cut_file (&self, info: &SnapshotInfo, file: &str, p: &SnapshotCutPayload)->std::result::Result<SnapshotInfo,(StatusCode,String)> {
        let failed = |msg: String| (StatusCode::INTERNAL_SERVER_ERROR, msg);
        let quality = self.sources.iter().find( |s| s.source.name() == info.source).map( |s| s.config.quality).unwrap_or( CUT_JPEG_QUALITY);
        let (src, dst) = (self.dir.join( info.image_name()), self.dir.join( image_filename( file)));

        let (tgt, rect) = (dst.clone(), p.rect);
        let cut = match tokio::task::spawn_blocking( move || cut_image_file( &src, &tgt, &rect, quality)).await {
            Ok(Ok(cut)) => cut,
            Ok(Err(OdinImageError::IOError(e))) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err( (StatusCode::CONFLICT, format!("snapshot {file} already exists")))
            }
            Ok(Err(OdinImageError::InvalidRegion(msg))) => return Err( (StatusCode::BAD_REQUEST, msg)),
            Ok(Err(e)) => return Err( failed( format!("failed to store cut {file}: {e}"))),
            Err(e) => return Err( failed( format!("failed to store cut {file}: {e}"))),
        };

        let remove_cut = || { let _ = std::fs::remove_file( &dst); };
        let cut_info = match info.cut( file, &cut.rect) {
            Ok(cut_info) => cut_info,
            Err(e) => { remove_cut(); return Err( failed( e.to_string())) }
        };
        if let Err(e) = store_cut_annotation( &dst, p.rects.as_deref(), p.attributes.as_deref(), cut.src_width, cut.src_height, &cut.rect).await {
            eprintln!("failed to store annotation of cut {file}: {e}"); // the cut is stored, it just has no annotation
        }
        // the metadata file comes last since snapshots are only listed if they have one
        let json = serde_json::to_string_pretty( &cut_info).map_err( |e| { remove_cut(); failed( e.to_string()) })?;
        if let Err(e) = tokio::fs::write( self.dir.join( cut_info.metadata_name()), json).await {
            remove_cut();
            return Err( failed( format!("failed to store snapshot metadata: {e}")))
        }
        Ok( cut_info)
    }
}

/// POST payload of capture requests
#[derive(Deserialize,Debug)]
pub struct CaptureRequest {
    /// the (cache) filename of the overpass
    pub overpass: String,
    /// the capture area (sent as \[west,south,east,north\] degrees, which are checked when the request is parsed)
    #[serde(with="wsen_degrees")]
    pub bbox: GeoRect,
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
    snapshots: Arc<OrbitalSnapshots>,
    hserver: ActorHandle<SpaServerMsg>, // to broadcast new and updated snapshots from route handlers
}

impl OrbitalSnapshotService {
    pub fn new (snapshots: Arc<OrbitalSnapshots>, hserver: ActorHandle<SpaServerMsg>)->Self {
        OrbitalSnapshotService { snapshots, hserver }
    }

    async fn broadcast_entry (hserver: &ActorHandle<SpaServerMsg>, entry: &serde_json::Value) {
        let ws_msg = ws_msg_from_json( Self::mod_path(), "snapshot", &entry.to_string());
        if let Err(e) = hserver.send_msg( BroadcastWsMsg{ws_msg}).await { eprintln!("failed to broadcast snapshot: {e:?}") }
    }

    async fn capture_handler (snapshots: Arc<OrbitalSnapshots>, hserver: ActorHandle<SpaServerMsg>, Json(req): Json<CaptureRequest>)->Response {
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

    async fn cut_handler (snapshots: Arc<OrbitalSnapshots>, hserver: ActorHandle<SpaServerMsg>, Json(p): Json<SnapshotCutPayload>)->Response {
        match snapshots.cut( &p).await {
            Ok(info) => {
                let entry = snapshots.entry( &info);
                Self::broadcast_entry( &hserver, &entry).await;
                Json( entry).into_response()
            }
            Err((status, msg)) => {
                if status == StatusCode::INTERNAL_SERVER_ERROR { eprintln!("cut of snapshot {} failed: {msg}", p.file) }
                (status, msg).into_response()
            }
        }
    }

    async fn file_handler (snapshots: Arc<OrbitalSnapshots>, path: AxumPath<String>)->Response {
        let fname = path.as_str();
        if !is_snapshot_file_with_ext( fname, MAX_SNAPSHOT_PATH_DEPTH, &["jpg", "json", "txt", "yaml"])
           && !is_super_res_file_with_ext( fname, MAX_SNAPSHOT_PATH_DEPTH, &["jpg"]) {
            return (StatusCode::BAD_REQUEST, "invalid snapshot file").into_response()
        }
        odin_server::file_response( snapshots.dir.join( fname), false).await.into_response()
    }

    async fn remove_handler (snapshots: Arc<OrbitalSnapshots>, hserver: ActorHandle<SpaServerMsg>, Json(p): Json<RemovePayload>)->Response {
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

    async fn annotation_handler (snapshots: Arc<OrbitalSnapshots>, hserver: ActorHandle<SpaServerMsg>, Json(p): Json<AnnotationPayload>)->Response {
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
            router.route( &format!("/{}/orbital-snapshot-cut", spa_server_state.name.as_str()),
                          post( move |p: Json<SnapshotCutPayload>| Self::cut_handler( snapshots, hserver, p)))
        });

        let (snapshots, hserver) = (self.snapshots.clone(), self.hserver.clone());
        spa.add_route( move |router, spa_server_state| {
            router.route( &format!("/{}/orbital-snapshot-remove", spa_server_state.name.as_str()),
                          post( move |p: Json<RemovePayload>| Self::remove_handler( snapshots, hserver, p)))
        });

        add_snapshot_path_routes( spa, Self::mod_path(), SNAPSHOT_ROOT, self.snapshots.dir.clone(), MAX_SNAPSHOT_PATH_DEPTH);

        let names: Vec<String> = super_res_registry().model_infos( SATELLITE_TARGET).into_iter().map( |m| m.name).collect();
        if !names.is_empty() {
            add_snapshot_super_res_route( spa, "orbital-snapshot-enhance", "orbital-snapshot", self.snapshots.dir.clone(),
                MAX_SNAPSHOT_PATH_DEPTH, &["jpg"], names,
                std::sync::Arc::new( |name, src, dst| super_res_registry().upscale( name, src, dst).map_err( |e| e.to_string())));
        }
        Ok(())
    }

    async fn init_connection (&mut self, hself: &ActorHandle<SpaServerMsg>, _is_data_available: bool, conn: &mut WsConnection) -> OdinServerResult<()> {
        let snapshots = self.snapshots.clone();
        let entries = tokio::task::spawn_blocking( move || snapshots.entries()).await.unwrap_or_default();
        let enhancements = super_res_registry().model_infos( SATELLITE_TARGET);
        let msg = serde_json::json!({ "sources": self.snapshots.sources_json(), "snapshots": entries, "enhancements": enhancements });
        let ws_msg = ws_msg_from_json( Self::mod_path(), "snapshots", &msg.to_string());
        hself.send_msg( SendWsMsg{ remote_addr: conn.remote_addr, ws_msg }).await?;

        let ws_msg = self.snapshots.paths_ws_msg();
        hself.send_msg( SendWsMsg{ remote_addr: conn.remote_addr, ws_msg }).await?;
        Ok(())
    }
}
