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

//! the `LookoutService` is a stateless forwarder - all subscription state is kept in the `LookoutActor`, which also
//! needs it to decide which cameras are retrieved

use std::{net::SocketAddr, path::{Path,PathBuf}};
use axum::{
    http::StatusCode,
    routing::{get,post},
    extract::{Path as AxumPath, Json},
    response::{Response,IntoResponse},
};
use async_trait::async_trait;
use serde::Deserialize;

use odin_actor::prelude::*;
use odin_build::{pkg_cache_dir, pkg_data_dir};
use odin_common::{BoundingBox, fs::sanitize_filename, label::{annotation_paths, annotation_stamp, annotation_status, store_annotation, ImageRect, LabelRect}};
use odin_image::{cut_image_file, CUT_JPEG_QUALITY, OdinImageError, super_res::{WEBCAM_TARGET, super_res_registry}};
use odin_server::{prelude::*, SNAPSHOT_ROOT, add_snapshot_path_routes, add_snapshot_super_res_route, is_super_res_file_with_ext, remove_super_res_files, broadcast_paths, paths_ws_msg, is_snapshot_file, is_snapshot_file_with_ext, list_snapshot_files, snapshot_file, store_snapshot_annotation, check_new_snapshot, cut_snapshot_file, store_cut_annotation, SnapshotCutPayload};
use odin_cesium::ImgLayerService;
use odin_dem::{DemSource, RayQuery};

use crate::{
    load_asset,
    actor::{AddConnection, AnnotationChanged, LookoutActorMsg, QueryCameras, ReleaseViewshed, RemoveConnection, RequestViewshed, Subscribe, Unsubscribe, UnwatchCameras},
    viewshed::{fixed_vsh_dir, mobile_vsh_dir}
};

/// max number of rays per ray intersection request (to bound server load)
const MAX_RAYS: usize = 256;

/// max number of dataset directory levels below the snapshot dir (e.g. `<dataset>/<event>`)
pub const MAX_SNAPSHOT_PATH_DEPTH: usize = 2;

/// the root dir of permanently stored (annotated) images: `$ODIN_ROOT/data/odin_lookout/snapshot/`, which contains
/// `<dataset-path>/<filename>.<ext>` images with their annotation files
pub fn snapshot_dir ()->PathBuf { pkg_data_dir!().join( SNAPSHOT_ROOT) }

/// extensions of snapshot images (the extension of the copied camera image is kept)
const SNAPSHOT_IMAGE_EXTS: [&str;3] = ["jpg", "jpeg", "png"];

/// extensions of all snapshot files that are served to clients (images and annotations)
const SNAPSHOT_FILE_EXTS: [&str;5] = ["jpg", "jpeg", "png", "txt", "yaml"];

/// the client entry of a stored snapshot image `<snapshot-dir>/<file>.<ext>` (`file` is `<dataset-path>/<filename>`):
/// `{file, url, labels, attributes, stamp}` (`stamp` is the [`annotation_stamp`] of the image)
pub fn snapshot_entry (file: &str, ext: &str)->serde_json::Value {
    let img_path = snapshot_dir().join( format!("{file}.{ext}"));
    let (labels, attributes) = annotation_status( &img_path);
    let stamp = annotation_stamp( &img_path);
    serde_json::json!({ "file": file, "url": format!("lookout-snapshot/{file}.{ext}"), "labels": labels, "attributes": attributes, "stamp": stamp })
}

/// the client entries of all stored snapshot images (sorted by file). This is blocking
pub fn snapshot_entries ()->Vec<serde_json::Value> {
    list_snapshot_files( &snapshot_dir(), MAX_SNAPSHOT_PATH_DEPTH, &SNAPSHOT_IMAGE_EXTS).iter()
        .map( |(file,ext)| snapshot_entry( file, ext))
        .collect()
}

/// remove the image, super resolution images and annotation files of a stored snapshot `<dataset-path>/<filename>`
async fn remove_snapshot (file: &str)->std::result::Result<(),(StatusCode,String)> {
    let Some(ext) = snapshot_image_ext( file) else { return Err( (StatusCode::NOT_FOUND, format!("unknown snapshot {file}"))) };
    let img_path = snapshot_dir().join( format!("{file}.{ext}"));
    remove_super_res_files( &snapshot_dir(), file).await
        .map_err( |e| (StatusCode::INTERNAL_SERVER_ERROR, format!("failed to remove super resolution images of {file}: {e}")))?;
    let (labels_path, attrs_path) = annotation_paths( &img_path);
    for path in [&labels_path, &attrs_path, &img_path] { // image last since it determines if a snapshot is listed
        if path.is_file() {
            tokio::fs::remove_file( path).await
                .map_err( |e| (StatusCode::INTERNAL_SERVER_ERROR, format!("failed to remove {:?}: {e}", path.file_name().unwrap_or_default())))?;
        }
    }
    Ok(())
}

/// the image extension of a stored snapshot `<dataset-path>/<filename>` (None if there is no such image)
fn snapshot_image_ext (file: &str)->Option<&'static str> {
    if !is_snapshot_file( file, MAX_SNAPSHOT_PATH_DEPTH) { return None }
    let dir = snapshot_dir();
    SNAPSHOT_IMAGE_EXTS.into_iter().find( |ext| dir.join( format!("{file}.{ext}")).is_file())
}

pub struct LookoutService {
    hactor: ActorHandle<LookoutActorMsg>,
    dem: Option<DemSource> // for server side viewpoint tracking (see LookoutConfig)
}

#[derive(Deserialize)]
struct KeysPayload { keys: Vec<String> }

#[derive(Deserialize)]
struct KeyPayload { key: String }

/// POST payload to store annotations of a cached image. `rects` and `attributes` are optional - if they are missing the
/// respective file is not changed, if they are empty it is removed
#[derive(Deserialize)]
struct AnnotationPayload { image: String, #[serde(default)] rects: Option<Vec<LabelRect>>, #[serde(default)] attributes: Option<String> }

/// POST payload to copy a cached image with its annotation files to `<path>/<filename>.<img-ext>` (+ `.txt`, `.yaml`)
/// in the [`snapshot_dir`]. `path` has to be an existing dataset path, `<path>/<filename>` must not exist yet. If `cut`
/// is set only this area of the image is stored, with the annotation of the request (see [`CutPayload`])
#[derive(Deserialize)]
struct SnapshotPayload { image: String, path: String, filename: String, #[serde(default)] cut: Option<CutPayload> }

/// the area `rect` (pixels) of an image that is stored as a snapshot, with the (client side) annotation of the image
/// (`rects` relative to the whole image), which is transferred to the cut (see [`odin_server::store_cut_annotation`])
#[derive(Deserialize)]
struct CutPayload { rect: ImageRect, #[serde(default)] rects: Option<Vec<LabelRect>>, #[serde(default)] attributes: Option<String> }

/// POST payload to remove a stored snapshot (`file`, image and annotation files) or a dataset path with all its
/// contents (`path`)
#[derive(Deserialize)]
struct SnapshotRemovePayload { #[serde(default)] file: Option<String>, #[serde(default)] path: Option<String> }

/// POST payload to store annotations of a stored snapshot `file` (`<dataset-path>/<filename>`). `rects` and `attributes`
/// are handled like in [`AnnotationPayload`]. If `stamp` is set the update is rejected (409) if the annotation was
/// changed since the client loaded it (see [`odin_server::store_snapshot_annotation`])
#[derive(Deserialize)]
struct SnapshotAnnotationPayload {
    file: String,
    #[serde(default)] rects: Option<Vec<LabelRect>>,
    #[serde(default)] attributes: Option<String>,
    #[serde(default)] stamp: Option<u64>
}

#[derive(Deserialize)]
struct QueryPayload { #[serde(default)] bbox: Option<BoundingBox<f64>>, #[serde(default)] pattern: Option<String>, #[serde(default)] watch: bool }

impl LookoutService {
    pub fn new (hactor: ActorHandle<LookoutActorMsg>, dem: Option<DemSource>)->Self {
        LookoutService{hactor, dem}
    }

    /// terrain intersections for camera view rays (POST of JSON `[RayQuery,..]`, returning `[RayHit|null,..]`)
    async fn rays_handler (dem: Option<DemSource>, Json(queries): Json<Vec<RayQuery>>) -> Response {
        let Some(dem) = dem else { return (StatusCode::SERVICE_UNAVAILABLE, "no DEM configured").into_response() };
        if queries.len() > MAX_RAYS { return (StatusCode::BAD_REQUEST, "too many rays").into_response() }

        match dem.ray_intersections( &queries).await {
            Ok(hits) => Json(hits).into_response(),
            Err(e) => (StatusCode::BAD_REQUEST, format!("ray intersection failed: {e}")).into_response()
        }
    }

    /// images are served from our cache dir as `lookout-data/<source>/<file>`
    async fn data_handler (path: AxumPath<String>) -> Response {
        if path.contains("..") { return (StatusCode::BAD_REQUEST, "invalid path").into_response() }
        odin_server::file_response( pkg_cache_dir!().join( path.as_str()), true).await.into_response()
    }

    /// store (or remove) the label (YOLO) and attribute (YAML) files of a cached image and broadcast the new annotation status
    async fn annotation_handler (hactor: ActorHandle<LookoutActorMsg>, Json(p): Json<AnnotationPayload>) -> Response {
        let Some(img_path) = cached_image_path( &p.image) else { return (StatusCode::BAD_REQUEST, "invalid image").into_response() };

        let (labels, attributes) = match store_annotation( &img_path, p.rects.as_deref(), p.attributes.as_deref()).await {
            Ok(status) => status,
            Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => return (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, format!("failed to store annotation: {e}")).into_response()
        };
        if let Err(e) = hactor.send_msg( AnnotationChanged{ image: p.image.clone(), labels, attributes }).await {
            eprintln!("failed to send annotation change: {e:?}");
        }
        Json( serde_json::json!({ "image": p.image, "labels": labels, "attributes": attributes })).into_response()
    }

    /// copy a cached image and its annotation files to `<snapshot-dir>/<path>/<filename>.<img-ext>` (+ `.txt`, `.yaml`).
    /// Existing snapshots are never replaced (409 CONFLICT, see [`odin_server::check_new_snapshot`]) since other users
    /// might have annotated them. The new snapshot entry is broadcast to all clients and returned
    async fn snapshot_handler (hserver: ActorHandle<SpaServerMsg>, Json(p): Json<SnapshotPayload>) -> Response {
        let Some(img_path) = cached_image_path( &p.image) else { return (StatusCode::BAD_REQUEST, "invalid image").into_response() };
        let Some(target) = snapshot_image_path( &p.path, &p.filename, &img_path) else {
            return (StatusCode::BAD_REQUEST, format!("invalid snapshot path '{}/{}' (max {MAX_SNAPSHOT_PATH_DEPTH} dataset levels, [A-Za-z0-9_-] names)", p.path, p.filename)).into_response()
        };
        if !target.parent().map( |d| d.is_dir()).unwrap_or(false) {
            return (StatusCode::BAD_REQUEST, format!("unknown dataset path {}", p.path)).into_response()
        }
        let file = format!("{}/{}", p.path, p.filename);
        if let Err(e) = check_new_snapshot( &snapshot_dir(), &file) { return e.into_response() }
        if let Some(cut) = p.cut {
            return Self::store_cut( &hserver, img_path, target, file, cut.rect, cut.rects, cut.attributes).await
        }

        let result: std::io::Result<()> = async {
            // create the image exclusively so that concurrent copies to the same target can't overwrite each other
            let mut tgt = tokio::fs::OpenOptions::new().write(true).create_new(true).open( &target).await?;
            let mut src = tokio::fs::File::open( &img_path).await?;
            tokio::io::copy( &mut src, &mut tgt).await?;

            let (src_labels, src_attrs) = annotation_paths( &img_path);
            let (tgt_labels, tgt_attrs) = annotation_paths( &target);
            for (src, tgt) in [(src_labels, tgt_labels), (src_attrs, tgt_attrs)] {
                if src.is_file() { tokio::fs::copy( &src, &tgt).await?; }
            }
            Ok(())
        }.await;

        match result {
            Ok(()) => {
                let ext = target.extension().map( |e| e.to_string_lossy().to_string()).unwrap_or_default();
                let entry = snapshot_entry( &file, &ext);
                Self::broadcast_snapshot( &hserver, &entry).await;
                Json( entry).into_response()
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (StatusCode::CONFLICT, format!("snapshot {file} already exists")).into_response(),
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("failed to copy snapshot: {e}")).into_response()
        }
    }

    /// store the cut `rect` of snapshot `file` as new snapshot `<file><suffix>` (with the extension of the original image)
    /// and broadcast its entry (see [`SnapshotCutPayload`]). Existing snapshots are never replaced (409 CONFLICT)
    async fn snapshot_cut_handler (hserver: ActorHandle<SpaServerMsg>, Json(p): Json<SnapshotCutPayload>) -> Response {
        let Some(ext) = snapshot_image_ext( &p.file) else { return (StatusCode::NOT_FOUND, format!("unknown snapshot {}", p.file)).into_response() };
        let Some(file) = cut_snapshot_file( &p.file, &p.suffix, MAX_SNAPSHOT_PATH_DEPTH) else {
            return (StatusCode::BAD_REQUEST, format!("invalid cut suffix '{}' (\"__<group>\" with [A-Za-z0-9-] words)", p.suffix)).into_response()
        };
        let dir = snapshot_dir();
        if let Err(e) = check_new_snapshot( &dir, &file) { return e.into_response() }

        let (src, dst) = (dir.join( format!("{}.{ext}", p.file)), dir.join( format!("{file}.{ext}")));
        Self::store_cut( &hserver, src, dst, file, p.rect, p.rects, p.attributes).await
    }

    /// store the cut `rect` of image `src` as snapshot image `dst` (snapshot `file`) together with the transferred
    /// annotation (`rects` of the whole image and `attributes`), broadcast and return its entry
    async fn store_cut (hserver: &ActorHandle<SpaServerMsg>, src: PathBuf, dst: PathBuf, file: String, rect: ImageRect,
                        rects: Option<Vec<LabelRect>>, attributes: Option<String>) -> Response {
        let tgt = dst.clone();
        let cut = match tokio::task::spawn_blocking( move || cut_image_file( &src, &tgt, &rect, CUT_JPEG_QUALITY)).await {
            Ok(Ok(cut)) => cut,
            Ok(Err(OdinImageError::IOError(e))) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return (StatusCode::CONFLICT, format!("snapshot {file} already exists")).into_response()
            }
            Ok(Err(OdinImageError::InvalidRegion(msg))) => return (StatusCode::BAD_REQUEST, msg).into_response(),
            Ok(Err(e)) => return (StatusCode::INTERNAL_SERVER_ERROR, format!("failed to store cut {file}: {e}")).into_response(),
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, format!("failed to store cut {file}: {e}")).into_response(),
        };
        if let Err(e) = store_cut_annotation( &dst, rects.as_deref(), attributes.as_deref(), cut.src_width, cut.src_height, &cut.rect).await {
            eprintln!("failed to store annotation of cut {file}: {e}"); // the cut is stored, it just has no annotation
        }

        let ext = dst.extension().map( |e| e.to_string_lossy().to_string()).unwrap_or_default();
        let entry = snapshot_entry( &file, &ext);
        Self::broadcast_snapshot( hserver, &entry).await;
        Json( entry).into_response()
    }

    /// notify all clients about a new or updated snapshot (`snapshot` message with a [`snapshot_entry`])
    async fn broadcast_snapshot (hserver: &ActorHandle<SpaServerMsg>, entry: &serde_json::Value) {
        let ws_msg = ws_msg_from_json( Self::mod_path(), "snapshot", &entry.to_string());
        if let Err(e) = hserver.send_msg( BroadcastWsMsg{ws_msg}).await { eprintln!("failed to broadcast snapshot: {e:?}") }
    }

    /// stored snapshot files (images and annotations) are served as `lookout-snapshot/<dataset-path>/<filename>.<ext>`,
    /// their super resolution versions as `lookout-snapshot/<dataset-path>/<filename>__sr-<model>.<ext>`
    async fn snapshot_file_handler (path: AxumPath<String>) -> Response {
        if !is_snapshot_file_with_ext( path.as_str(), MAX_SNAPSHOT_PATH_DEPTH, &SNAPSHOT_FILE_EXTS)
           && !is_super_res_file_with_ext( path.as_str(), MAX_SNAPSHOT_PATH_DEPTH, &SNAPSHOT_IMAGE_EXTS) {
            return (StatusCode::BAD_REQUEST, "invalid snapshot file").into_response()
        }
        odin_server::file_response( snapshot_dir().join( path.as_str()), false).await.into_response()
    }

    /// remove a stored snapshot (image and annotation files) or a dataset path (with all its contents) and broadcast the
    /// removal (`snapshotRemoved` with `{file}` or `snapshotPathRemoved` with `{path}` plus the new `paths`)
    async fn snapshot_remove_handler (hserver: ActorHandle<SpaServerMsg>, Json(p): Json<SnapshotRemovePayload>) -> Response {
        let dir = snapshot_dir();
        let (res, msg_type, msg) = match (&p.file, &p.path) {
            (Some(file), None) => (remove_snapshot( file).await, "snapshotRemoved", serde_json::json!({ "file": file })),
            (None, Some(path)) => (odin_server::remove_path( &dir, path, MAX_SNAPSHOT_PATH_DEPTH).await, "snapshotPathRemoved", serde_json::json!({ "path": path })),
            _ => return (StatusCode::BAD_REQUEST, "either file or path required").into_response()
        };
        match res {
            Ok(()) => {
                let ws_msg = ws_msg_from_json( Self::mod_path(), msg_type, &msg.to_string());
                if let Err(e) = hserver.send_msg( BroadcastWsMsg{ws_msg}).await { eprintln!("failed to broadcast snapshot removal: {e:?}") }
                if p.path.is_some() { broadcast_paths( &hserver, Self::mod_path(), SNAPSHOT_ROOT, &dir, MAX_SNAPSHOT_PATH_DEPTH).await }
                Json( msg).into_response()
            }
            Err(e) => e.into_response()
        }
    }

    /// store (or remove) the label and attribute files of a stored snapshot and broadcast its new entry
    async fn snapshot_annotation_handler (hserver: ActorHandle<SpaServerMsg>, Json(p): Json<SnapshotAnnotationPayload>) -> Response {
        let Some(ext) = snapshot_image_ext( &p.file) else { return (StatusCode::NOT_FOUND, "unknown snapshot").into_response() };
        let img_path = snapshot_dir().join( format!("{}.{ext}", p.file));

        let what = format!("annotation of {}", p.file);
        match store_snapshot_annotation( &img_path, p.rects.as_deref(), p.attributes.as_deref(), p.stamp, &what).await {
            Ok(_) => {
                let entry = snapshot_entry( &p.file, ext);
                Self::broadcast_snapshot( &hserver, &entry).await;
                Json( entry).into_response()
            }
            Err(resp) => resp
        }
    }

    /// viewshed GeoJSON files are served as `lookout-vsh/<source>/<name>.geojson` (stored gzipped), either from the data
    /// dir (fixed cameras) or the cache dir (mobile cameras)
    async fn viewshed_handler (path: AxumPath<String>) -> Response {
        let Some((source, fname)) = path.split_once('/') else { return (StatusCode::BAD_REQUEST, "invalid viewshed path").into_response() };
        if fname.contains("..") || fname.contains('/') || source != sanitize_filename( source) {
            return (StatusCode::BAD_REQUEST, "invalid viewshed name").into_response()
        }
        let dir = fixed_vsh_dir().join( source);
        if dir.join( format!("{fname}.gz")).is_file() || dir.join( fname).is_file() {
            compressable_file_response( dir, fname, "viewshed not found")
        } else {
            compressable_file_response( mobile_vsh_dir().join( source), fname, "viewshed not found")
        }
    }
}

#[async_trait]
impl SpaService for LookoutService {

    fn add_dependencies (&self, spa_builder: SpaServiceList) -> SpaServiceList {
        spa_builder
            .add( build_service!( => ImgLayerService::new()))
            .add( build_service!( => odin_server::code_service::CodeService::new())) // YAML highlighting of image attributes
    }

    fn add_components (&self, spa: &mut SpaComponents) -> OdinServerResult<()>  {
        spa.add_assets( self_crate!(), load_asset);

        spa.add_module( asset_uri!( "odin_lookout_config.js"));
        spa.add_module( asset_uri!( "odin_lookout.js" ));

        spa.add_route( |router, spa_server_state| { // serve image files
            router.route( &format!("/{}/lookout-data/{{*unmatched}}", spa_server_state.name.as_str()), get(Self::data_handler))
        });

        spa.add_route( |router, spa_server_state| { // serve viewshed GeoJSON files
            router.route( &format!("/{}/lookout-vsh/{{*unmatched}}", spa_server_state.name.as_str()), get(Self::viewshed_handler))
        });

        let hactor = self.hactor.clone();
        spa.add_route( move |router, spa_server_state| { // store image annotations in cache (and broadcast availability)
            router.route( &format!("/{}/lookout-annotation", spa_server_state.name.as_str()),
                          post( move |payload: Json<AnnotationPayload>| Self::annotation_handler( hactor, payload)))
        });

        spa.add_route( |router, spa_server_state| { // copy annotated images to snapshot datasets (and broadcast them)
            let hserver = spa_server_state.hself.clone();
            router.route( &format!("/{}/lookout-snapshot", spa_server_state.name.as_str()),
                          post( move |payload: Json<SnapshotPayload>| Self::snapshot_handler( hserver, payload)))
        });

        spa.add_route( |router, spa_server_state| { // serve stored snapshot images and annotation files
            router.route( &format!("/{}/lookout-snapshot/{{*unmatched}}", spa_server_state.name.as_str()), get( Self::snapshot_file_handler))
        });

        spa.add_route( |router, spa_server_state| { // remove stored snapshots or dataset paths (and broadcast removal)
            let hserver = spa_server_state.hself.clone();
            router.route( &format!("/{}/lookout-snapshot-remove", spa_server_state.name.as_str()),
                          post( move |payload: Json<SnapshotRemovePayload>| Self::snapshot_remove_handler( hserver, payload)))
        });

        spa.add_route( |router, spa_server_state| { // store annotations of stored snapshots (and broadcast them)
            let hserver = spa_server_state.hself.clone();
            router.route( &format!("/{}/lookout-snapshot-annotation", spa_server_state.name.as_str()),
                          post( move |payload: Json<SnapshotAnnotationPayload>| Self::snapshot_annotation_handler( hserver, payload)))
        });

        spa.add_route( |router, spa_server_state| { // store cuts of stored snapshots as new snapshots (and broadcast them)
            let hserver = spa_server_state.hself.clone();
            router.route( &format!("/{}/lookout-snapshot-cut", spa_server_state.name.as_str()),
                          post( move |payload: Json<SnapshotCutPayload>| Self::snapshot_cut_handler( hserver, payload)))
        });

        // list and add dataset paths (`get-paths/<mod-path>/snapshot`, `add-path/<mod-path>/snapshot`)
        add_snapshot_path_routes( spa, Self::mod_path(), SNAPSHOT_ROOT, snapshot_dir(), MAX_SNAPSHOT_PATH_DEPTH);

        // super resolution versions of snapshot images (if there are models for webcam images)
        let names: Vec<String> = super_res_registry().model_infos( WEBCAM_TARGET).into_iter().map( |m| m.name).collect();
        if !names.is_empty() {
            add_snapshot_super_res_route( spa, "lookout-snapshot-enhance", "lookout-snapshot", snapshot_dir(), MAX_SNAPSHOT_PATH_DEPTH,
                &SNAPSHOT_IMAGE_EXTS, names,
                std::sync::Arc::new( |name, src, dst| super_res_registry().upscale( name, src, dst).map_err( |e| e.to_string())));
        }

        let dem = self.dem.clone();
        spa.add_route( move |router, spa_server_state| { // server side viewpoint tracking
            router.route( &format!("/{}/lookout-rays", spa_server_state.name.as_str()),
                          post( move |queries: Json<Vec<RayQuery>>| Self::rays_handler( dem, queries)))
        });

        Ok(())
    }

    /// new connections get the stored snapshots, the snapshot dataset paths and the pre-configured cameras subscribed
    /// (and sent) by the actor
    async fn init_connection (&mut self, hself: &ActorHandle<SpaServerMsg>, _is_data_available: bool, conn: &mut WsConnection) -> OdinServerResult<()> {
        let entries = tokio::task::spawn_blocking( snapshot_entries).await.unwrap_or_default();
        let enhancements = super_res_registry().model_infos( WEBCAM_TARGET);
        let ws_msg = ws_msg_from_json( Self::mod_path(), "snapshots", &serde_json::json!({ "snapshots": entries, "enhancements": enhancements }).to_string());
        hself.send_msg( SendWsMsg{ remote_addr: conn.remote_addr, ws_msg }).await?;

        let ws_msg = paths_ws_msg( Self::mod_path(), SNAPSHOT_ROOT, &snapshot_dir(), MAX_SNAPSHOT_PATH_DEPTH);
        hself.send_msg( SendWsMsg{ remote_addr: conn.remote_addr, ws_msg }).await?;

        self.hactor.send_msg( AddConnection( conn.remote_addr)).await?;
        Ok(())
    }

    /// this is what makes per-connection subscriptions safe: it is called for closed websockets and (via the heartbeat)
    /// silently dropped connections
    async fn remove_connection (&mut self, _hself: &ActorHandle<SpaServerMsg>, remote_addr: &SocketAddr) -> OdinServerResult<()> {
        self.hactor.send_msg( RemoveConnection( *remote_addr)).await?;
        Ok(())
    }

    async fn handle_ws_msg (&mut self, _hself: &ActorHandle<SpaServerMsg>, remote_addr: &SocketAddr, ws_msg_parts: &WsMsgParts) -> OdinServerResult<WsMsgReaction> {
        if ws_msg_parts.mod_path == Self::mod_path() {
            let remote_addr = *remote_addr;
            let payload = ws_msg_parts.payload;

            match ws_msg_parts.msg_type {
                "subscribe" => if let Ok(p) = serde_json::from_str::<KeysPayload>( payload) {
                    self.hactor.send_msg( Subscribe{ remote_addr, keys: p.keys }).await?;
                }
                "unsubscribe" => if let Ok(p) = serde_json::from_str::<KeysPayload>( payload) {
                    self.hactor.send_msg( Unsubscribe{ remote_addr, keys: p.keys }).await?;
                }
                "queryCameras" => if let Ok(p) = serde_json::from_str::<QueryPayload>( payload) {
                    self.hactor.send_msg( QueryCameras{ remote_addr, bbox: p.bbox, pattern: p.pattern, watch: p.watch }).await?;
                }
                "unwatchCameras" => {
                    self.hactor.send_msg( UnwatchCameras( remote_addr)).await?;
                }
                "requestViewshed" => if let Ok(p) = serde_json::from_str::<KeyPayload>( payload) {
                    self.hactor.send_msg( RequestViewshed{ remote_addr, key: p.key }).await?;
                }
                "releaseViewshed" => if let Ok(p) = serde_json::from_str::<KeyPayload>( payload) {
                    self.hactor.send_msg( ReleaseViewshed{ remote_addr, key: p.key }).await?;
                }
                other => println!("ignoring unknown lookout message type: {other}")
            }
        }
        Ok( WsMsgReaction::None )
    }
}

/// the cache path of a client image reference `<source>/<file>` (as sent in camera data), if it is valid and exists
fn cached_image_path (image: &str)->Option<PathBuf> {
    let (source, fname) = image.split_once('/')?;
    if source != sanitize_filename( source) || fname != sanitize_filename( fname) || fname.starts_with('.') { return None }
    let path = pkg_cache_dir!().join( source).join( fname);
    path.is_file().then_some( path)
}

/// the snapshot path of a cached image `<snapshot-dir>/<path>/<filename>.<img-ext>` if `path` is a canonical dataset path
/// and `filename` a canonical filename stem (see [`odin_common::fs::is_canonical_rel_path`]), None otherwise
fn snapshot_image_path (path: &str, filename: &str, img_path: &Path)->Option<PathBuf> {
    snapshot_file( path, filename, MAX_SNAPSHOT_PATH_DEPTH)?;
    let ext = img_path.extension()?.to_str()?;
    Some( snapshot_dir().join( path).join( format!("{filename}.{ext}")))
}
