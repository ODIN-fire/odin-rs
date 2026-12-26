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

//! `odin_lookout` is a generic (multi-provider, multi-type) camera import and display crate. Cameras are obtained from
//! data source specific *connectors* ([`alert_west`], [`alert_ca`]), they can be PTZ, static or mobile (airborne/ground)
//! cameras, and clients explicitly subscribe to the cameras they want to see. See the `odin_lookout.md` doc for
//! design rationale

use std::{collections::{HashMap,HashSet,VecDeque}, path::PathBuf, sync::Arc};
use serde::{Serialize,Deserialize,Deserializer};
use async_trait::async_trait;
use reqwest::Client;
use tokio::sync::watch;
use uom::si::{f64::Length, length::meter};

use odin_build::{define_load_config, define_load_asset, pkg_cache_dir};
use odin_actor::prelude::*;
use odin_common::{
    BoundingBox, fs::{ensure_writable_dir, sanitize_filename}, net::{download_url, NO_HEADERS}, angle::{Angle360, Angle90}, cartesian3::Cartesian3, datetime::EpochMillis,
    geo::GeoPoint3, json_writer::{JsonWritable, JsonWriter, NumFormat}
};
use odin_dem::{DemSource, RayHit, RayQuery};
use odin_server::{spa::SpaService, ws_service::ws_msg_from_json};
use odin_macro::public_struct;

pub mod errors;
use errors::{op_failed, OdinLookoutError, Result};

pub mod alert_west;
use alert_west::AlertWestConfig;

pub mod alert_ca;
use alert_ca::AlertCaConfig;

pub mod viewshed;
use viewshed::ViewshedConfig;

pub mod actor;
use actor::LookoutActorMsg;

pub mod lookout_service;
use lookout_service::LookoutService;

pub mod overlay;

define_load_config!{}
define_load_asset!{}

/// a batch of websocket messages, each with its own receiver group (see `odin_server::spa::SendWsMsgBatch`)
pub use odin_server::subscriptions::WsBatch;

/* #region camera data model ******************************************************************************************/

/// the type of camera. Mobile cameras (airborne, ground) can change their position between updates
#[derive(Debug,Clone,Copy,PartialEq,Eq,Hash,Serialize,Deserialize)]
pub enum CameraKind { Ptz, Static, Airborne, Ground }

impl CameraKind {
    pub fn as_str (&self)->&'static str {
        match self { CameraKind::Ptz => "ptz", CameraKind::Static => "static", CameraKind::Airborne => "airborne", CameraKind::Ground => "ground" }
    }

    /// can the camera move (i.e. is the position part of the time dependent state)
    pub fn is_mobile (&self)->bool { matches!( self, CameraKind::Airborne | CameraKind::Ground) }
}

/// the globally unique key of a camera, which is `<source>/<id>`
pub fn camera_key (source: &str, id: &str)->Arc<str> { Arc::from( format!("{source}/{id}")) }

/// split a camera key into (source,id)
pub fn split_camera_key (key: &str)->Option<(&str,&str)> { key.split_once('/') }

/// the catalog entry of a camera, which is what clients get when querying available cameras. This is a compact,
/// slowly changing subset of the [`Camera`] state
#[derive(Debug,Clone)]
#[public_struct]
struct CameraInfo {
    key: Arc<str>,
    source: Arc<str>,
    id: Arc<str>,
    kind: CameraKind,
    name: String,
    provider: Option<String>,
    lon: f64,
    lat: f64,
    alt: f64,               // ground elevation or (mobile cameras) altitude [m]
    online: bool,
    azimut: Option<f64>,    // last known camera direction [deg]
    max_fov: f64,           // [deg] horizontal field of view at min zoom (0 if unknown)
    last_update: EpochMillis,
}

impl CameraInfo {
    /// is the change from `self` to `new` relevant for clients that show catalog entries (moved, online or name changed)
    pub fn is_changed (&self, new: &CameraInfo)->bool {
        self.online != new.online || self.name != new.name || self.kind != new.kind ||
        (self.lon - new.lon).abs() > 0.0005 || (self.lat - new.lat).abs() > 0.0005 // ~50m
    }

    pub fn is_in (&self, bbox: &BoundingBox<f64>)->bool {
        self.lon >= bbox.west && self.lon <= bbox.east && self.lat >= bbox.south && self.lat <= bbox.north
    }
}

/// a catalog query of a client: cameras within an optional area and/or with a name or key matching an optional
/// (case insensitive) glob pattern such as "*ridge*". Clients without area use the pattern to look up cameras
/// from the whole catalog
#[derive(Debug,Clone,Default)]
pub struct CatalogQuery {
    pub bbox: Option<BoundingBox<f64>>,
    pub pattern: Option<globset::GlobMatcher>,
}

impl CatalogQuery {
    pub fn new (bbox: Option<BoundingBox<f64>>, pattern: Option<&str>)->Result<Self> {
        let pattern = match pattern.map( str::trim).filter( |p| !p.is_empty()) {
            Some(p) => Some( globset::GlobBuilder::new( p).case_insensitive( true).build()
                .map_err( |e| OdinLookoutError::ParseError( format!("invalid camera name pattern '{p}': {e}")))?
                .compile_matcher()),
            None => None
        };
        Ok( CatalogQuery{ bbox, pattern })
    }

    pub fn matches (&self, c: &CameraInfo)->bool {
        self.bbox.as_ref().map( |b| c.is_in( b)).unwrap_or(true) &&
        self.pattern.as_ref().map( |m| m.is_match( &c.name) || m.is_match( c.key.as_ref())).unwrap_or(true)
    }
}

impl JsonWritable for CameraInfo {
    fn write_json_to (&self, w: &mut JsonWriter) {
        w.write_object( |w| {
            w.write_field("key", self.key.as_ref());
            w.write_field("kind", self.kind.as_str());
            w.write_field("name", self.name.as_str());
            if let Some(provider) = &self.provider { w.write_field("provider", provider.as_str()); }
            w.write_f64_field("lon", self.lon, NumFormat::Fp5);
            w.write_f64_field("lat", self.lat, NumFormat::Fp5);
            w.write_f64_field("alt", self.alt, NumFormat::Fp0);
            w.write_field("online", self.online);
            if let Some(az) = self.azimut { w.write_f64_field("azimut", az, NumFormat::Fp1); }
            w.write_field("date", self.last_update.millis());
        })
    }
}

/// the state of a camera at a given time (`last_update`) as reported by its connector, with locally configured attributes
/// (see [`CameraAttrs`]) applied. Note that cameras can move, i.e. the position is part of the camera state
#[derive(Debug,Clone)]
#[public_struct]
struct Camera {
    key: Arc<str>,          // `<source>/<id>`
    source: Arc<str>,       // connector (e.g. "alert_west")
    id: Arc<str>,           // unique within source (not necessarily human readable)
    kind: CameraKind,
    name: String,           // human readable name (used for display)
    provider: Option<String>, // organization that operates the camera

    position: GeoPoint3,
    pos: Cartesian3,
    max_fov: Angle90,       // horizontal field of view at min zoom

    last_update: EpochMillis, // time of image/state
    online: bool,

    fov_dist: Length,       // display distance for field of view
    fov_angle: Angle90,     // current (zoom dependent) horizontal field of view

    azimut: Angle360,       // current camera direction
    tilt: Option<Angle90>,  // only reported by PTZ cameras
    zoom: Option<f64>,      // ditto, as magnification factor relative to max_fov (not the raw device value)

    image_url: Option<String>, // where the connector gets the image from (not sent to clients)
    image_name: Arc<str>,   // camera name used in image file names (see `overlay::canonical_image_name`)
    image: Option<String>,  // path of retrieved image relative to our cache dir (`<source>/<file>`)
    labels: bool,           // do we have a (YOLO) label file for the image (`<img-basename>.txt`)
    attributes: bool,       // do we have an attribute file for the image (`<img-basename>.yaml`)

    // local camera attributes (see CameraAttrs)
    height_above_ground: f64,
    tilt_offset: f64,
}

impl Camera {
    pub fn info (&self)->CameraInfo {
        CameraInfo {
            key: self.key.clone(), source: self.source.clone(), id: self.id.clone(), kind: self.kind,
            name: self.name.clone(), provider: self.provider.clone(),
            lon: self.position.longitude_degrees(), lat: self.position.latitude_degrees(), alt: self.position.altitude_meters(),
            online: self.online, azimut: Some( self.azimut.degrees()), max_fov: self.max_fov.degrees(), last_update: self.last_update
        }
    }

    /// apply locally configured attributes
    pub fn set_attrs (&mut self, attrs: &CameraAttrs) {
        self.height_above_ground = attrs.height_above_ground;
        self.tilt_offset = attrs.tilt_offset;
    }

    /// the time dependent (data) part of this camera state
    fn write_data_json_to (&self, w: &mut JsonWriter) {
        w.write_object(|w| {
            w.write_field("date", self.last_update.millis());
            w.write_f64_field("fovDist", self.fov_dist.get::<meter>(), NumFormat::Fp0);
            w.write_f64_field("fovAngle", self.fov_angle.degrees(), NumFormat::Fp2);
            w.write_f64_field("azimut", self.azimut.degrees(), NumFormat::Fp2);
            if let Some(tilt) = &self.tilt { w.write_f64_field("tilt", tilt.degrees(), NumFormat::Fp2); }
            if let Some(zoom) = self.zoom { w.write_f64_field("zoom", zoom, NumFormat::Fp1); }
            if let Some(image) = &self.image { w.write_field("image", image.as_str()); }
            if self.labels { w.write_field("labels", true); }
            if self.attributes { w.write_field("attributes", true); }
            if self.kind.is_mobile() { // position is part of the state
                w.write_json_field("position", &self.position);
            }
        })
    }

    /// write camera JSON with this as the latest state and `history` (oldest first, including self) as data entries.
    /// `configured` marks pre-subscribed cameras (clients persist unsubscriptions of those)
    pub fn write_json_with_history<'a> (&self, w: &mut JsonWriter, history: impl Iterator<Item=&'a Camera>, configured: bool) {
        w.write_object( |w| {
            self.write_static_fields( w);
            if configured { w.write_field("configured", true); }
            w.write_array_field("data", |w| {
                for c in history { c.write_data_json_to(w); }
            })
        })
    }

    fn write_static_fields (&self, w: &mut JsonWriter) {
        w.write_field("key", self.key.as_ref());
        w.write_field("source", self.source.as_ref());
        w.write_field("id", self.id.as_ref());
        w.write_field("kind", self.kind.as_str());
        w.write_field("name", self.name.as_str());
        if let Some(provider) = &self.provider { w.write_field("provider", provider.as_str()); }
        w.write_json_field("position", &self.position);
        w.write_json_field("pos", &self.pos);
        w.write_f64_field("maxFov", self.max_fov.degrees(), NumFormat::Fp2);
        w.write_f64_field("heightAboveGround", self.height_above_ground, NumFormat::Fp1);
        w.write_f64_field("tiltOffset", self.tilt_offset, NumFormat::Fp2);
        w.write_field("online", self.online);
    }

    /// the (bearing,pitch) \[deg\] of the view ray through a relative image position. `x` and `y` are in [-1,1] with
    /// (0,0) being the image center and y pointing up, `img_width` and `img_height` are the image dimensions (in pixels).
    /// Bearing is clockwise from true north, pitch is negative for downward rays and includes the configured
    /// `tilt_offset`. Returns `None` if the camera does not report its tilt.
    /// NOTE - this has to be consistent with `trackViewpoint()` and `computeViewRange()` in odin_lookout.js
    pub fn view_ray (&self, x: f64, y: f64, img_width: f64, img_height: f64)->Option<(f64,f64)> {
        let tilt = self.tilt?.degrees();
        let hfov = self.fov_angle.degrees().to_radians();
        let vfov = 2.0 * ((hfov/2.0).tan() * img_height / img_width).atan(); // assuming square pixels

        let bearing = (self.azimut.degrees() + (x * (hfov/2.0).tan()).atan().to_degrees() + 360.0) % 360.0;
        let pitch = tilt + self.tilt_offset + (y * (vfov/2.0).tan()).atan().to_degrees();
        Some( (bearing, pitch) )
    }

    /// the (hit,near,far) `RayQuery` triple for a relative image position (see [`Self::view_ray`]), with `pitch` and
    /// `pitch ± pitch_uncertainty` \[deg\]. The ray origin is `height_above_ground` above the DEM terrain at the camera
    /// position. Returns `None` if the camera does not report its tilt
    pub fn view_ray_queries (&self, x: f64, y: f64, img_width: f64, img_height: f64, max_dist: f64, pitch_uncertainty: f64,
                             curv_coeff: f64)->Option<(f64,f64,[RayQuery;3])> {
        let (bearing,pitch) = self.view_ray( x, y, img_width, img_height)?;
        let (lon, lat) = (self.position.longitude_degrees(), self.position.latitude_degrees());
        let query = |pitch| RayQuery { lon, lat, height: self.height_above_ground, above_ground: true, bearing, pitch, max_dist, curv_coeff };
        Some( (bearing, pitch, [ query(pitch), query(pitch - pitch_uncertainty), query(pitch + pitch_uncertainty) ]) )
    }

    /// compute the terrain locations of relative image positions `points` (see [`Self::view_ray`]) for images of the given
    /// size, including the `near` and `far` intersections for `pitch ± pitch_uncertainty` \[deg\]. All rays are computed in
    /// a single `DemSource` query. Returns an empty Vec if the camera does not report its tilt
    pub async fn locate_image_points (&self, dem: &DemSource, points: &[(f64,f64)], img_width: f64, img_height: f64,
                                      max_dist: f64, pitch_uncertainty: f64, curv_coeff: f64)->Result<Vec<ImagePointLocation>> {
        let mut rays: Vec<(f64,f64)> = Vec::with_capacity( points.len());
        let mut queries: Vec<RayQuery> = Vec::with_capacity( points.len() * 3);
        for (x,y) in points {
            let Some((bearing, pitch, qs)) = self.view_ray_queries( *x, *y, img_width, img_height, max_dist, pitch_uncertainty, curv_coeff) else {
                return Ok( Vec::new())
            };
            rays.push( (bearing,pitch));
            queries.extend( qs);
        }

        let mut hits = dem.ray_intersections( &queries).await?.into_iter();
        Ok( rays.into_iter().map( |(bearing,pitch)| {
            let (hit, near, far) = (hits.next().flatten(), hits.next().flatten(), hits.next().flatten());
            ImagePointLocation { bearing, pitch, hit, near, far }
        }).collect())
    }
}

/// camera update messages contain the same camera objects as subscription messages, but only the new state as data
impl JsonWritable for Camera {
    fn write_json_to (&self, w: &mut JsonWriter) {
        self.write_json_with_history( w, std::iter::once(self), false);
    }
}

/// the terrain location of an image point (see [`Camera::locate_image_points`]). Each of the intersections is `None`
/// if the respective ray does not hit the terrain within the max distance
#[derive(Debug,Clone)]
pub struct ImagePointLocation {
    pub bearing: f64,          // [deg] of view ray (clockwise from true north)
    pub pitch: f64,            // [deg] of view ray (including tilt_offset)
    pub hit: Option<RayHit>,   // terrain intersection for pitch
    pub near: Option<RayHit>,  // terrain intersection for pitch - pitch_uncertainty
    pub far: Option<RayHit>,   // terrain intersection for pitch + pitch_uncertainty
}

/// the store for the active (subscribed or configured) cameras. For each camera we keep a history of its last
/// `max_history` states
pub struct CameraStore {
    map: HashMap<Arc<str>,VecDeque<Camera>>,
    max_history: usize,
}

impl CameraStore {
    pub fn new (max_history: usize)->Self {
        CameraStore{ map: HashMap::new(), max_history: max_history.max(1) }
    }

    /// the latest state of camera `key`
    pub fn get (&self, key: &str)->Option<&Camera> { self.map.get( key).and_then( |h| h.back()) }

    pub fn history (&self, key: &str)->Option<&VecDeque<Camera>> { self.map.get( key) }

    pub fn len (&self)->usize { self.map.len() }

    pub fn contains (&self, key: &str)->bool { self.map.contains_key( key) }

    /// add a new camera state. Returns false if the state is not newer than the latest one we have
    pub fn update (&mut self, camera: Camera)->bool {
        let history = self.map.entry( camera.key.clone()).or_insert_with( || VecDeque::with_capacity( self.max_history));
        if let Some(last) = history.back() && last.last_update >= camera.last_update { return false }
        while history.len() >= self.max_history { history.pop_front(); }
        history.push_back( camera);
        true
    }

    pub fn remove (&mut self, key: &str) { self.map.remove( key); }

    /// update the annotation status of all stored camera states with the given `image` (`<source>/<file>`)
    pub fn set_annotation_status (&mut self, image: &str, labels: bool, attributes: bool) {
        for history in self.map.values_mut() {
            for c in history.iter_mut().filter( |c| c.image.as_deref() == Some(image)) {
                c.labels = labels;
                c.attributes = attributes;
            }
        }
    }

    /// write camera with its history (if we have one)
    pub fn write_camera_json (&self, key: &str, w: &mut JsonWriter, configured: bool)->bool {
        if let Some(history) = self.map.get( key) && let Some(latest) = history.back() {
            latest.write_json_with_history( w, history.iter(), configured);
            true
        } else {
            false
        }
    }
}

/* #endregion camera data model */

/* #region configuration **********************************************************************************************/

/// fallback for LookoutConfig.default_height_above_ground [m] if it is not set in the config file
fn default_height_above_ground()->f64 { 10.0 }
fn default_fov_dist()->f64 { 15000.0 }
fn default_max_history()->usize { 20 }
fn default_max_subscriptions()->usize { 50 }
fn default_max_catalog_items()->usize { 5000 }
fn default_source()->String { alert_west::ALERT_WEST.to_string() }

/// configured local attributes of a camera that are not (correctly) reported by its source. In config files this can be
/// either a plain key string (using defaults) or a `(key: "..", height_above_ground: 15.0, tilt_offset: -0.5)` struct with
/// optional fields. Keys are either `<source>/<id>` or plain ids (using the `default_source` of the config)
#[derive(Serialize,Debug,Clone)]
#[public_struct]
struct CameraConfig {
    key: String,
    height_above_ground: Option<f64>, // [m] camera height above ground (e.g. mast height), None: config default
    tilt_offset: f64,                 // [deg] correction that is added to the reported camera tilt
}

impl<'de> Deserialize<'de> for CameraConfig {
    fn deserialize<D: Deserializer<'de>> (deserializer: D)->std::result::Result<Self,D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Spec {
            Key(String),
            Config {
                key: String,
                #[serde(default)] height_above_ground: Option<f64>,
                #[serde(default)] tilt_offset: f64,
            }
        }

        Ok( match Spec::deserialize( deserializer)? {
            Spec::Key(key) => CameraConfig{ key, height_above_ground: None, tilt_offset: 0.0 },
            Spec::Config{key, height_above_ground, tilt_offset} => CameraConfig{ key, height_above_ground, tilt_offset }
        })
    }
}

/// the resolved (config defaults applied) local attributes of a camera
#[derive(Debug,Clone,PartialEq)]
#[public_struct]
struct CameraAttrs {
    height_above_ground: f64,
    tilt_offset: f64,
}

/// the configured data sources (each one has its own connector)
#[derive(Deserialize,Debug,Clone)]
pub enum SourceConfig {
    AlertWest(AlertWestConfig),
    AlertCa(AlertCaConfig),
}

impl SourceConfig {
    pub fn source_name (&self)->&'static str {
        match self {
            SourceConfig::AlertWest(_) => alert_west::ALERT_WEST,
            SourceConfig::AlertCa(_) => alert_ca::ALERT_CA,
        }
    }
}

#[derive(Deserialize,Debug)]
#[public_struct]
struct LookoutConfig {
    sources: Vec<SourceConfig>,

    /// pre-subscribed cameras - those are always retrieved and subscribed for each new connection
    #[serde(default)]
    cameras: Vec<CameraConfig>,

    /// local attributes for cameras that are not pre-subscribed
    #[serde(default)]
    camera_attrs: Vec<CameraConfig>,

    /// source for camera keys without explicit source
    #[serde(default="default_source")]
    default_source: String,

    #[serde(default="default_height_above_ground")]
    default_height_above_ground: f64, // [m] for cameras without configured height_above_ground

    #[serde(default="default_fov_dist")]
    fov_dist: f64, // [m] display distance of camera field of view

    #[serde(default="default_max_history")]
    max_history: usize, // number of camera states we keep per active camera

    #[serde(default="default_max_subscriptions")]
    max_subscriptions: usize, // per connection (subscriptions trigger image downloads)

    #[serde(default="default_max_catalog_items")]
    max_catalog_items: usize, // max number of catalog entries we send per query

    #[serde(default)]
    dem: Option<DemSource>, // DEM for server side viewpoint tracking and viewsheds

    #[serde(default)]
    viewshed: ViewshedConfig,
}

impl LookoutConfig {
    /// the full `<source>/<id>` key of a configured camera
    pub fn resolve_key (&self, key: &str)->Arc<str> {
        if key.contains('/') { Arc::from( key) } else { camera_key( &self.default_source, key) }
    }

    pub fn resolve_attrs (&self, cc: &CameraConfig)->CameraAttrs {
        CameraAttrs {
            height_above_ground: cc.height_above_ground.unwrap_or( self.default_height_above_ground),
            tilt_offset: cc.tilt_offset
        }
    }

    pub fn default_attrs (&self)->CameraAttrs {
        CameraAttrs { height_above_ground: self.default_height_above_ground, tilt_offset: 0.0 }
    }

    /// the resolved pre-subscribed cameras
    pub fn configured_cameras (&self)->HashMap<Arc<str>,CameraAttrs> {
        self.cameras.iter().map( |cc| (self.resolve_key( &cc.key), self.resolve_attrs( cc))).collect()
    }

    /// resolved attributes of all configured cameras (pre-subscribed and others)
    pub fn all_camera_attrs (&self)->HashMap<Arc<str>,CameraAttrs> {
        self.camera_attrs.iter().chain( self.cameras.iter())
            .map( |cc| (self.resolve_key( &cc.key), self.resolve_attrs( cc))).collect()
    }
}

/* #endregion configuration */

/* #region connectors *************************************************************************************************/

/// the ids (within a source) of the cameras for which a connector should retrieve images
pub type ActiveCameras = Arc<HashSet<Arc<str>>>;

/// the data source abstraction. Each connector reports (periodically) its catalog of available cameras and the states
/// of the active cameras (with retrieved images) by sending [`actor::SourceUpdate`] messages to the actor. Note that
/// connectors are used for dependency injection into the [`actor::LookoutActor`] and hence are created before we have
/// a respective [`ActorHandle`]
#[async_trait]
pub trait CameraConnector: Send + Sync {
    fn source (&self)->&str;

    /// start retrieval. `active` is updated by the actor whenever the set of active cameras of this source changes
    async fn start (&mut self, hself: ActorHandle<LookoutActorMsg>, active: watch::Receiver<ActiveCameras>)->Result<()>;

    fn terminate (&mut self);
}

/// create the connectors for all configured sources
pub fn create_connectors (config: &LookoutConfig)->Vec<Box<dyn CameraConnector>> {
    config.sources.iter().map( |sc| {
        match sc {
            SourceConfig::AlertWest(c) => Box::new( alert_west::AlertWestConnector::new( c.clone(), config.fov_dist)) as Box<dyn CameraConnector>,
            SourceConfig::AlertCa(c) => Box::new( alert_ca::AlertCaConnector::new( c.clone(), config.fov_dist)) as Box<dyn CameraConnector>,
        }
    }).collect()
}

/* #region shared connector functions ********************************************************************/

/// GET the bytes of `url`
pub async fn get_bytes (client: &Client, url: &str)->Result<Vec<u8>> {
    let response = client.get( url).send().await?;
    if !response.status().is_success() { return Err( op_failed!("request {url} failed: {}", response.status())) }
    Ok( response.bytes().await?.to_vec())
}

/// download the image of a camera into the cache dir and set its `image` field. Returns false if the download failed
pub async fn retrieve_image (client: &Client, camera: &mut Camera)->bool {
    let Some(url) = &camera.image_url else { return false };
    let dir = image_dir( &camera.source);
    if let Err(e) = ensure_writable_dir( &dir) { eprintln!("cannot write image dir {dir:?}: {e}"); return false }

    let fname = image_filename( camera);
    let path = dir.join( &fname);
    if !path.is_file() {
        match download_url( client, url, NO_HEADERS, &path).await {
            Ok(len) if len > 0 => {}
            Ok(_) => { let _ = std::fs::remove_file( &path); return false }
            Err(e) => { eprintln!("error retrieving image {url}: {e}"); let _ = std::fs::remove_file( &path); return false }
        }
    }
    (camera.labels, camera.attributes) = odin_common::label::annotation_status( &path); // in case the image was annotated before
    camera.image = Some( format!("{}/{}", odin_common::fs::sanitize_filename( &camera.source), fname));
    true
}

/// concurrently retrieve the images of a chunk of cameras (see [`retrieve_image`]). Returns the success flags
pub async fn retrieve_images (client: &Client, chunk: &mut [Camera])->Vec<bool> {
    let mut set = tokio::task::JoinSet::new();
    for (i, camera) in chunk.iter().enumerate() {
        let client = client.clone();
        let mut camera = camera.clone();
        set.spawn( async move { let ok = retrieve_image( &client, &mut camera).await; (i, ok, camera) });
    }
    let mut results = vec![false; chunk.len()];
    while let Some(res) = set.join_next().await {
        if let Ok((i, ok, camera)) = res {
            results[i] = ok;
            chunk[i] = camera;
        }
    }
    results
}

/* #endregion shared connector functions */

/// the cache dir for images of `source`
pub fn image_dir (source: &str)->PathBuf { pkg_cache_dir!().join( sanitize_filename( source)) }

/// image file name: `<camera>__<YYYY-mm-dd-HHMMSS>__<zoom>x__<azimut>deg.jpg` (relative to the [`image_dir`] of the source).
/// This is the same naming convention as used for normalized images (see [`overlay::canonical_image_name`])
pub fn image_filename (camera: &Camera)->String {
    let date = chrono::DateTime::<chrono::Utc>::from_timestamp_millis( camera.last_update.millis()).unwrap_or_default();
    let name = overlay::canonical_image_name( &camera.image_name, &date, camera.zoom.unwrap_or(1.0), camera.azimut.degrees());
    format!("{name}.jpg")
}

/* #endregion connectors */

/* #region client messages ********************************************************************************************/

pub fn ws_msg (msg_type: &'static str, json: &str)->String {
    ws_msg_from_json( LookoutService::mod_path(), msg_type, json)
}

/// error notification for a client request
pub fn error_msg (msg: &str)->String {
    let mut w = JsonWriter::with_capacity(128);
    w.write_object( |w| w.write_field("msg", msg));
    ws_msg( "error", w.as_str())
}

/* #endregion client messages */
