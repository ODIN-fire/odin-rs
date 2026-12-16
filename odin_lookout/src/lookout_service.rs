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
use odin_common::BoundingBox;
use odin_server::{prelude::*, add_get_paths_route};
use odin_cesium::ImgLayerService;
use odin_dem::{DemSource, RayQuery};

use crate::{
    load_asset, sanitize_filename, annotation_paths, yolo_labels, LabelRect,
    actor::{AddConnection, AnnotationChanged, LookoutActorMsg, QueryCameras, ReleaseViewshed, RemoveConnection, RequestViewshed, Subscribe, Unsubscribe, UnwatchCameras},
    viewshed::{fixed_vsh_dir, mobile_vsh_dir}
};

/// max number of rays per ray intersection request (to bound server load)
const MAX_RAYS: usize = 256;

/// logical root name of the datasets dir for `get-paths/<mod-path>/<root>` requests (directory choices of `savePath` dialogs)
const DATASETS_ROOT: &str = "datasets";

/// max number of dataset directory levels we send to clients
const MAX_DATASET_DEPTH: usize = 4;

/// max size of attribute text [bytes]
const MAX_ATTRIBUTES_LEN: usize = 64 * 1024;

/// the root dir of permanently stored (annotated) images: `$ODIN_ROOT/data/odin_lookout/datasets/`
pub fn datasets_dir ()->PathBuf { pkg_data_dir!().join( DATASETS_ROOT) }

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

/// POST payload to copy a cached image with its annotation files to a dataset (`path` is relative to [`datasets_dir`])
#[derive(Deserialize)]
struct DatasetPayload { image: String, path: String }

#[derive(Deserialize)]
struct QueryPayload { #[serde(default)] bbox: Option<BoundingBox<f64>>, #[serde(default)] watch: bool }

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
        let (labels_path, attrs_path) = annotation_paths( &img_path);

        if let Some(rects) = &p.rects {
            if let Err(e) = write_or_remove( &labels_path, &yolo_labels( rects)).await {
                return (StatusCode::INTERNAL_SERVER_ERROR, format!("failed to store labels: {e}")).into_response()
            }
        }
        if let Some(attrs) = &p.attributes {
            if attrs.len() > MAX_ATTRIBUTES_LEN { return (StatusCode::BAD_REQUEST, "attributes too long").into_response() }
            let attrs = if attrs.trim().is_empty() { "" } else { attrs.as_str() };
            if let Err(e) = write_or_remove( &attrs_path, attrs).await {
                return (StatusCode::INTERNAL_SERVER_ERROR, format!("failed to store attributes: {e}")).into_response()
            }
        }

        let (labels, attributes) = (labels_path.is_file(), attrs_path.is_file());
        if let Err(e) = hactor.send_msg( AnnotationChanged{ image: p.image.clone(), labels, attributes }).await {
            eprintln!("failed to send annotation change: {e:?}");
        }
        Json( serde_json::json!({ "image": p.image, "labels": labels, "attributes": attributes })).into_response()
    }

    /// copy a cached image and its annotation files to `<datasets-dir>/<path>.<img-ext>` (+ `.txt`, `.yaml`). Annotation
    /// files of a previous copy that don't exist for the cached image are removed so that all three are consistent
    async fn dataset_handler (Json(p): Json<DatasetPayload>) -> Response {
        let Some(img_path) = cached_image_path( &p.image) else { return (StatusCode::BAD_REQUEST, "invalid image").into_response() };
        let Some(target) = dataset_image_path( &p.path, &img_path) else { return (StatusCode::BAD_REQUEST, "invalid dataset path").into_response() };

        let result: std::io::Result<()> = async {
            if let Some(dir) = target.parent() { tokio::fs::create_dir_all( dir).await?; }
            tokio::fs::copy( &img_path, &target).await?;
            let (src_labels, src_attrs) = annotation_paths( &img_path);
            let (tgt_labels, tgt_attrs) = annotation_paths( &target);
            for (src, tgt) in [(src_labels, tgt_labels), (src_attrs, tgt_attrs)] {
                if src.is_file() { tokio::fs::copy( &src, &tgt).await?; } else if tgt.is_file() { tokio::fs::remove_file( &tgt).await?; }
            }
            Ok(())
        }.await;

        match result {
            Ok(()) => {
                let rel = target.strip_prefix( datasets_dir()).map( |p| p.to_string_lossy().to_string()).unwrap_or_default();
                Json( serde_json::json!({ "path": rel })).into_response()
            }
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("failed to copy to dataset: {e}")).into_response()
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

        spa.add_route( |router, spa_server_state| { // copy annotated images to datasets
            router.route( &format!("/{}/lookout-dataset", spa_server_state.name.as_str()), post( Self::dataset_handler))
        });

        // GetPaths (`get-paths/<mod-path>/datasets`): dataset directory choices for savePath dialogs
        add_get_paths_route( spa, Self::mod_path(), vec![ (DATASETS_ROOT.to_string(), datasets_dir()) ], MAX_DATASET_DEPTH);

        let dem = self.dem.clone();
        spa.add_route( move |router, spa_server_state| { // server side viewpoint tracking
            router.route( &format!("/{}/lookout-rays", spa_server_state.name.as_str()),
                          post( move |queries: Json<Vec<RayQuery>>| Self::rays_handler( dem, queries)))
        });

        Ok(())
    }

    /// new connections get the pre-configured cameras subscribed (and sent) by the actor
    async fn init_connection (&mut self, _hself: &ActorHandle<SpaServerMsg>, _is_data_available: bool, conn: &mut WsConnection) -> OdinServerResult<()> {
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
                    self.hactor.send_msg( QueryCameras{ remote_addr, bbox: p.bbox, watch: p.watch }).await?;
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

/// the dataset path for a logical `path` relative to [`datasets_dir`] (as returned by savePath dialogs). The image
/// extension of the source image is used (replacing image extensions of `path`). Returns None for invalid paths
fn dataset_image_path (path: &str, img_path: &Path)->Option<PathBuf> {
    let elems: Vec<&str> = path.split('/').filter( |e| !e.is_empty() && *e != ".").collect();
    if elems.is_empty() || elems.iter().any( |e| *e == ".." || e.starts_with('.') || e.contains('\\')) { return None }

    let mut target = datasets_dir();
    for e in &elems { target.push( e); }

    let ext = img_path.extension()?.to_str()?;
    let has_img_ext = target.extension().and_then( |e| e.to_str())
        .map( |e| matches!( e.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png" | "webp" | "txt" | "yaml")).unwrap_or(false);
    if has_img_ext { target.set_extension( ext); } else { target.as_mut_os_string().push( format!(".{ext}")); }
    Some( target)
}

/// write `content` to `path` or remove `path` if `content` is empty
async fn write_or_remove (path: &Path, content: &str)->std::io::Result<()> {
    if content.is_empty() {
        if path.is_file() { tokio::fs::remove_file( path).await?; }
        Ok(())
    } else {
        tokio::fs::write( path, content).await
    }
}
