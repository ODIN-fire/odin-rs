/*
 * Copyright © 2024, United States Government, as represented by the Administrator of
 * the National Aeronautics and Space Administration. All rights reserved.
 *
 * The “ODIN” software is licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License. You may obtain a copy
 * of the License at http://www.apache.org/licenses/LICENSE-2.0.
 *
 * Unless required by applicable law or agreed to in writing, software distributed under
 * the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND,
 * either express or implied. See the License for the specific language governing permissions
 * and limitations under the License.
 */
#![allow(unused)]
//#![feature(diagnostic_namespace)]

use std::{net::SocketAddr, path::{Path,PathBuf}, time::Duration};

use axum::{body::Body, response::{Response,IntoResponse}, Router, http::{header,StatusCode as AxStatusCode, HeaderMap, HeaderName}};
use axum_server::{service::MakeService, tls_rustls::RustlsConfig};
use http::{header::CONTENT_ENCODING, HeaderValue};
use tokio::fs::File;
use tokio_util::io::ReaderStream;

use reqwest::StatusCode;
use bytes::Bytes;

use serde::{Deserialize,Serialize};
use tokio::task::JoinHandle;

use odin_build::prelude::*;
use odin_common::{fs::{self, get_filename_extension}, if_let, label, net, strings};
pub use odin_common::net::ServerAddr;

pub mod prelude;
pub mod spa;
pub mod delta_edge;
pub mod access;
pub mod ui_service;
pub mod code_service;
pub mod subscriptions;

pub mod ws_service;
pub use ws_service::{WsMsg,WsMsgParts};

pub mod auth;

pub mod errors;
use errors::{OdinServerResult,op_failed};

define_load_config!{}
define_load_asset!{}

type Result<T> = OdinServerResult<T>;

#[derive(Deserialize,Serialize,Debug)]
pub struct ServerConfig {
    /// the address the server listens on as `<host>:<port>`, with host being an IP address, a DNS name or a local
    /// network (mDNS/bonjour) name such as `beast.local` (see [`ServerAddr`])
    pub sock_addr: ServerAddr,
    pub tls: Option<TlsConfig>, // if set use TLS (https)
    pub heartbeat_interval: Option<Duration>,

    /// optional user authentication/authorization. If not set (default) all resources are publicly accessible
    #[serde(default, skip_serializing_if="Option::is_none")]
    pub auth: Option<odin_common::auth::AuthConfig>,

    /// optional static access key protection for dedicated (edge) servers that are accessed by other servers. If set
    /// all routes require an `Authorization: Bearer <key>` header with a valid key (see [`access`]). Not supported
    /// by `SpaServer` (which uses `auth`)
    #[serde(default, skip_serializing_if="Option::is_none")]
    pub access: Option<access::AccessConfig>,
}

impl ServerConfig {
    /// the server URL. This uses the configured host name (if any) instead of the resolved IP address
    pub fn url(&self) -> String {
        let proto = if self.tls.is_some() {"https"} else {"http"};
        format!("{}://{}", proto, self.sock_addr.authority())
    }
}

#[derive(Deserialize,Serialize,Debug,Clone)]
pub struct TlsConfig {
    pub cert_path: String, // path to PEM encoded certificate
    pub key_path: String,  // path to PEM encoded key data
}

/// get `Response` for given asset
/// NOTE - this has to be kept in sync with `odin_build` compression (which happens automatically)
pub fn get_asset_response (pathname: &str, bytes: Bytes) -> Response<Body> {
    let content_spec = odin_build::get_content_spec(pathname);
    build_ok_response( &content_spec.mime_type, content_spec.encoding, bytes)
}

fn build_ok_response (content_type: &str, encoding: Option<&str>, bytes: Bytes)->Response<Body> {
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", content_type);

    if let Some(enc) = encoding {
        builder = builder.header("Content-Encoding", enc);
    }

    builder.body( Body::from(bytes)).unwrap()
}

/// bind the configured server address(es) and spawn the server task. If the configured host name resolves to several
/// addresses (e.g. the mDNS/bonjour name of the local machine) the server listens on all of them (see
/// [`ServerAddr::bind_addrs`]). Addresses that cannot be bound are reported but only fail the server if none of them can
/// be bound.
/// Binding and TLS initialization happen before the task is spawned, i.e. errors (such as a port that is already in use)
/// are returned to the caller, which can then terminate the application.
/// If the config has an `access` section the key store is loaded (errors are returned) and all routes are protected
pub async fn spawn_server_task (config: &ServerConfig, router: Router) -> OdinServerResult<JoinHandle<()>> {
    let tls_config = if let Some(tls) = &config.tls {
        let cert_path = strings::env_expand( &tls.cert_path);
        let key_path = strings::env_expand( &tls.key_path);
        let rustls_config = RustlsConfig::from_pem_file( PathBuf::from(&cert_path), PathBuf::from(&key_path)).await
            .map_err( |e| op_failed( format!("invalid TLS config (cert: {cert_path}, key: {key_path}): {e}")))?;
        Some( rustls_config)
    } else {
        None
    };

    let router = match &config.access {
        Some(access_config) => {
            let store = access::KeyStore::open( access_config)?;
            if config.tls.is_none() && !config.sock_addr.is_loopback() {
                eprintln!("WARNING: access keys of {} are sent unencrypted (no TLS on non-loopback address)", config.sock_addr);
            }
            println!("server access requires keys from {:?} ({} keys)", store.path(), store.len());
            access::protect( router, store)
        }
        None => router
    };

    let mut listeners: Vec<(SocketAddr,std::net::TcpListener)> = Vec::new();
    for addr in config.sock_addr.bind_addrs() {
        match std::net::TcpListener::bind( addr) {
            Ok(listener) => {
                listener.set_nonblocking(true)?;
                listeners.push( (*addr, listener));
            }
            Err(e) => eprintln!("failed to bind server address {addr}: {e}")
        }
    }
    if listeners.is_empty() {
        return Err( op_failed( format!("server could not bind any address of {}", config.sock_addr)))
    }

    let mut servers = tokio::task::JoinSet::new();
    for (addr, listener) in listeners {
        let router_svc = router.clone().into_make_service_with_connect_info::<SocketAddr>();
        if let Some(tls_config) = &tls_config {
            let server = axum_server::from_tcp_rustls( listener, tls_config.clone())?;
            servers.spawn( async move {
                if let Err(e) = server.serve( router_svc).await { eprintln!("server on {addr} failed: {e}") }
            });
        } else {
            let listener = tokio::net::TcpListener::from_std( listener)?;
            servers.spawn( async move {
                if let Err(e) = axum::serve( listener, router_svc).await { eprintln!("server on {addr} failed: {e}") }
            });
        }
    }

    Ok( tokio::spawn( async move { servers.join_all().await; }))
}

//--- handler utility functions

const STREAM_SIZE: u64 = 65535;

/// this can be used from a handler that returns a (potentially large) file exposing its filename (but not path)
pub async fn file_response<P: AsRef<Path>> (path: P, with_content_disposition: bool) -> impl IntoResponse {
    if !path.as_ref().is_file() { return (AxStatusCode::NOT_FOUND, HeaderMap::new(), Body::empty()) }

    let Some(fname) = fs::filename( &path) else { return (AxStatusCode::BAD_REQUEST, HeaderMap::new(), Body::from("invalid name")) };
    let Some(mime_type) = net::mime_type_for_path( &path) else { return (AxStatusCode::BAD_REQUEST, HeaderMap::new(), Body::from("unsupported mime type")) };
    let Some(flen) = fs::file_length(&path) else { return (AxStatusCode::NO_CONTENT, HeaderMap::new(), Body::from("file empty")) };

    let mut headers = HeaderMap::new();
    headers.insert( header::CONTENT_TYPE, mime_type.parse().unwrap());
    if with_content_disposition {
        headers.insert( header::CONTENT_DISPOSITION, format!("attachment; filename=\"{}\"", fname).parse().unwrap());
    }

    if flen < STREAM_SIZE {
        if let Ok(data) = fs::filepath_contents(path) {
            let body = Body::from(data);
            (AxStatusCode::OK, headers, body)

        } else { (AxStatusCode::INTERNAL_SERVER_ERROR, HeaderMap::new(), Body::empty()) }
    } else {
        if let Ok(file) = tokio::fs::File::open( path).await {
            let stream = ReaderStream::new(file);
            let body = Body::from_stream(stream);
            (AxStatusCode::OK, headers, body)

        } else { (AxStatusCode::INTERNAL_SERVER_ERROR, HeaderMap::new(), Body::empty()) }
    }
}

pub fn server_error (msg: &str) -> impl IntoResponse {
    (AxStatusCode::INTERNAL_SERVER_ERROR, msg.to_string())
}

/// the '/' separated relative pathnames of all (non-hidden) subdirectories of `dir` up to `max_depth` levels, sorted
/// so that parents precede their children. Directory symlinks are followed (`max_depth` also guards against cycles).
/// Used to provide the directory choices of the client side `ui_dialogs.savePath(..)` dialog
pub fn list_subdirs (dir: &Path, max_depth: usize) -> Vec<String> {
    fn collect (dir: &Path, prefix: &str, depth: usize, max_depth: usize, list: &mut Vec<String>) {
        if depth >= max_depth { return }
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    if let Some(name) = entry.file_name().to_str() {
                        if !name.starts_with('.') {
                            let rel_path = if prefix.is_empty() { name.to_string() } else { format!("{prefix}/{name}") };
                            collect( &path, &rel_path, depth+1, max_depth, list);
                            list.push( rel_path);
                        }
                    }
                }
            }
        }
    }

    let mut list = Vec::new();
    collect( dir, "", 0, max_depth, &mut list);
    list.sort();
    list
}

/// response for a `get-paths/<mod-path>/<root>` request: a JSON array with the subdirectories of the directory that is
/// mapped to the logical `root` name (see [`list_subdirs`]). Unknown roots are answered with NOT_FOUND. This only
/// exposes directory names below explicitly mapped roots, never the physical root path itself
pub fn get_paths_response<'a> (roots: impl IntoIterator<Item=(&'a str,&'a Path)>, root: &str, max_depth: usize) -> Response {
    if let Some((_,dir)) = roots.into_iter().find( |(name,_)| *name == root) {
        axum::Json( list_subdirs( dir, max_depth)).into_response()
    } else {
        (AxStatusCode::NOT_FOUND, format!("unknown path root: {root}")).into_response()
    }
}

/// add the GetPaths route `/<spa>/get-paths/<mod_path>/{root}` that provides the directory choices of client side
/// `ui_dialogs.savePath(mod_path, root, ..)` dialogs. `mod_path` is the `SpaService::mod_path()` of the calling service,
/// which keeps routes of different services in the same server apart. `roots` maps logical root names to directories,
/// clients only see the logical names and the relative subdirectories (up to `max_depth` levels)
pub fn add_get_paths_route (spa: &mut spa::SpaComponents, mod_path: &str, roots: Vec<(String,PathBuf)>, max_depth: usize) {
    for (name, dir) in &roots {
        if !dir.is_dir() { // not fatal (dirs might be created later) but users should know
            odin_common::report_config_error( format!("{mod_path} path root '{name}' is not a directory: {dir:?}"));
        }
    }
    let mod_path = mod_path.to_string();
    let roots = std::sync::Arc::new( roots);
    spa.add_route( move |router, spa_server_state| {
        router.route( &format!("/{}/get-paths/{}/{{root}}", spa_server_state.name.as_str(), mod_path),
            axum::routing::get( move |axum::extract::Path(root): axum::extract::Path<String>| {
                let roots = roots.clone();
                async move {
                    let roots = roots.iter().map( |(name,dir)| (name.as_str(), dir.as_path()));
                    get_paths_response( roots, &root, max_depth)
                }
            }))
    });
}

//--- snapshot paths (user extensible directory trees for permanently stored files such as snapshots and datasets)

/// the logical root name of permanently stored snapshots (`$ODIN_ROOT/data/<crate>/snapshot/<dataset-path>/<filename>.*`)
pub const SNAPSHOT_ROOT: &str = "snapshot";

/// the snapshot dir relative `<path>/<filename>` (without extension) of a snapshot if `path` is a canonical relative
/// directory path with max `max_path_depth` levels and `filename` is a canonical filename stem (see
/// [`odin_common::fs::is_canonical_rel_path`]) other than the reserved [`DIR_ATTRIBUTES_STEM`] that does not contain
/// the [`SUPER_RES_TAG`] of derived images, None otherwise
pub fn snapshot_file (path: &str, filename: &str, max_path_depth: usize)->Option<String> {
    (fs::is_canonical_rel_path( path, max_path_depth) && fs::is_canonical_rel_path( filename, 1) && filename != DIR_ATTRIBUTES_STEM
     && !filename.contains( SUPER_RES_TAG))
        .then( || format!("{path}/{filename}"))
}

/// is `file` a valid snapshot file reference (`<path>/<filename>`, see [`snapshot_file`])
pub fn is_snapshot_file (file: &str, max_path_depth: usize)->bool {
    match file.rsplit_once('/') {
        Some((path, filename)) => snapshot_file( path, filename, max_path_depth).is_some(),
        None => false
    }
}

/// check that there is no stored snapshot `file` (`<path>/<filename>`) below `dir`, i.e. no file `<filename>.*` (any
/// extension) in `<dir>/<path>`. Snapshots are never overwritten - their images are invariant and their annotations
/// might have been edited by other users (which is only done through stamp checked updates, see
/// [`store_snapshot_annotation`]). Returns a 409 (CONFLICT) error if the snapshot exists
pub fn check_new_snapshot (dir: &Path, file: &str)->std::result::Result<(),(AxStatusCode,String)> {
    let Some((path, filename)) = file.rsplit_once('/') else { return Err( (AxStatusCode::BAD_REQUEST, format!("invalid snapshot {file}"))) };
    let exists = std::fs::read_dir( dir.join( path)).map( |rd| rd.flatten().any( |e| {
        let p = e.path();
        p.is_file() && p.file_stem().map( |s| s == filename).unwrap_or(false)
    })).unwrap_or(false);
    if exists { Err( (AxStatusCode::CONFLICT, format!("snapshot {file} already exists"))) } else { Ok(()) }
}

/// is `file_ext` a valid snapshot file reference with one of the extensions `exts` (`<path>/<filename>.<ext>`)
pub fn is_snapshot_file_with_ext (file_ext: &str, max_path_depth: usize, exts: &[&str])->bool {
    file_ext.rsplit_once('.')
        .map( |(file,ext)| exts.contains( &ext) && is_snapshot_file( file, max_path_depth))
        .unwrap_or(false)
}

/// the snapshot files `(<path>/<filename>, <ext>)` below `dir` (max `max_path_depth` dataset levels) that have one of
/// the extensions `exts`. Files with non-canonical paths or names (e.g. manually copied or "._*" files of external
/// drives) are ignored. This is blocking
pub fn list_snapshot_files (dir: &Path, max_path_depth: usize, exts: &[&str])->Vec<(String,String)> {
    fn collect (dir: &Path, prefix: &str, depth: usize, max_depth: usize, exts: &[&str], list: &mut Vec<(String,String)>) {
        let Ok(rd) = std::fs::read_dir( dir) else { return };
        for e in rd.flatten() {
            let fname = e.file_name().to_string_lossy().to_string();
            if fname.starts_with('.') { continue }
            let rel = if prefix.is_empty() { fname } else { format!("{prefix}/{fname}") };
            let path = e.path();

            if path.is_dir() {
                if depth < max_depth { collect( &path, &rel, depth+1, max_depth, exts, list) }
            } else if depth > 0 && is_snapshot_file_with_ext( &rel, max_depth, exts) {
                if let Some((file,ext)) = rel.rsplit_once('.') { list.push( (file.to_string(), ext.to_string())) }
            }
        }
    }
    let mut list = Vec::new();
    collect( dir, "", 0, max_path_depth, exts, &mut list);
    list.sort();
    list
}

//--- super resolution versions of snapshot images (see odin_image::super_res)

/// the filename tag of super resolution versions of snapshot images: `<path>/<filename>__sr-<model>.<ext>` is the
/// version of snapshot `<path>/<filename>` that was upscaled with model `<model>`. These files are not snapshots (see
/// [`snapshot_file`]), they are removed together with their snapshot (see [`remove_super_res_files`])
pub const SUPER_RES_TAG: &str = "__sr-";

/// the snapshot dir relative file (without extension) of the super resolution version `model` of snapshot `file`
pub fn super_res_file (file: &str, model: &str)->String { format!("{file}{SUPER_RES_TAG}{model}") }

/// is `model` a valid model name of super resolution files (see [`SUPER_RES_TAG`])
pub fn is_super_res_model_name (model: &str)->bool {
    fs::is_canonical_rel_path( model, 1) && !model.contains("__") && !model.starts_with('_') && !model.ends_with('_')
}

/// is `file_ext` a super resolution version (`<path>/<filename>__sr-<model>.<ext>`) of a snapshot file with one of the
/// extensions `exts`
pub fn is_super_res_file_with_ext (file_ext: &str, max_path_depth: usize, exts: &[&str])->bool {
    let Some((file, ext)) = file_ext.rsplit_once('.') else { return false };
    let Some((base, model)) = file.rsplit_once( SUPER_RES_TAG) else { return false };
    exts.contains( &ext) && is_snapshot_file( base, max_path_depth) && is_super_res_model_name( model)
}

/// remove all super resolution versions (including incomplete temporary files) of snapshot `file` below `dir`
pub async fn remove_super_res_files (dir: &Path, file: &str)->std::io::Result<()> {
    let Some((path, filename)) = file.rsplit_once('/') else { return Ok(()) };
    let prefix = format!("{filename}{SUPER_RES_TAG}");
    let mut rd = match tokio::fs::read_dir( dir.join( path)).await {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e)
    };
    while let Some(e) = rd.next_entry().await? {
        if e.file_name().to_string_lossy().starts_with( &prefix) { tokio::fs::remove_file( e.path()).await? }
    }
    Ok(())
}

/// a function that creates the super resolution version of snapshot image `src` with model `name` as `dst` (blocking).
/// `dst` must only exist once it is complete
pub type SuperResFn = std::sync::Arc<dyn Fn(&str,&Path,&Path)->std::result::Result<(),String> + Send + Sync>;

#[derive(Deserialize)]
struct SuperResPayload { file: String, name: String }

/// requests that are currently processed (output path -> lock), so that concurrent requests for the same output wait
/// for the first one instead of computing it again
static SUPER_RES_JOBS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<PathBuf,std::sync::Arc<tokio::sync::Mutex<()>>>>> =
    std::sync::LazyLock::new( || std::sync::Mutex::new( std::collections::HashMap::new()));

/// add a POST `<route>` with `{file, name}` that returns `{url}` of the super resolution version of snapshot image
/// `file` (`<path>/<filename>`, see [`snapshot_file`]) with model `name` (one of `names`). The image is created with
/// `super_res` (in a blocking task) if it does not exist yet and stored next to the snapshot image as
/// `<path>/<filename>__sr-<name>.<ext>` (with the extension of the snapshot image, see [`SUPER_RES_TAG`]). The returned
/// url is `<url_prefix>/<path>/<filename>__sr-<name>.<ext>` (the file route of the service has to accept it, see
/// [`is_super_res_file_with_ext`]). Snapshot images have one of the extensions `img_exts`
pub fn add_snapshot_super_res_route (spa: &mut spa::SpaComponents, route: &str, url_prefix: &str, dir: PathBuf, max_depth: usize,
                                     img_exts: &'static [&'static str], names: Vec<String>, super_res: SuperResFn) {
    let (route, url_prefix) = (route.to_string(), url_prefix.to_string());
    spa.add_route( move |router, spa_server_state| {
        router.route( &format!("/{}/{}", spa_server_state.name.as_str(), route),
            axum::routing::post( move |axum::Json(p): axum::Json<SuperResPayload>| async move {
                if !is_snapshot_file( &p.file, max_depth) { return (AxStatusCode::BAD_REQUEST, "invalid snapshot".to_string()).into_response() }
                if !names.contains( &p.name) { return (AxStatusCode::BAD_REQUEST, format!("unknown model {}", p.name)).into_response() }
                let Some(ext) = img_exts.iter().find( |ext| dir.join( format!("{}.{ext}", p.file)).is_file()) else {
                    return (AxStatusCode::NOT_FOUND, "unknown snapshot".to_string()).into_response()
                };

                let src = dir.join( format!("{}.{ext}", p.file));
                let dst_file = format!("{}.{ext}", super_res_file( &p.file, &p.name));
                let dst = dir.join( &dst_file);
                match create_super_res( &p.name, src, dst, super_res.clone()).await {
                    Ok(()) => axum::Json( serde_json::json!({ "url": format!("{url_prefix}/{dst_file}") })).into_response(),
                    Err(msg) => {
                        eprintln!("super resolution {} of {} failed: {msg}", p.name, p.file);
                        (AxStatusCode::INTERNAL_SERVER_ERROR, msg).into_response()
                    }
                }
            }))
    });
}

async fn create_super_res (name: &str, src: PathBuf, dst: PathBuf, super_res: SuperResFn)->std::result::Result<(),String> {
    if dst.is_file() { return Ok(()) }

    let lock = SUPER_RES_JOBS.lock().unwrap().entry( dst.clone()).or_default().clone();
    let _guard = lock.lock().await;
    let res = if dst.is_file() { // created by a concurrent request
        Ok(())
    } else {
        let (name, dst) = (name.to_string(), dst.clone());
        tokio::task::spawn_blocking( move || super_res( &name, &src, &dst)).await.unwrap_or_else( |e| Err( e.to_string()))
    };
    SUPER_RES_JOBS.lock().unwrap().remove( &dst);
    res
}

//--- cuts (sub-images) of snapshot images

/// is `suffix` a valid filename suffix of snapshot cuts: one or more `__<group>` filename groups (see the ODIN filename
/// conventions) with `[A-Za-z0-9-]` words that are separated by single '_' (e.g. "__2" or "__smoke_1")
pub fn is_cut_suffix (suffix: &str)->bool {
    let Some(groups) = suffix.strip_prefix("__") else { return false };
    !groups.is_empty() && groups.split("__").all( |g| {
        !g.is_empty() && g.split('_').all( |w| !w.is_empty() && w.chars().all( |c| c.is_ascii_alphanumeric() || c == '-'))
    })
}

/// the snapshot file (`<path>/<filename><suffix>`) of the cut `suffix` of snapshot `file` if `suffix` is valid (see
/// [`is_cut_suffix`]) and the result is a valid snapshot file (see [`snapshot_file`]), None otherwise
pub fn cut_snapshot_file (file: &str, suffix: &str, max_path_depth: usize)->Option<String> {
    if !is_cut_suffix( suffix) || !is_snapshot_file( file, max_path_depth) { return None }
    let cut = format!("{file}{suffix}");
    is_snapshot_file( &cut, max_path_depth).then_some( cut)
}

/// POST payload to store the cut (sub-image) `rect` (pixels of the original image) of snapshot `file` as new snapshot
/// `<file><suffix>` (see [`cut_snapshot_file`]). `rects` (relative to the original image) and `attributes` are the
/// annotation of the original, which is transferred to the cut (see [`store_cut_annotation`])
#[derive(Deserialize,Debug)]
pub struct SnapshotCutPayload {
    pub file: String,
    pub suffix: String,
    pub rect: label::ImageRect,
    #[serde(default)] pub rects: Option<Vec<label::LabelRect>>,
    #[serde(default)] pub attributes: Option<String>,
}

/// store the annotation of a cut `cut` of an image with `src_width` x `src_height` pixels as annotation of the cut image
/// `img_path`: label rectangles of the original image that are (mostly) within the cut are clipped and converted to
/// relative coordinates of the cut (see [`label::cut_label_rects`]), attributes are copied
pub async fn store_cut_annotation (img_path: &Path, rects: Option<&[label::LabelRect]>, attributes: Option<&str>,
                                   src_width: u32, src_height: u32, cut: &label::ImageRect)->std::io::Result<(bool,bool)> {
    let rects = rects.map( |rects| label::cut_label_rects( rects, src_width, src_height, cut, label::MIN_CUT_LABEL_FRACTION));
    label::store_annotation( img_path, rects.as_deref(), attributes).await
}

/// the reserved filename stem of directory attribute files (`<dir>/_dir.yaml`, e.g. to describe the event of a dataset
/// path). This is not a valid snapshot filename (see [`snapshot_file`]). Keeping the file inside of the directory makes
/// sure it is not lost if the directory is copied or moved
pub const DIR_ATTRIBUTES_STEM: &str = "_dir";
pub const DIR_ATTRIBUTES_FILE: &str = "_dir.yaml";

/// the stamps (see [`odin_common::label::file_stamp`]) of all directories below `dir` (max `max_depth` levels) that
/// have attributes (a [`DIR_ATTRIBUTES_FILE`]), as JSON object `{<rel-dir>: <stamp>,..}`
pub fn dir_attribute_stamps (dir: &Path, max_depth: usize)->serde_json::Map<String,serde_json::Value> {
    list_subdirs( dir, max_depth).into_iter()
        .filter_map( |p| {
            let stamp = label::file_stamp( &dir.join( &p).join( DIR_ATTRIBUTES_FILE));
            (stamp > 0).then( || (p, stamp.into()))
        })
        .collect()
}

/// the client representation of the directories of a logical `root` that is mapped to `dir`:
/// `{root, maxDepth, paths:[<rel-dir>,..], attributes:{<rel-dir>:<stamp>,..}}`
pub fn paths_payload (root: &str, dir: &Path, max_depth: usize)->serde_json::Value {
    serde_json::json!({ "root": root, "maxDepth": max_depth, "paths": list_subdirs( dir, max_depth), "attributes": dir_attribute_stamps( dir, max_depth) })
}

/// the websocket message (of service `mod_path`) that notifies clients about changed directories of a logical `root`:
/// `{"mod":<mod_path>,"paths":<paths_payload>}` (see [`paths_payload`]). Services send this on new connections, it is
/// broadcast if paths or directory attributes were added, changed or removed
pub fn paths_ws_msg (mod_path: &str, root: &str, dir: &Path, max_depth: usize)->String {
    let payload = paths_payload( root, dir, max_depth);
    format!(r#"{{"mod":{mod_path:?},"paths":{payload}}}"#)
}

/// broadcast the current directories of a logical `root` to all clients (e.g. after a directory was added or removed)
pub async fn broadcast_paths (hserver: &odin_actor::prelude::ActorHandle<spa::SpaServerMsg>, mod_path: &str, root: &str, dir: &Path, max_depth: usize) {
    let ws_msg = paths_ws_msg( mod_path, root, dir, max_depth);
    if let Err(e) = hserver.send_msg( spa::BroadcastWsMsg{ws_msg}).await { eprintln!("failed to broadcast {root} paths: {e:?}") }
}

/// create the directory for a (canonical, see [`odin_common::fs::is_canonical_rel_path`]) relative `path` below `dir`
pub async fn add_path (dir: &Path, path: &str, max_depth: usize)->std::result::Result<(),(AxStatusCode,String)> {
    if !fs::is_canonical_rel_path( path, max_depth) {
        return Err( (AxStatusCode::BAD_REQUEST, format!("invalid path '{path}' (max {max_depth} levels of [A-Za-z0-9_-] names)")))
    }
    tokio::fs::create_dir_all( dir.join( path)).await
        .map_err( |e| (AxStatusCode::INTERNAL_SERVER_ERROR, format!("failed to create path '{path}': {e}")))
}

/// remove the directory of a (canonical) relative `path` below `dir` with all its contents. Callers have to make sure
/// there are no pending operations on its contents
pub async fn remove_path (dir: &Path, path: &str, max_depth: usize)->std::result::Result<(),(AxStatusCode,String)> {
    if !fs::is_canonical_rel_path( path, max_depth) { return Err( (AxStatusCode::BAD_REQUEST, format!("invalid path '{path}'"))) }
    let path_dir = dir.join( path);
    if !path_dir.is_dir() { return Err( (AxStatusCode::NOT_FOUND, format!("unknown path '{path}'"))) }
    tokio::fs::remove_dir_all( &path_dir).await
        .map_err( |e| (AxStatusCode::INTERNAL_SERVER_ERROR, format!("failed to remove path '{path}': {e}")))
}

//--- stamp checked annotation updates (concurrent edits of snapshot annotations by several users)

/// serializes stamp check and update of annotation files so that concurrent saves can't both pass the check
static ANNOTATION_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> = std::sync::LazyLock::new( || tokio::sync::Mutex::new(()));

/// the 409 (CONFLICT) response for an update of `what` that was based on an outdated stamp: `{error, stamp}` with the
/// current stamp, which clients can send to overwrite the changes of the other user
pub fn stamp_conflict_response (what: &str, current_stamp: u64)->Response {
    (AxStatusCode::CONFLICT, axum::Json( serde_json::json!({ "error": format!("{what} was changed by another user"), "stamp": current_stamp }))).into_response()
}

fn store_error_response (e: std::io::Error, what: &str)->Response {
    if e.kind() == std::io::ErrorKind::InvalidInput {
        (AxStatusCode::BAD_REQUEST, e.to_string()).into_response()
    } else {
        (AxStatusCode::INTERNAL_SERVER_ERROR, format!("failed to store {what}: {e}")).into_response()
    }
}

/// store the annotation files of a (permanently stored) snapshot image (see [`label::store_annotation`]). If `stamp`
/// is set it has to be the current [`label::annotation_stamp`] of the image, otherwise the files were changed since
/// the client loaded them and the update is rejected with a [`stamp_conflict_response`]. Returns the new annotation
/// stamp of the image
pub async fn store_snapshot_annotation (img_path: &Path, rects: Option<&[label::LabelRect]>, attributes: Option<&str>,
                                        stamp: Option<u64>, what: &str)->std::result::Result<u64,Response> {
    let _lock = ANNOTATION_LOCK.lock().await;
    if let Some(stamp) = stamp {
        let current = label::annotation_stamp( img_path);
        if current != stamp { return Err( stamp_conflict_response( what, current)) }
    }
    label::store_annotation( img_path, rects, attributes).await.map_err( |e| store_error_response( e, what))?;
    Ok( label::annotation_stamp( img_path))
}

/// store (or remove if empty) the [`DIR_ATTRIBUTES_FILE`] of `dir`, with the same stamp check as
/// [`store_snapshot_annotation`]. Returns the new stamp (0 if removed)
pub async fn store_dir_attributes (dir: &Path, attributes: &str, stamp: Option<u64>, what: &str)->std::result::Result<u64,Response> {
    let path = dir.join( DIR_ATTRIBUTES_FILE);
    let _lock = ANNOTATION_LOCK.lock().await;
    if let Some(stamp) = stamp {
        let current = label::file_stamp( &path);
        if current != stamp { return Err( stamp_conflict_response( what, current)) }
    }
    label::store_attributes( &path, attributes).await.map_err( |e| store_error_response( e, what))?;
    Ok( label::file_stamp( &path))
}

#[derive(Deserialize)]
struct AddPathPayload { path: String }

#[derive(Deserialize)]
struct DirAttributesPayload { path: String, attributes: String, #[serde(default)] stamp: Option<u64> }

/// add the routes of a user extensible directory tree with logical name `root` that is mapped to `dir` (max `max_depth`
/// levels), which is used by client side `ui_windows.SnapshotWindow`s and `ui_windows.SnapshotTree`s:
///   - GET `get-paths/<mod_path>/<root>` (see [`add_get_paths_route`])
///   - POST `add-path/<mod_path>/<root>` with `{path}`: create a new directory. The new directory list is broadcast to all
///     clients as `paths` message of `mod_path` (see [`paths_ws_msg`]) and returned as [`paths_payload`]
///   - GET `dir-attributes/<mod_path>/<root>/<path>`: the [`DIR_ATTRIBUTES_FILE`] of a directory
///   - POST `dir-attributes/<mod_path>/<root>` with `{path, attributes, stamp}`: store (or remove if empty) directory
///     attributes (see [`store_dir_attributes`]). The new stamps are broadcast as `paths` message, the response is
///     `{path, stamp}`
/// Paths are only added by this route, removing them is up to the service (which sees their contents)
pub fn add_snapshot_path_routes (spa: &mut spa::SpaComponents, mod_path: &str, root: &str, dir: PathBuf, max_depth: usize) {
    add_get_paths_route( spa, mod_path, vec![ (root.to_string(), dir.clone()) ], max_depth);

    let (mod_path, root) = (mod_path.to_string(), root.to_string());
    {
        let (mod_path, root, dir) = (mod_path.clone(), root.clone(), dir.clone());
        spa.add_route( move |router, spa_server_state| {
            let hserver = spa_server_state.hself.clone();
            router.route( &format!("/{}/add-path/{}/{}", spa_server_state.name.as_str(), mod_path, root),
                axum::routing::post( move |axum::Json(p): axum::Json<AddPathPayload>| async move {
                    match add_path( &dir, &p.path, max_depth).await {
                        Ok(()) => {
                            broadcast_paths( &hserver, &mod_path, &root, &dir, max_depth).await;
                            axum::Json( paths_payload( &root, &dir, max_depth)).into_response()
                        }
                        Err(e) => e.into_response()
                    }
                }))
        });
    }
    {
        let (mod_path, root, dir) = (mod_path.clone(), root.clone(), dir.clone());
        spa.add_route( move |router, spa_server_state| {
            router.route( &format!("/{}/dir-attributes/{}/{}/{{*path}}", spa_server_state.name.as_str(), mod_path, root),
                axum::routing::get( move |axum::extract::Path(path): axum::extract::Path<String>| async move {
                    if !fs::is_canonical_rel_path( &path, max_depth) { return (AxStatusCode::BAD_REQUEST, "invalid path").into_response() }
                    file_response( dir.join( &path).join( DIR_ATTRIBUTES_FILE), false).await.into_response()
                }))
        });
    }
    spa.add_route( move |router, spa_server_state| {
        let hserver = spa_server_state.hself.clone();
        router.route( &format!("/{}/dir-attributes/{}/{}", spa_server_state.name.as_str(), mod_path, root),
            axum::routing::post( move |axum::Json(p): axum::Json<DirAttributesPayload>| async move {
                if !fs::is_canonical_rel_path( &p.path, max_depth) { return (AxStatusCode::BAD_REQUEST, "invalid path").into_response() }
                let path_dir = dir.join( &p.path);
                if !path_dir.is_dir() { return (AxStatusCode::NOT_FOUND, format!("unknown path '{}'", p.path)).into_response() }

                match store_dir_attributes( &path_dir, &p.attributes, p.stamp, &format!("attributes of {}", p.path)).await {
                    Ok(stamp) => {
                        broadcast_paths( &hserver, &mod_path, &root, &dir, max_depth).await;
                        axum::Json( serde_json::json!({ "path": p.path, "stamp": stamp })).into_response()
                    }
                    Err(resp) => resp
                }
            }))
    });
}

// TODO - this should be merged with file_response()
pub fn compressable_file_response<P: AsRef<Path>> (dir: P, path: &str, not_found_msg: &str)->Response {
    let file_ext = get_filename_extension(path);

    for (ext,enc) in net::ENC_MAP.iter() {
        let pathname = if file_ext == Some(*ext) { // check if path aleady has an enc extension
            dir.as_ref().join( path)
        } else {
            dir.as_ref().join( format!("{path}.{ext}"))
        };

        if pathname.is_file() {
            let mut headers = HeaderMap::new();
            headers.insert( CONTENT_ENCODING, HeaderValue::from_static(enc));
            return (AxStatusCode::OK, headers, std::fs::read(pathname).unwrap()).into_response()
        }
    }

    // try original path if no compressed version found
    let pathname = dir.as_ref().join( path);
    if pathname.is_file() {
        (AxStatusCode::OK, std::fs::read(pathname).unwrap()).into_response()
    } else {
        (AxStatusCode::NOT_FOUND, not_found_msg.to_string()).into_response()
    }
}

//--- syntactic sugar macros

#[macro_export]
macro_rules! asset_uri {
    ($fname:literal) => {
        concat!("./asset/", env!("CARGO_PKG_NAME"), "/", $fname)
    };
    ($crate_name:ident, $fname:literal) => {
        concat!("./asset/", stringify!($crate_name), "/", $fname)
    }
}

#[macro_export]
macro_rules! proxy_uri {
    ($pname:literal, $rel_uri:literal) => {
        concat!( "./proxy/", $pname, "/", $rel_uri)
    }
}

#[macro_export]
macro_rules! self_crate {
    () => { env!("CARGO_PKG_NAME") }
}

/// macro to create closure that instantiate a SpaService.
/// since this closure does not have call arguments and only gets its input from captures we adopt the same syntax as
/// for the `odin_action` macros (the `=>` denoting that the right hand side is the body of a move closure expression):
/// ```
///    build_service!( $( let V_NAME = V_EXPR ),* => MOVE_CLOSURE_EXPR )
/// ```
/// example:
/// ```rust
///    build_service( let hactor = some_actor_handle.clone() => MyService::new( hactor));
/// ```
/// which gets expanded into
/// ```rust
///    { let hactor = some_actor_handle.clone();
///      move || { MyService::new( hactor) }
///    }
/// ```
#[macro_export]
macro_rules! build_service {
    ( $( let $v:ident $( : $v_type:ty )? = $v_expr:expr ),* => $e:expr) => {
        {
            $( let $v  $( : $v_type )? = $v_expr; )*
            move || { $e }
        }
    }
}
