/*
 * Copyright © 2025, United States Government, as represented by the Administrator of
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

use std::{borrow::Cow, collections::{HashMap,VecDeque}, path::{Path,PathBuf}, io::{Read, Write}, sync::Arc, time::Duration};
use chrono::{DateTime,Utc};
use serde::{Serialize, Deserialize, Deserializer, de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor}};
use reqwest::{Client,Response};
use async_trait::async_trait;
use uom::si::{length::meter};
use uom::si::f64::Length;
use odin_build::{data_dir, pkg_cache_dir, pkg_data_dir, define_load_config, define_load_asset};
use odin_actor::prelude::*;
use odin_server::{spa::SpaService, ws_service::ws_msg_from_json};
use odin_common::{
    angle::{Angle360, Angle90}, cartesian3::Cartesian3, cartographic::Cartographic, collections::RingDeque,
    datetime::{utc_now, EpochMillis}, fs::{self, filename},
    geo::{GeoPoint, GeoPoint3, GeoPolygon}, json_writer::{JsonWritable, JsonWriter, NumFormat}, net::{download_url, NO_HEADERS}
};
use odin_macro::{define_struct, public_struct};
use odin_dem::{DemSource, RayHit, RayQuery};

pub use odin_lookout::overlay; // moved to odin_lookout (same image overlays)
pub mod errors;
use errors::op_failed;
pub type Result<T> = std::result::Result<T,errors::OdinAlertCaError>;

pub mod live_connector;

pub mod actor;
use actor::AlertCaActorMsg;

pub mod alertca_service;
use alertca_service::AlertCaService;

define_load_config!{}
define_load_asset!{}

/// our internal data model for (selected) AlertCalifornia cameras. Each `Camera` object represents the state of a camera
/// at a given time (`last_update`) as parsed from the AlertCalifornia `all_cameras` GeoJSON data. Note that cameras can
/// move, i.e. the position is part of the camera state
#[derive(Debug,Clone)]
#[public_struct]
struct Camera {
    id: Arc<String>,     // not human readable (shared between all states of the same camera)
    name: String,        // human readable name (used for display)

    position: GeoPoint3,
    pos: Cartesian3,
    max_fov: Angle90,    // horizontal field of view of the camera

    last_update: EpochMillis,

    fov_dist: Length,
    fov_angle: Angle90,

    azimut: Angle360,    // current camera direction (derived from fov_center for cameras that do not report azimut)
    tilt: Option<Angle90>,  // only reported by PTZ cameras
    zoom: Option<f64>,      // ditto

    image: Option<PathBuf>,

    // configured local camera attributes (see CameraConfig, CameraAttrs)
    height_above_ground: f64,
    tilt_offset: f64,
}

impl Camera {
    /// the time dependent (data) part of this camera state
    fn write_data_json_to (&self, w: &mut JsonWriter) {
        w.write_object(|w| {
            w.write_field("date", self.last_update.millis());
            w.write_f64_field("fovDist", self.fov_dist.get::<meter>(), NumFormat::Fp0);
            w.write_f64_field("fovAngle", self.fov_angle.degrees(), NumFormat::Fp2);
            w.write_f64_field("azimut", self.azimut.degrees(), NumFormat::Fp2);
            if let Some(tilt) = &self.tilt { w.write_f64_field("tilt", tilt.degrees(), NumFormat::Fp2); }
            if let Some(zoom) = self.zoom { w.write_f64_field("zoom", zoom, NumFormat::Fp1); }
            if let Some(path) = &self.image && let Some(fname) = filename( path) {
                w.write_field("image", fname); // we make sure it is valid utf8
            }
        })
    }

    /// write camera JSON with this as the latest state and `history` (oldest first, including self) as data entries
    fn write_json_with_history<'a> (&self, w: &mut JsonWriter, history: impl Iterator<Item=&'a Camera>) {
        w.write_object( |w| {
            w.write_field("id", self.id.as_str());
            w.write_field("name", self.name.as_str());
            w.write_json_field("position", &self.position);
            w.write_json_field("pos", &self.pos);
            w.write_f64_field("maxFov", self.max_fov.degrees(), NumFormat::Fp2);
            w.write_f64_field("heightAboveGround", self.height_above_ground, NumFormat::Fp1);
            w.write_f64_field("tiltOffset", self.tilt_offset, NumFormat::Fp2);
            w.write_array_field("data", |w| {
                for c in history { c.write_data_json_to(w); }
            })
        })
    }

    /// the (bearing,pitch) \[deg\] of the view ray through a relative image position. `x` and `y` are in [-1,1] with
    /// (0,0) being the image center and y pointing up, `img_width` and `img_height` are the image dimensions (in pixels).
    /// Bearing is clockwise from true north, pitch is negative for downward rays and includes the configured
    /// `tilt_offset`. Returns `None` if the camera does not report its tilt.
    /// NOTE - this has to be consistent with `trackViewpoint()` and `computeViewRange()` in odin_alertca.js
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
    /// position, which is more consistent than the reported camera altitude (that is not necessarily based on the same
    /// elevation data). Returns `None` if the camera does not report its tilt
    pub fn view_ray_queries (&self, x: f64, y: f64, img_width: f64, img_height: f64, max_dist: f64, pitch_uncertainty: f64,
                             curv_coeff: f64)->Option<(f64,f64,[RayQuery;3])> {
        let (bearing,pitch) = self.view_ray( x, y, img_width, img_height)?;
        let (lon, lat) = (self.position.longitude_degrees(), self.position.latitude_degrees());
        let query = |pitch| RayQuery { lon, lat, height: self.height_above_ground, above_ground: true, bearing, pitch, max_dist, curv_coeff };
        Some( (bearing, pitch, [ query(pitch), query(pitch - pitch_uncertainty), query(pitch + pitch_uncertainty) ]) )
    }

    /// compute the terrain locations of relative image positions `points` (see [`Self::view_ray`]) for images of the given
    /// size. Since distances are very sensitive to pitch errors at grazing angles we also return the `near` and `far`
    /// intersections for `pitch ± pitch_uncertainty` \[deg\]. All rays are computed in a single `DemSource` query, which
    /// is executed by the process that has the local DEM (i.e. this is a remote query for `DemSource::Server`).
    /// Returns an empty Vec if the camera does not report its tilt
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

    /// single point version of [`Self::locate_image_points`]. Returns `Ok(None)` if the camera does not report its tilt
    pub async fn locate_image_point (&self, dem: &DemSource, x: f64, y: f64, img_width: f64, img_height: f64,
                                     max_dist: f64, pitch_uncertainty: f64, curv_coeff: f64)->Result<Option<ImagePointLocation>> {
        let mut locs = self.locate_image_points( dem, &[(x,y)], img_width, img_height, max_dist, pitch_uncertainty, curv_coeff).await?;
        Ok( locs.pop())
    }
}

/// the terrain location of an image point (see [`Camera::locate_image_point`]). Each of the intersections is `None`
/// if the respective ray does not hit the terrain within the max distance
#[derive(Debug,Clone)]
pub struct ImagePointLocation {
    pub bearing: f64,          // [deg] of view ray (clockwise from true north)
    pub pitch: f64,            // [deg] of view ray (including tilt_offset)
    pub hit: Option<RayHit>,   // terrain intersection for pitch
    pub near: Option<RayHit>,  // terrain intersection for pitch - pitch_uncertainty
    pub far: Option<RayHit>,   // terrain intersection for pitch + pitch_uncertainty
}

/// camera update messages contain the same camera objects as snapshot messages, but only the new state as data
impl JsonWritable for Camera {
    fn write_json_to (&self, w: &mut JsonWriter) {
        self.write_json_with_history( w, std::iter::once(self));
    }
}

pub fn get_json_update_msg (updates: &Vec<Camera>)->String {
    let mut w = JsonWriter::with_capacity(8192);
    w.write_object( |w| {
        w.write_field("date", EpochMillis::now().millis());
        w.write_array_field("changes", |w| {
            for camera in updates {
                camera.write_json_to(w);
            }
        })
    });
    ws_msg_from_json( AlertCaService::mod_path(), "update", w.as_str())
}

/// the store for the (configured) cameras we have received. For each camera we keep a history of its last `max_history` states
pub struct CameraStore {
    map: HashMap<String,VecDeque<Camera>>,
    max_history: usize,
    last_update: EpochMillis
}

impl CameraStore {
    pub fn new (max_history: usize)->Self {
        CameraStore{ map: HashMap::new(), max_history: max_history.max(1), last_update: EpochMillis::new(0) }
    }

    /// the latest state of camera `id`
    pub fn get (&self, id: &str)->Option<&Camera> { self.map.get( id).and_then( |h| h.back()) }

    pub fn history (&self, id: &str)->Option<&VecDeque<Camera>> { self.map.get( id) }

    pub fn len (&self)->usize { self.map.len() }

    pub fn last_update (&self)->EpochMillis { self.last_update }

    /// add new camera states. This also adds cameras we did not have before
    pub fn update_all (&mut self, cameras: Vec<Camera>) {
        for camera in cameras.into_iter() {
            if camera.last_update > self.last_update {
                self.last_update = camera.last_update;
            }

            let history = self.map.entry( camera.id.to_string()).or_insert_with( || VecDeque::with_capacity( self.max_history));
            while history.len() >= self.max_history { history.pop_front(); }
            history.push_back( camera);
        }
    }

    pub fn get_json_snapshot_msg (&self)->String {
        let mut w = JsonWriter::with_capacity(8192);
        w.write_object( |w| {
            w.write_field("date", self.last_update.millis());
            w.write_array_field("cameras", |w| {
                for history in self.map.values() {
                    if let Some(latest) = history.back() {
                        latest.write_json_with_history( w, history.iter());
                    }
                }
            })
        });
        ws_msg_from_json( AlertCaService::mod_path(), "snapshot", w.as_str())
    }
}

/// fallback for AlertCaConfig.default_height_above_ground [m] if it is not set in the config file
const DEFAULT_HEIGHT_ABOVE_GROUND: f64 = 10.0;
fn default_height_above_ground()->f64 { DEFAULT_HEIGHT_ABOVE_GROUND }

/// configured local attributes of a camera that are not (correctly) reported by AlertCalifornia. In config files this
/// can be either a plain id string (using defaults) or a `(id: "..", height_above_ground: 15.0, tilt_offset: -0.5)`
/// struct with optional fields
#[derive(Serialize,Debug,Clone)]
#[public_struct]
struct CameraConfig {
    id: Arc<String>,                  // we use ids for 3 different data structures - share the ids to avoid duplicate allocation
    height_above_ground: Option<f64>, // [m] camera height above ground (e.g. mast height), None: config default
    tilt_offset: f64,                 // [deg] correction that is added to the reported camera tilt
}

/// the resolved (config defaults applied) local attributes of a camera
#[derive(Debug,Clone)]
#[public_struct]
struct CameraAttrs {
    id: Arc<String>,
    height_above_ground: f64,
    tilt_offset: f64,
}

impl<'de> Deserialize<'de> for CameraConfig {
    fn deserialize<D: Deserializer<'de>> (deserializer: D)->std::result::Result<Self,D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Spec {
            Id(String),
            Config {
                id: String,
                #[serde(default)] height_above_ground: Option<f64>,
                #[serde(default)] tilt_offset: f64,
            }
        }

        Ok( match Spec::deserialize( deserializer)? {
            Spec::Id(id) => CameraConfig{ id: Arc::new(id), height_above_ground: None, tilt_offset: 0.0 },
            Spec::Config{id, height_above_ground, tilt_offset} => CameraConfig{ id: Arc::new(id), height_above_ground, tilt_offset }
        })
    }
}

/// specification of which cameras to retrieve when
#[derive(Deserialize,Serialize,Debug)]
#[public_struct]
struct AlertCaConfig {
    cameras: Vec<CameraConfig>,
    #[serde(default="default_height_above_ground")]
    default_height_above_ground: f64, // [m] for cameras without configured height_above_ground
    base_url: String, // for all-camera / image retrieval
    update_interval: Duration, // data retrieval interval
    max_history: usize, // number of camera states we keep per camera
    #[serde(default)]
    dem: Option<DemSource>, // DEM for server side viewpoint tracking (terrain intersections of camera view rays)
}

impl AlertCaConfig {
    /// the resolved local attributes of a configured camera
    pub fn camera_attrs (&self, cc: &CameraConfig)->CameraAttrs {
        CameraAttrs {
            id: cc.id.clone(),
            height_above_ground: cc.height_above_ground.unwrap_or( self.default_height_above_ground),
            tilt_offset: cc.tilt_offset
        }
    }
}

#[async_trait]
pub trait AlertCaConnector {
    async fn start (&mut self, hself: ActorHandle<AlertCaActorMsg>)->Result<()>;
    fn terminate (&mut self);
}


/// filename for images: `<camera-id>_YYYY-MM-DD[THHMM[SS].jpg`
pub fn image_filepath (id: &str, last_update: EpochMillis)->PathBuf {
    let fname = format!("{}__{}.jpg", id, fs::epoch_millis_to_fname(last_update, fs::TimeResolution::Seconds));
    pkg_cache_dir!().join( fname)
}

pub fn all_cameras_filepath ()->PathBuf {
    pkg_cache_dir!().join( "all_cameras.json")
}

/// map from (configured) camera ids to resolved camera attributes (with shared id objects). This allows lookup without
/// allocation while parsing
pub fn camera_ids (config: &AlertCaConfig)->HashMap<String,CameraAttrs> {
    HashMap::from_iter( config.cameras.iter().map( |cc| (cc.id.to_string(), config.camera_attrs( cc))))
}

/* #region all_cameras GeoJSON parsing *********************************************************************************/

// The AlertCalifornia all_cameras GeoJSON FeatureCollection contains >1000 features but we only need a small subset of
// them. We therefore stream-parse the features with serde_json, deserializing each one into a lightweight (borrowing)
// RawFeature that only contains the properties we need (others are skipped) and only turn features with configured ids
// into Camera objects. Property order and additional properties are irrelevant

#[derive(Deserialize)]
struct RawGeometry {
    coordinates: Vec<f64>, // [lon, lat, height]
}

#[derive(Deserialize)]
struct RawProperties<'a> {
    #[serde(borrow)] id: Cow<'a,str>,
    #[serde(borrow)] name: Option<Cow<'a,str>>,
    fov_lft: Option<[f64;2]>,
    fov_rt: Option<[f64;2]>,
    fov_center: Option<[f64;2]>,
    fov: Option<f64>,
    az_current: Option<f64>,
    tilt_current: Option<f64>,
    zoom_current: Option<f64>,
    last_frame_ts: Option<i64>, // epoch seconds
}

#[derive(Deserialize)]
struct RawFeature<'a> {
    geometry: Option<RawGeometry>,
    #[serde(borrow)] properties: RawProperties<'a>,
}

/// parse the all_cameras GeoJSON `data` and return the cameras with ids from `ids` (see [camera_ids]).
/// Features without position or last_frame_ts are ignored
pub fn parse_cameras (data: &[u8], ids: &HashMap<String,CameraAttrs>)->Result<Vec<Camera>> {
    let mut cameras: Vec<Camera> = Vec::with_capacity( ids.len());
    let mut de = serde_json::Deserializer::from_slice( data);
    FeatureCollectionSeed{ ids, cameras: &mut cameras }.deserialize( &mut de)?;
    de.end()?;
    Ok(cameras)
}

struct FeatureCollectionSeed<'s> {
    ids: &'s HashMap<String,CameraAttrs>,
    cameras: &'s mut Vec<Camera>,
}

impl<'de,'s> DeserializeSeed<'de> for FeatureCollectionSeed<'s> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>> (self, deserializer: D)->std::result::Result<(),D::Error> {
        deserializer.deserialize_map( self)
    }
}

impl<'de,'s> Visitor<'de> for FeatureCollectionSeed<'s> {
    type Value = ();

    fn expecting (&self, f: &mut std::fmt::Formatter)->std::fmt::Result { f.write_str("GeoJSON FeatureCollection") }

    fn visit_map<A: MapAccess<'de>> (self, mut map: A)->std::result::Result<(),A::Error> {
        while let Some(key) = map.next_key::<Cow<'de,str>>()? {
            if key == "features" {
                map.next_value_seed( FeaturesSeed{ ids: self.ids, cameras: &mut *self.cameras })?;
            } else {
                map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }
}

struct FeaturesSeed<'s> {
    ids: &'s HashMap<String,CameraAttrs>,
    cameras: &'s mut Vec<Camera>,
}

impl<'de,'s> DeserializeSeed<'de> for FeaturesSeed<'s> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>> (self, deserializer: D)->std::result::Result<(),D::Error> {
        deserializer.deserialize_seq( self)
    }
}

impl<'de,'s> Visitor<'de> for FeaturesSeed<'s> {
    type Value = ();

    fn expecting (&self, f: &mut std::fmt::Formatter)->std::fmt::Result { f.write_str("array of GeoJSON Features") }

    fn visit_seq<A: SeqAccess<'de>> (self, mut seq: A)->std::result::Result<(),A::Error> {
        while let Some(feature) = seq.next_element::<RawFeature<'de>>()? {
            if let Some(cc) = self.ids.get( feature.properties.id.as_ref()) {
                if let Some(camera) = camera_from_feature( cc, feature) {
                    self.cameras.push( camera);
                }
            }
        }
        Ok(())
    }
}

fn camera_from_feature (cc: &CameraAttrs, feature: RawFeature)->Option<Camera> {
    let id = cc.id.clone();
    let coords = feature.geometry?.coordinates;
    if coords.len() < 2 { return None }
    let p = feature.properties;

    let (lon, lat) = (coords[0], coords[1]);
    let alt = if coords.len() > 2 { coords[2] } else { 0.0 };
    let position = GeoPoint3::from_lon_lat_degrees_alt_meters( lon, lat, alt);
    let pos = position.to_cartesian3();

    let last_update = EpochMillis::from_secs( p.last_frame_ts?);
    let name = p.name.map( |n| n.to_string()).unwrap_or_else( || id.to_string());
    let max_fov = Angle90::from_degrees( p.fov.unwrap_or(0.0));

    let p_center = Cartographic::from_degrees( lon, lat, 0.0);
    let (fov_dist, mut fov_angle) = match (p.fov_lft, p.fov_rt) {
        (Some(lft), Some(rt)) => compute_fov( &p_center, &Cartographic::from_degrees( lft[0], lft[1], 0.0), &Cartographic::from_degrees( rt[0], rt[1], 0.0)),
        _ => (Length::new::<meter>(0.0), Angle90::from_degrees(0.0))
    };
    // the reported (zoom dependent) horizontal fov is more precise than the one computed from the fov boundary points
    if let Some(fov) = p.fov && fov > 0.0 { fov_angle = Angle90::from_degrees( fov); }

    let azimut = if let Some(az) = p.az_current {
        Angle360::from_degrees( az)
    } else if let Some(c) = p.fov_center { // fixed (non-PTZ) camera
        Angle360::from_degrees( p_center.bearing_to( &Cartographic::from_degrees( c[0], c[1], 0.0)).to_degrees())
    } else {
        Angle360::from_degrees( 0.0)
    };
    let tilt = p.tilt_current.map( |t| Angle90::from_degrees(t));
    let zoom = p.zoom_current;

    Some( Camera{ id, name, position, pos, max_fov, last_update, fov_dist, fov_angle, azimut, tilt, zoom, image: None,
                  height_above_ground: cc.height_above_ground, tilt_offset: cc.tilt_offset } )
}

/// compute distance and angle of the field of view from the camera position and the left and right fov boundary points
fn compute_fov (p_center: &Cartographic, p_lft: &Cartographic, p_rt: &Cartographic) -> (Length,Angle90) {
    let a_lft = p_center.bearing_to( p_lft).to_degrees();
    let mut a_rt = p_center.bearing_to( p_rt).to_degrees();
    if a_rt < a_lft { a_rt += 360.0; }

    let fov_dist = Length::new::<meter>(p_center.distance_to( p_lft));
    let fov_angle = Angle90::from_degrees( a_rt - a_lft);
    (fov_dist, fov_angle)
}

/* #endregion all_cameras GeoJSON parsing */

/* #region file download functions *************************************************************************************/

pub async fn get_all_cameras (client: &Client, config: &AlertCaConfig, download_path: impl AsRef<Path>)->Result<u64> {
    let url = format!("{}/all_cameras-v3.json", config.base_url);
    Ok( download_url( client, &url, NO_HEADERS, download_path).await? )
}

pub async fn get_latest_camera_data (client: &Client, config: &AlertCaConfig)->Result<Vec<u8>> {
    let path = all_cameras_filepath();
    let len = get_all_cameras(client, config, &path).await?;
    if len <= 0 { return  Err( op_failed!("no camera data")) }

    Ok( fs::filepath_contents(&path)? )
}

pub async fn get_latest_image (client: &Client, config: &AlertCaConfig, camera_id: &str, download_path: impl AsRef<Path>)->Result<u64> {
    let url = format!("{}/{}/latest-frame.jpg", config.base_url, camera_id);
    Ok( download_url( client, &url, NO_HEADERS, download_path).await? )
}

/* #endregion file download functions */
