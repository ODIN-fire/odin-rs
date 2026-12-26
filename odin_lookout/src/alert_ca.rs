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

//! [ALERTCalifornia](https://alertcalifornia.org/) connector. ALERTCalifornia publishes a single GeoJSON file
//! (`all_cameras-v3.json`, ~700kB) with all its cameras, which includes position, name, sponsor, the current (zoom
//! dependent) horizontal field of view and - for most cameras - the current pan/tilt/zoom values of the latest frame.
//! The latest image of a camera is `<image_url>/<id>/latest-frame.jpg`.
//!
//! ALERTWest also includes the ALERTCalifornia cameras, i.e. this is mostly used as a backup source. Cameras of both
//! sources have different keys (`alert_ca/<id>` vs. `alert_west/<id>`) but use the same image names (derived from
//! the camera stream name, e.g. "axis-mtchual1" -> "mtchual1"), i.e. snapshots of both sources are consistent.
//!
//! Since the file contains both catalog and camera states we only poll this one file (each `update_interval`), the
//! catalog is sent to the actor every `catalog_interval`. Cameras that don't report pan/tilt can optionally (`ocr`)
//! get their values from the text overlay of their images (requires the `ocr` feature and models)

use std::{collections::HashMap, sync::Arc, time::{Duration,Instant}};
use reqwest::Client;
use serde::Deserialize;
use async_trait::async_trait;
use tokio::sync::watch;
use uom::si::{f64::Length, length::meter};

use odin_actor::prelude::*;
use odin_common::{
    angle::{Angle360, Angle90}, cartographic::Cartographic, datetime::{EpochMillis, deserialize_duration}, geo::GeoPoint3
};
use crate::{
    actor::{LookoutActorMsg, SourceUpdate}, errors::Result,
    camera_key, get_bytes, retrieve_images, overlay::overlay_camera_name,
    ActiveCameras, Camera, CameraConnector, CameraInfo, CameraKind
};

pub const ALERT_CA: &str = "alert_ca";

const CAMERAS_URL: &str = "https://cameras.alertcalifornia.org/public-camera-data/all_cameras-v3.json";
const IMAGE_URL: &str = "https://cameras.alertcalifornia.org/public-camera-data";

/// min time between camera file downloads (we also poll when the set of active cameras changes)
const MIN_FETCH_INTERVAL: Duration = Duration::from_secs(15);

fn default_cameras_url()->String { CAMERAS_URL.to_string() }
fn default_image_url()->String { IMAGE_URL.to_string() }
fn default_update_interval()->Duration { Duration::from_secs(60) }
fn default_catalog_interval()->Duration { Duration::from_secs(600) }
fn default_offline_age()->Duration { Duration::from_secs(3600) }
fn default_max_jobs()->usize { 4 }

#[derive(Deserialize,Debug,Clone)]
pub struct AlertCaConfig {
    #[serde(default="default_cameras_url")]
    pub cameras_url: String,  // all cameras with their current states (all_cameras-v3.json)

    #[serde(default="default_image_url")]
    pub image_url: String,    // base URL for camera images (`<image_url>/<id>/latest-frame.jpg`)

    #[serde(default="default_update_interval", deserialize_with="deserialize_duration")]
    pub update_interval: Duration, // camera state polling interval

    #[serde(default="default_catalog_interval", deserialize_with="deserialize_duration")]
    pub catalog_interval: Duration, // interval in which we report the catalog to the actor

    #[serde(default="default_offline_age", deserialize_with="deserialize_duration")]
    pub offline_age: Duration, // cameras with frames older than this (relative to the newest frame) are offline

    #[serde(default="default_max_jobs")]
    pub max_jobs: usize, // max concurrent image downloads

    #[serde(default)]
    pub ocr: bool, // read pan/tilt/zoom from image overlays of cameras that don't report them (requires `ocr` feature)
}

impl Default for AlertCaConfig {
    fn default()->Self {
        AlertCaConfig {
            cameras_url: default_cameras_url(), image_url: default_image_url(), update_interval: default_update_interval(),
            catalog_interval: default_catalog_interval(), offline_age: default_offline_age(), max_jobs: default_max_jobs(),
            ocr: false
        }
    }
}

/* #region raw data parsing *******************************************************************************************/

#[derive(Deserialize,Debug)]
struct RawCollection { features: Vec<RawFeature> }

#[derive(Deserialize,Debug)]
struct RawFeature { geometry: Option<RawGeometry>, properties: RawProperties }

#[derive(Deserialize,Debug)]
struct RawGeometry { coordinates: Vec<f64> } // [lon, lat, height]

#[derive(Deserialize,Debug)]
struct RawProperties {
    id: String,
    name: Option<String>,
    #[serde(default)] stream_ids: Vec<String>,
    fov_lft: Option<[f64;2]>,
    fov_rt: Option<[f64;2]>,
    fov_center: Option<[f64;2]>,
    fov: Option<f64>,
    #[serde(rename="ProdNbr")] prod_nbr: Option<String>,
    az_current: Option<f64>,
    tilt_current: Option<f64>,
    zoom_current: Option<f64>,
    sponsor: Option<String>,
    last_frame_ts: Option<i64>, // epoch seconds (0 if there is no frame)
}

/// a parsed ALERTCalifornia camera entry
#[derive(Debug,Clone)]
pub struct AlertCaCamera {
    pub id: Arc<str>,
    pub name: String,
    pub stream: Option<String>,   // first stream id (e.g. "axis-mtchual1"), used for image names
    pub model: Option<String>,    // camera product number (e.g. "Q6075-E")
    pub sponsor: Option<String>,
    pub lon: f64,
    pub lat: f64,
    pub alt: f64,
    pub fov: Option<f64>,         // [deg] current horizontal field of view (reported or computed from fov_lft/fov_rt)
    pub fov_center: Option<[f64;2]>,
    pub pan: Option<f64>,         // [deg] reported azimuth of the latest frame
    pub tilt: Option<f64>,        // [deg]
    pub raw_zoom: Option<f64>,    // device specific raw zoom (e.g. 1..9999 for Axis cameras), not used for display
    pub last_frame: Option<EpochMillis>,
}

/// parse the `all_cameras` GeoJSON. Features without (valid) position are ignored
pub fn parse_cameras (data: &[u8])->Result<Vec<AlertCaCamera>> {
    let raw: RawCollection = serde_json::from_slice( data)?;
    Ok( raw.features.into_iter().filter_map( |f| {
        let coords = f.geometry?.coordinates;
        if coords.len() < 2 { return None }
        let p = f.properties;
        let (lon, lat) = (coords[0], coords[1]);

        let fov = p.fov.filter( |fov| *fov > 0.0).or_else( || {
            let (lft, rt) = (p.fov_lft?, p.fov_rt?);
            let center = Cartographic::from_degrees( lon, lat, 0.0);
            let a_lft = center.bearing_to( &Cartographic::from_degrees( lft[0], lft[1], 0.0)).to_degrees();
            let mut a_rt = center.bearing_to( &Cartographic::from_degrees( rt[0], rt[1], 0.0)).to_degrees();
            if a_rt < a_lft { a_rt += 360.0; }
            Some( a_rt - a_lft).filter( |fov| *fov > 0.0)
        });

        Some( AlertCaCamera {
            name: p.name.unwrap_or_else( || p.id.clone()),
            id: Arc::from( p.id),
            stream: p.stream_ids.into_iter().next(),
            model: p.prod_nbr, sponsor: p.sponsor,
            lon, lat, alt: coords.get(2).copied().unwrap_or(0.0),
            fov, fov_center: p.fov_center,
            pan: p.az_current, tilt: p.tilt_current, raw_zoom: p.zoom_current,
            last_frame: p.last_frame_ts.filter( |t| *t > 0).map( EpochMillis::from_secs), // 0: no frame yet
        })
    }).collect())
}

/* #endregion raw data parsing */

/* #region camera data ************************************************************************************************/

/// the current ALERTCalifornia data
pub struct AlertCaData {
    pub config: AlertCaConfig,
    pub fov_dist: f64,
    pub cameras: HashMap<Arc<str>,AlertCaCamera>,
    pub max_fovs: HashMap<String,f64>, // per camera model: max observed fov (i.e. at min zoom)
    pub newest_frame: EpochMillis,     // reference time for online status
}

impl AlertCaData {
    pub fn new (config: AlertCaConfig, fov_dist: f64)->Self {
        AlertCaData { config, fov_dist, cameras: HashMap::new(), max_fovs: HashMap::new(), newest_frame: EpochMillis::new(0) }
    }

    pub fn set_cameras (&mut self, cameras: Vec<AlertCaCamera>) {
        self.max_fovs.clear();
        self.newest_frame = EpochMillis::new(0);
        for c in &cameras {
            if let (Some(model), Some(fov)) = (&c.model, c.fov) {
                let max = self.max_fovs.entry( model.clone()).or_insert( fov);
                if fov > *max { *max = fov; }
            }
            if let Some(t) = c.last_frame && t > self.newest_frame { self.newest_frame = t; }
        }
        self.cameras = cameras.into_iter().map( |c| (c.id.clone(), c)).collect();
    }

    /// the fov of `c` at min zoom (max fov of its camera model, or its own fov if the model is unknown)
    pub fn max_fov (&self, c: &AlertCaCamera)->f64 {
        let fov = c.fov.unwrap_or(0.0);
        c.model.as_ref().and_then( |m| self.max_fovs.get( m)).copied().unwrap_or(fov).max( fov)
    }

    /// the magnification `tan(max_fov/2)/tan(fov/2)` of `c` (this is what we report as zoom)
    pub fn magnification (&self, c: &AlertCaCamera)->Option<f64> {
        let fov = c.fov?;
        let t = (fov.to_radians() / 2.0).tan();
        if t > 0.0 { Some( ((self.max_fov( c).to_radians() / 2.0).tan() / t).max(1.0)) } else { None }
    }

    /// a camera is online if its latest frame is not older than `offline_age` (relative to the newest frame of all
    /// cameras, i.e. this does not depend on the local clock)
    pub fn is_online (&self, c: &AlertCaCamera)->bool {
        c.last_frame.map( |t| (self.newest_frame.millis() - t.millis()) as u128 <= self.config.offline_age.as_millis()).unwrap_or(false)
    }

    /// the camera direction: reported pan, or (if not reported) the bearing of the fov center
    pub fn azimut (&self, c: &AlertCaCamera)->f64 {
        c.pan.or_else( || {
            let fc = c.fov_center?;
            let center = Cartographic::from_degrees( c.lon, c.lat, 0.0);
            Some( center.bearing_to( &Cartographic::from_degrees( fc[0], fc[1], 0.0)).to_degrees())
        }).map( |a| a.rem_euclid( 360.0)).unwrap_or(0.0)
    }

    fn image_name (c: &AlertCaCamera)->Arc<str> {
        Arc::from( overlay_camera_name( c.stream.as_deref().unwrap_or( c.id.as_ref())))
    }

    pub fn infos (&self)->Vec<CameraInfo> {
        self.cameras.values().map( |c| CameraInfo {
            key: camera_key( ALERT_CA, &c.id), source: Arc::from( ALERT_CA), id: c.id.clone(), kind: CameraKind::Ptz,
            name: c.name.clone(), provider: c.sponsor.clone(), lon: c.lon, lat: c.lat, alt: c.alt,
            online: self.is_online( c), azimut: Some( self.azimut( c)), max_fov: self.max_fov( c),
            last_update: c.last_frame.unwrap_or( EpochMillis::new(0)),
        }).collect()
    }

    /// the current state of camera `id` (without image). None if unknown or without frame
    pub fn camera (&self, id: &str)->Option<Camera> {
        let c = self.cameras.get( id)?;
        let last_update = c.last_frame?;
        let position = GeoPoint3::from_lon_lat_degrees_alt_meters( c.lon, c.lat, c.alt);
        let mut pos = position.to_cartesian3();
        pos.round_to_decimals(0);

        Some( Camera {
            key: camera_key( ALERT_CA, &c.id), source: Arc::from( ALERT_CA), id: c.id.clone(), kind: CameraKind::Ptz,
            name: c.name.clone(), provider: c.sponsor.clone(),
            position, pos, max_fov: Angle90::from_degrees( self.max_fov( c)),
            last_update, online: self.is_online( c),
            fov_dist: Length::new::<meter>( self.fov_dist), fov_angle: Angle90::from_degrees( c.fov.unwrap_or(0.0)),
            azimut: Angle360::from_degrees( self.azimut( c)),
            tilt: c.tilt.map( Angle90::from_degrees),
            zoom: self.magnification( c),
            image_url: Some( format!("{}/{}/latest-frame.jpg", self.config.image_url, c.id)),
            image_name: Self::image_name( c), image: None,
            labels: false, attributes: false,
            height_above_ground: 0.0, tilt_offset: 0.0, // set by actor
        })
    }

    /// does camera `id` report its pan/tilt values (otherwise they can only be obtained from image overlays)
    pub fn has_ptz_values (&self, id: &str)->bool {
        self.cameras.get( id).map( |c| c.pan.is_some() && c.tilt.is_some()).unwrap_or(false)
    }
}

/* #endregion camera data */

/* #region connector **************************************************************************************************/

/// the http based ALERTCalifornia connector
pub struct AlertCaConnector {
    config: AlertCaConfig,
    fov_dist: f64,
    task: Option<AbortHandle>,
}

impl AlertCaConnector {
    pub fn new (config: AlertCaConfig, fov_dist: f64)->Self {
        AlertCaConnector { config, fov_dist, task: None }
    }
}

#[async_trait]
impl CameraConnector for AlertCaConnector {
    fn source (&self)->&str { ALERT_CA }

    async fn start (&mut self, hself: ActorHandle<LookoutActorMsg>, active: watch::Receiver<ActiveCameras>)->Result<()> {
        if self.task.is_none() {
            let data = AlertCaData::new( self.config.clone(), self.fov_dist);
            let jh = spawn( "alertca-connector", run_connector( data, hself, active))?;
            self.task = Some( jh.abort_handle());
        }
        Ok(())
    }

    fn terminate (&mut self) {
        if let Some(ah) = self.task.take() { ah.abort(); }
    }
}

async fn run_connector (mut data: AlertCaData, hself: ActorHandle<LookoutActorMsg>, mut active: watch::Receiver<ActiveCameras>) {
    const RETRY_INTERVAL: Duration = Duration::from_secs(30);

    let client = Client::new();
    let config = data.config.clone();
    let ocr = ocr::create_engine( &config);
    let mut last_fetch: Option<Instant> = None;
    let mut last_catalog: Option<Instant> = None;
    let mut last_images: HashMap<Arc<str>,EpochMillis> = HashMap::new(); // latest retrieved image per active camera

    loop {
        let active_ids: ActiveCameras = active.borrow_and_update().clone();
        last_images.retain( |id,_| active_ids.contains( id)); // re-activated cameras get their latest image again
        let mut failed = false;

        //--- camera states (also the catalog)
        if last_fetch.map( |t| t.elapsed() >= MIN_FETCH_INTERVAL).unwrap_or(true) {
            match get_bytes( &client, &config.cameras_url).await.and_then( |bytes| parse_cameras( &bytes)) {
                Ok(cameras) => { data.set_cameras( cameras); last_fetch = Some( Instant::now()); }
                Err(e) => { eprintln!("error retrieving ALERTCalifornia cameras: {e}"); failed = true; }
            }
        }
        let catalog_updated = !data.cameras.is_empty() && last_catalog.map( |t| t.elapsed() >= config.catalog_interval).unwrap_or(true);
        if catalog_updated { last_catalog = Some( Instant::now()); }

        //--- images of active cameras
        let mut changed: Vec<Camera> = active_ids.iter()
            .filter_map( |id| data.camera( id))
            .filter( |c| c.last_update > last_images.get( &c.id).copied().unwrap_or( EpochMillis::new(0)))
            .collect();

        let mut updates: Vec<Camera> = Vec::with_capacity( changed.len());
        for chunk in changed.chunks_mut( config.max_jobs.max(1)) {
            let results = retrieve_images( &client, chunk).await;
            for (camera, ok) in chunk.iter_mut().zip( results) {
                if ok {
                    last_images.insert( camera.id.clone(), camera.last_update);
                    if let Some(engine) = &ocr && !data.has_ptz_values( &camera.id) {
                        ocr::update_from_overlay( engine, camera).await;
                    }
                    updates.push( camera.clone());
                }
            }
        }

        if catalog_updated || !updates.is_empty() {
            let catalog = if catalog_updated { Some( data.infos()) } else { None };
            if hself.send_msg( SourceUpdate{ source: Arc::from( ALERT_CA), catalog, updates }).await.is_err() {
                return // actor is gone
            }
        }

        // wait for next poll or change of active cameras (new subscriptions should get images asap)
        let interval = if failed { RETRY_INTERVAL.min( config.update_interval) } else { config.update_interval };
        tokio::select! {
            _ = tokio::time::sleep( interval) => {}
            res = active.changed() => { if res.is_err() { return } }
        }
    }
}

/// optional image overlay OCR for cameras that don't report pan/tilt/zoom
#[cfg(feature="ocr")]
mod ocr {
    use std::sync::Arc;
    use odin_common::{angle::{Angle360, Angle90}, report_config_error};
    use odin_image::ocr::{OcrEngine, create_default_ocr_engine};
    use crate::{image_dir, image_filename, overlay::read_image_overlay, Camera};
    use super::AlertCaConfig;

    pub fn create_engine (config: &AlertCaConfig)->Option<Arc<OcrEngine>> {
        if !config.ocr { return None }
        match create_default_ocr_engine() {
            Ok(engine) => Some( Arc::new( engine)),
            Err(e) => { report_config_error( format!("ALERTCalifornia ocr disabled, no OCR engine: {e}")); None }
        }
    }

    /// read azimuth, tilt and zoom from the overlay of the retrieved camera image and rename the image accordingly
    /// (image names include zoom and azimuth). OCR is CPU intensive, i.e. this runs in a blocking task
    pub async fn update_from_overlay (engine: &Arc<OcrEngine>, camera: &mut Camera) {
        let Some(image) = camera.image.clone() else { return };
        let dir = image_dir( &camera.source);
        let Some(fname) = image.rsplit('/').next().map( |s| s.to_string()) else { return };
        let path = dir.join( &fname);

        let ocr = engine.clone();
        let p = path.clone();
        let overlay = match tokio::task::spawn_blocking( move || read_image_overlay( &ocr, &p)).await {
            Ok(Ok(overlay)) => overlay,
            Ok(Err(e)) => { eprintln!("failed to read overlay of {path:?}: {e}"); return }
            Err(e) => { eprintln!("overlay task failed: {e}"); return }
        };

        camera.azimut = Angle360::from_degrees( overlay.azimut);
        camera.tilt = Some( Angle90::from_degrees( overlay.tilt));
        if overlay.zoom >= 1.0 {
            camera.zoom = Some( overlay.zoom);
            let t = (camera.max_fov.degrees().to_radians() / 2.0).tan();
            if t > 0.0 { camera.fov_angle = Angle90::from_degrees( 2.0 * (t / overlay.zoom).atan().to_degrees()); }
        }

        let new_fname = image_filename( camera);
        if new_fname != fname {
            let new_path = dir.join( &new_fname);
            if !new_path.is_file() && let Err(e) = std::fs::rename( &path, &new_path) {
                eprintln!("failed to rename {path:?}: {e}");
                return
            }
            if new_path.is_file() {
                let _ = std::fs::remove_file( &path); // if the new one already existed
                (camera.labels, camera.attributes) = odin_common::label::annotation_status( &new_path);
                camera.image = Some( format!("{}/{}", odin_common::fs::sanitize_filename( &camera.source), new_fname));
            }
        }
    }
}

#[cfg(not(feature="ocr"))]
mod ocr {
    use odin_common::report_config_error;
    use crate::Camera;
    use super::AlertCaConfig;

    pub struct OcrEngine;

    pub fn create_engine (config: &AlertCaConfig)->Option<std::sync::Arc<OcrEngine>> {
        if config.ocr { report_config_error( "ALERTCalifornia ocr disabled (odin_lookout built without 'ocr' feature)"); }
        None
    }

    pub async fn update_from_overlay (_engine: &std::sync::Arc<OcrEngine>, _camera: &mut Camera) {}
}

/* #endregion connector */
