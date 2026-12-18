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

//! [ALERTWest](https://www.alertwest.org/) connector. ALERTWest provides two public REST endpoints for camera states:
//!
//! - `firecams/v0/cameras` (~170kB gzipped): PTZ cameras only, with pan/tilt/zoom of the latest image and its URL,
//!   but without field of view
//! - `getCameraDataByLoc` (~700kB gzipped): all (PTZ and static) cameras with locations, provider, offline status,
//!   the latest image filename and the current (zoom dependent) horizontal field of view
//!
//! We poll the small endpoint frequently (`update_interval`) for PTZ states and the large one infrequently
//! (`catalog_interval`) for the camera catalog, static camera images (more frequently if static cameras are active) and
//! the calibration of PTZ fields of view. The FOV of PTZ cameras is computed from their zoom value - for each camera
//! model the magnification `tan(fov_max/2)/tan(fov/2)` is (close to) linear in zoom, i.e. we fit
//! `fov(zoom) = 2·atan( tan(fov_max/2) / (1 + k·zoom))` per camera type from the catalog data

use std::{collections::HashMap, sync::Arc, time::{Duration,Instant}};
use chrono::{DateTime, Datelike, TimeZone, Utc};
use reqwest::Client;
use serde::{Deserialize, Deserializer};
use async_trait::async_trait;
use tokio::sync::watch;
use uom::si::{f64::Length, length::meter};

use odin_actor::prelude::*;
use odin_common::{
    angle::{Angle360, Angle90}, datetime::{EpochMillis, deserialize_duration}, fs::ensure_writable_dir,
    geo::GeoPoint3, net::{download_url, NO_HEADERS}
};
use crate::{
    actor::{LookoutActorMsg, SourceUpdate}, errors::{op_failed, Result},
    camera_key, image_dir, image_filename, overlay::overlay_camera_name,
    ActiveCameras, Camera, CameraConnector, CameraInfo, CameraKind
};

pub const ALERT_WEST: &str = "alert_west";

const CAMERAS_URL: &str = "https://api.cdn.prod.alertwest.com/api/firecams/v0/cameras";
const CATALOG_URL: &str = "https://api.cdn.prod.alertwest.com/api/getCameraDataByLoc";
const IMAGE_URL: &str = "https://img.cdn.prod.alertwest.com/data/img";

fn default_cameras_url()->String { CAMERAS_URL.to_string() }
fn default_catalog_url()->String { CATALOG_URL.to_string() }
fn default_image_url()->String { IMAGE_URL.to_string() }
fn default_update_interval()->Duration { Duration::from_secs(30) }
fn default_catalog_interval()->Duration { Duration::from_secs(600) }
fn default_static_update_interval()->Duration { Duration::from_secs(120) }
fn default_true()->bool { true }
fn default_max_jobs()->usize { 4 }

#[derive(Deserialize,Debug,Clone)]
pub struct AlertWestConfig {
    #[serde(default="default_cameras_url")]
    pub cameras_url: String,  // PTZ camera states (firecams/v0/cameras)

    #[serde(default="default_catalog_url")]
    pub catalog_url: String,  // all cameras (getCameraDataByLoc)

    #[serde(default="default_image_url")]
    pub image_url: String,    // base URL for static camera images

    #[serde(default="default_update_interval", deserialize_with="deserialize_duration")]
    pub update_interval: Duration, // PTZ state polling interval

    #[serde(default="default_catalog_interval", deserialize_with="deserialize_duration")]
    pub catalog_interval: Duration, // catalog polling interval

    #[serde(default="default_static_update_interval", deserialize_with="deserialize_duration")]
    pub static_update_interval: Duration, // catalog polling interval if static cameras are active

    #[serde(default="default_true")]
    pub include_static: bool, // include static (non-PTZ) cameras in catalog

    #[serde(default="default_max_jobs")]
    pub max_jobs: usize, // max concurrent image downloads
}

impl Default for AlertWestConfig {
    fn default()->Self {
        AlertWestConfig {
            cameras_url: default_cameras_url(), catalog_url: default_catalog_url(), image_url: default_image_url(),
            update_interval: default_update_interval(), catalog_interval: default_catalog_interval(),
            static_update_interval: default_static_update_interval(), include_static: true, max_jobs: default_max_jobs()
        }
    }
}

/* #region raw data parsing *******************************************************************************************/

/// AlertWest uses strings for most numbers but sometimes (for the same field) numbers, empty strings or null
fn de_num<'de,D: Deserializer<'de>> (d: D)->std::result::Result<Option<f64>,D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum NumOrStr<'a> { N(f64), #[serde(borrow)] S(std::borrow::Cow<'a,str>), Null(()) }

    Ok( match Option::<NumOrStr>::deserialize(d)? {
        Some(NumOrStr::N(n)) => Some(n),
        Some(NumOrStr::S(s)) => s.trim().parse::<f64>().ok(),
        _ => None
    })
}

/// `firecams/v0/cameras` entry
#[derive(Deserialize,Debug)]
pub struct RawPtzCamera {
    pub name: String,   // hostname (e.g. "Axis-MtChaul")
    pub source: String, // camera name (e.g. "Mt_Chual")
    pub site: RawSite,
    pub image: RawImage,
    pub position: RawPosition,
}

#[derive(Deserialize,Debug)]
pub struct RawSite {
    pub id: String, // this is the camera id
    #[serde(default,deserialize_with="de_num")] pub latitude: Option<f64>,
    #[serde(default,deserialize_with="de_num")] pub longitude: Option<f64>,
    #[serde(default,deserialize_with="de_num")] pub altitude: Option<f64>,
}

#[derive(Deserialize,Debug)]
pub struct RawImage {
    pub time: Option<DateTime<Utc>>,
    pub url: Option<String>,
}

#[derive(Deserialize,Debug)]
pub struct RawPosition {
    #[serde(default,deserialize_with="de_num")] pub pan: Option<f64>,
    #[serde(default,deserialize_with="de_num")] pub tilt: Option<f64>,
    #[serde(default,deserialize_with="de_num")] pub zoom: Option<f64>,
}

pub fn parse_ptz_cameras (data: &[u8])->Result<Vec<RawPtzCamera>> {
    Ok( serde_json::from_slice( data)? )
}

#[derive(Deserialize)]
struct RawCatalog { data: RawCatalogData }

#[derive(Deserialize)]
struct RawCatalogData { locs: RawPart<RawLoc>, cams: RawPart<RawCatalogCam> }

#[derive(Deserialize)]
struct RawPart<T> { data: Vec<T> }

#[derive(Deserialize)]
struct RawLoc {
    id: i64,
    #[serde(default,deserialize_with="de_num")] lat: Option<f64>,
    #[serde(default,deserialize_with="de_num")] lon: Option<f64>,
    #[serde(default,deserialize_with="de_num")] el: Option<f64>,
}

#[derive(Deserialize)]
struct RawCatalogCam {
    id: String,
    lid: i64,
    #[serde(default)] ptz: i64,
    #[serde(default)] pv: i64,
    #[serde(default)] off: i64,
    #[serde(default,deserialize_with="de_num")] p: Option<f64>,
    #[serde(default,deserialize_with="de_num")] t: Option<f64>,
    #[serde(default,deserialize_with="de_num")] z: Option<f64>,
    #[serde(default,deserialize_with="de_num")] fov: Option<f64>,
    cn: String,
    #[serde(default)] img: String,
    #[serde(default)] typ: String,
    #[serde(default)] pr: Option<String>,
}

/// a (non-private) camera of the `getCameraDataByLoc` catalog, joined with its location
#[derive(Debug,Clone)]
pub struct CatalogCamera {
    pub id: Arc<str>,
    pub is_ptz: bool,
    pub online: bool,
    pub name: String,      // human readable (underscores replaced)
    pub provider: Option<String>,
    pub typ: String,       // camera type (used for FOV calibration)
    pub lon: f64,
    pub lat: f64,
    pub el: f64,           // ground elevation [m]
    pub pan: f64,
    pub tilt: Option<f64>,
    pub zoom: Option<f64>,
    pub fov: f64,          // current horizontal FOV [deg], 0 if unknown
    pub img: Option<String>, // latest image filename
}

impl CatalogCamera {
    /// epoch seconds of the image, which are embedded in the image filename (`<name>_<epoch-secs>_<n>[_s].jpg`)
    pub fn image_time (&self)->Option<EpochMillis> {
        let img = self.img.as_ref()?;
        img.rsplit('_').find( |s| s.len() == 10 && s.bytes().all( |b| b.is_ascii_digit()))
            .and_then( |s| s.parse::<i64>().ok()).map( EpochMillis::from_secs)
    }

    /// AlertWest image URLs are `<base>/<cid>/<yyyy>/<mm>/<dd>/<img>`
    pub fn image_url (&self, base_url: &str)->Option<String> {
        let img = self.img.as_ref()?;
        let date = Utc.timestamp_millis_opt( self.image_time()?.millis()).single()?;
        Some( format!("{}/{}/{:04}/{:02}/{:02}/{}", base_url, self.id, date.year(), date.month(), date.day(), img))
    }
}

/// parse the `getCameraDataByLoc` response into a map of (non-private) cameras with location
pub fn parse_catalog (data: &[u8])->Result<HashMap<Arc<str>,CatalogCamera>> {
    let raw: RawCatalog = serde_json::from_slice( data)?;
    let locs: HashMap<i64,RawLoc> = raw.data.locs.data.into_iter().map( |l| (l.id, l)).collect();

    let mut map = HashMap::with_capacity( raw.data.cams.data.len());
    for c in raw.data.cams.data.into_iter() {
        if c.pv != 0 { continue } // private camera
        let Some(loc) = locs.get( &c.lid) else { continue };
        let (Some(lon), Some(lat)) = (loc.lon, loc.lat) else { continue };

        let id: Arc<str> = Arc::from( c.id.as_str());
        let is_ptz = c.ptz != 0;
        map.insert( id.clone(), CatalogCamera {
            id, is_ptz, online: c.off == 0,
            name: c.cn.replace('_', " "),
            provider: c.pr.filter( |s| !s.is_empty()),
            typ: c.typ, lon, lat, el: loc.el.unwrap_or(0.0),
            pan: c.p.unwrap_or(0.0),
            tilt: if is_ptz { c.t } else { None },
            zoom: if is_ptz { c.z } else { None },
            fov: c.fov.unwrap_or(0.0),
            img: if c.img.is_empty() { None } else { Some(c.img) },
        });
    }
    Ok(map)
}

/* #endregion raw data parsing */

/* #region FOV calibration ********************************************************************************************/

/// zoom->FOV model of a camera type: `fov(zoom) = 2·atan( tan(fov_max/2) / (1 + k·zoom))`
#[derive(Debug,Clone,Copy)]
pub struct FovModel {
    pub fov_max: f64, // [deg] at zoom 1
    pub k: f64,       // magnification slope
    pub n: usize,     // number of zoomed samples it is based on
}

impl FovModel {
    /// the optical magnification `tan(fov_max/2)/tan(fov/2)` for a raw (device specific) zoom value
    pub fn magnification (&self, zoom: f64)->f64 {
        1.0 + self.k * (zoom - 1.0).max(0.0)
    }

    pub fn fov (&self, zoom: f64)->f64 {
        let t = (self.fov_max.to_radians() / 2.0).tan();
        2.0 * (t / self.magnification( zoom)).atan().to_degrees()
    }
}

/// fit the zoom->FOV models for all PTZ camera types of the catalog that have at least `min_samples` zoomed cameras
pub fn calibrate_fov (catalog: &HashMap<Arc<str>,CatalogCamera>, min_samples: usize)->HashMap<String,FovModel> {
    let mut samples: HashMap<&str,(Vec<f64>,Vec<(f64,f64)>)> = HashMap::new(); // typ -> (fov_max samples, (zoom,fov) samples)
    for c in catalog.values() {
        if !c.is_ptz || c.fov <= 0.0 { continue }
        let Some(zoom) = c.zoom else { continue };
        let e = samples.entry( c.typ.as_str()).or_default();
        if zoom <= 1.0 { e.0.push( c.fov) } else { e.1.push( (zoom, c.fov)) }
    }

    let mut models = HashMap::new();
    for (typ, (mut fmax, zoomed)) in samples.into_iter() {
        if fmax.is_empty() || zoomed.len() < min_samples { continue }
        fmax.sort_by( |a,b| a.total_cmp(b));
        let fov_max = fmax[fmax.len()/2]; // median, robust against outliers
        let t = (fov_max.to_radians() / 2.0).tan();

        // least squares fit of (m - 1) = k·(z - 1) through the origin
        let (mut szm, mut szz) = (0.0, 0.0);
        for (zoom, fov) in &zoomed {
            let m = t / (fov.to_radians() / 2.0).tan();
            let z = zoom - 1.0;
            szm += z * (m - 1.0);
            szz += z * z;
        }
        if szz > 0.0 {
            models.insert( typ.to_string(), FovModel{ fov_max, k: szm / szz, n: zoomed.len() });
        }
    }
    models
}

/* #endregion FOV calibration */

/* #region connector **************************************************************************************************/

/// the AlertWest state that is used to create [`Camera`] and [`CameraInfo`] objects
pub struct AlertWestData {
    pub config: AlertWestConfig,
    pub fov_dist: f64,
    pub catalog: HashMap<Arc<str>,CatalogCamera>,
    pub fov_models: HashMap<String,FovModel>,
    pub ptz: HashMap<Arc<str>,RawPtzCamera>,
}

impl AlertWestData {
    pub fn new (config: AlertWestConfig, fov_dist: f64)->Self {
        AlertWestData { config, fov_dist, catalog: HashMap::new(), fov_models: HashMap::new(), ptz: HashMap::new() }
    }

    pub fn set_catalog (&mut self, catalog: HashMap<Arc<str>,CatalogCamera>) {
        self.fov_models = calibrate_fov( &catalog, 3);
        self.catalog = catalog;
    }

    pub fn set_ptz (&mut self, cameras: Vec<RawPtzCamera>) {
        self.ptz = cameras.into_iter().map( |c| (Arc::from( c.site.id.as_str()), c)).collect();
    }

    /// the catalog infos of all cameras (catalog cameras merged with the latest PTZ states)
    pub fn infos (&self)->Vec<CameraInfo> {
        let source: Arc<str> = Arc::from( ALERT_WEST);
        let mut list = Vec::with_capacity( self.catalog.len());
        for c in self.catalog.values() {
            if !c.is_ptz && !self.config.include_static { continue }
            let ptz = self.ptz.get( &c.id);
            let (fov, _) = self.fov_of( c, ptz.and_then( |p| p.position.zoom));
            list.push( CameraInfo {
                key: camera_key( ALERT_WEST, &c.id), source: source.clone(), id: c.id.clone(),
                kind: if c.is_ptz { CameraKind::Ptz } else { CameraKind::Static },
                name: c.name.clone(), provider: c.provider.clone(),
                lon: c.lon, lat: c.lat, alt: c.el,
                online: c.online && (!c.is_ptz || ptz.map( |p| p.image.url.is_some()).unwrap_or(true)),
                azimut: Some( ptz.and_then( |p| p.position.pan).unwrap_or( c.pan)),
                max_fov: fov.1,
                last_update: ptz.and_then( |p| p.image.time).map( |t| EpochMillis::new( t.timestamp_millis()))
                    .or_else( || c.image_time()).unwrap_or( EpochMillis::new(0)),
            });
        }
        // PTZ cameras that are not (yet) in the catalog
        for (id,p) in &self.ptz {
            if !self.catalog.contains_key( id) && let Some(camera) = self.ptz_camera( id, p) {
                list.push( camera.info());
            }
        }
        list
    }

    /// ((current fov, max fov), magnification) for a catalog camera with optional (more recent) raw zoom value.
    /// The magnification is only known for PTZ cameras of calibrated types
    fn fov_of (&self, c: &CatalogCamera, zoom: Option<f64>)->((f64,f64),Option<f64>) {
        if c.is_ptz && let Some(model) = self.fov_models.get( &c.typ) {
            let zoom = zoom.or( c.zoom).unwrap_or(1.0);
            ((model.fov( zoom), model.fov_max), Some( model.magnification( zoom)))
        } else {
            ((c.fov, c.fov), None)
        }
    }

    /// the current state of a PTZ camera (without image)
    pub fn ptz_camera (&self, id: &Arc<str>, p: &RawPtzCamera)->Option<Camera> {
        let c = self.catalog.get( id);
        let lon = p.site.longitude.or( c.map( |c| c.lon))?;
        let lat = p.site.latitude.or( c.map( |c| c.lat))?;
        let alt = c.map( |c| c.el).or( p.site.altitude).unwrap_or(0.0);
        let date = p.image.time?;

        // AlertWest reports device specific raw zoom values (e.g. 1..9999 for Axis cameras) - we report the magnification
        let ((fov, max_fov), zoom) = match c {
            Some(c) => self.fov_of( c, p.position.zoom),
            None => ((0.0, 0.0), None)
        };
        let position = GeoPoint3::from_lon_lat_degrees_alt_meters( lon, lat, alt);
        let mut pos = position.to_cartesian3();
        pos.round_to_decimals(0);

        Some( Camera {
            key: camera_key( ALERT_WEST, id), source: Arc::from( ALERT_WEST), id: id.clone(), kind: CameraKind::Ptz,
            name: c.map( |c| c.name.clone()).unwrap_or_else( || p.source.replace('_', " ")),
            provider: c.and_then( |c| c.provider.clone()),
            position, pos, max_fov: Angle90::from_degrees( max_fov),
            last_update: EpochMillis::new( date.timestamp_millis()),
            online: c.map( |c| c.online).unwrap_or(true) && p.image.url.is_some(),
            fov_dist: Length::new::<meter>( self.fov_dist), fov_angle: Angle90::from_degrees( fov),
            azimut: Angle360::from_degrees( p.position.pan.unwrap_or(0.0)),
            tilt: p.position.tilt.map( Angle90::from_degrees),
            zoom,
            image_url: p.image.url.clone(), image_name: Arc::from( overlay_camera_name( &p.name)), image: None,
            labels: false, attributes: false,
            height_above_ground: 0.0, tilt_offset: 0.0, // set by actor
        })
    }

    /// the current state of a static camera (without image)
    pub fn static_camera (&self, c: &CatalogCamera)->Option<Camera> {
        let position = GeoPoint3::from_lon_lat_degrees_alt_meters( c.lon, c.lat, c.el);
        let mut pos = position.to_cartesian3();
        pos.round_to_decimals(0);

        Some( Camera {
            key: camera_key( ALERT_WEST, &c.id), source: Arc::from( ALERT_WEST), id: c.id.clone(), kind: CameraKind::Static,
            name: c.name.clone(), provider: c.provider.clone(),
            position, pos, max_fov: Angle90::from_degrees( c.fov),
            last_update: c.image_time()?, online: c.online,
            fov_dist: Length::new::<meter>( self.fov_dist), fov_angle: Angle90::from_degrees( c.fov),
            azimut: Angle360::from_degrees( c.pan), tilt: None, zoom: None,
            image_url: c.image_url( &self.config.image_url), image_name: Arc::from( overlay_camera_name( &c.name)), image: None,
            labels: false, attributes: false,
            height_above_ground: 0.0, tilt_offset: 0.0,
        })
    }

    /// the current state of camera `id` (without image)
    pub fn camera (&self, id: &Arc<str>)->Option<Camera> {
        if let Some(p) = self.ptz.get( id) {
            self.ptz_camera( id, p)
        } else if let Some(c) = self.catalog.get( id) && !c.is_ptz {
            self.static_camera( c)
        } else {
            None
        }
    }

    pub fn is_static (&self, id: &str)->bool {
        self.catalog.get( id).map( |c| !c.is_ptz).unwrap_or(false)
    }
}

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

/// the http based AlertWest connector
pub struct AlertWestConnector {
    config: AlertWestConfig,
    fov_dist: f64,
    task: Option<AbortHandle>,
}

impl AlertWestConnector {
    pub fn new (config: AlertWestConfig, fov_dist: f64)->Self {
        AlertWestConnector { config, fov_dist, task: None }
    }
}

#[async_trait]
impl CameraConnector for AlertWestConnector {
    fn source (&self)->&str { ALERT_WEST }

    async fn start (&mut self, hself: ActorHandle<LookoutActorMsg>, active: watch::Receiver<ActiveCameras>)->Result<()> {
        if self.task.is_none() {
            let data = AlertWestData::new( self.config.clone(), self.fov_dist);
            let jh = spawn( "alertwest-connector", run_connector( data, hself, active))?;
            self.task = Some( jh.abort_handle());
        }
        Ok(())
    }

    fn terminate (&mut self) {
        if let Some(ah) = self.task.take() { ah.abort(); }
    }
}

async fn run_connector (mut data: AlertWestData, hself: ActorHandle<LookoutActorMsg>, mut active: watch::Receiver<ActiveCameras>) {
    const RETRY_INTERVAL: Duration = Duration::from_secs(30);

    let client = Client::new();
    let config = data.config.clone();
    let mut last_catalog: Option<Instant> = None;
    let mut last_images: HashMap<Arc<str>,EpochMillis> = HashMap::new(); // latest retrieved image per active camera

    loop {
        let active_ids: ActiveCameras = active.borrow_and_update().clone();
        last_images.retain( |id,_| active_ids.contains( id)); // re-activated cameras get their latest image again

        //--- catalog (also needed before we can construct static cameras or calibrated PTZ cameras)
        let has_active_static = active_ids.iter().any( |id| data.is_static( id));
        let catalog_interval = if has_active_static { config.static_update_interval } else { config.catalog_interval };
        let mut catalog_updated = false;
        let mut failed = false;

        if last_catalog.map( |t| t.elapsed() >= catalog_interval).unwrap_or(true) {
            match get_bytes( &client, &config.catalog_url).await.and_then( |bytes| parse_catalog( &bytes)) {
                Ok(catalog) => {
                    data.set_catalog( catalog);
                    last_catalog = Some( Instant::now());
                    catalog_updated = true;
                }
                Err(e) => { eprintln!("error retrieving AlertWest catalog: {e}"); failed = true; }
            }
        }

        //--- PTZ states
        match get_bytes( &client, &config.cameras_url).await.and_then( |bytes| parse_ptz_cameras( &bytes)) {
            Ok(cameras) => data.set_ptz( cameras),
            Err(e) => { eprintln!("error retrieving AlertWest cameras: {e}"); failed = true; }
        }

        //--- images of active cameras
        let mut changed: Vec<Camera> = active_ids.iter()
            .filter_map( |id| data.camera( id))
            .filter( |c| c.last_update > last_images.get( &c.id).copied().unwrap_or( EpochMillis::new(0)))
            .collect();

        let mut updates: Vec<Camera> = Vec::with_capacity( changed.len());
        for chunk in changed.chunks_mut( config.max_jobs.max(1)) {
            let results = futures_join( &client, chunk).await;
            for (camera, ok) in chunk.iter().zip( results) {
                if ok {
                    last_images.insert( camera.id.clone(), camera.last_update);
                    updates.push( camera.clone());
                }
            }
        }

        if catalog_updated || !updates.is_empty() {
            let catalog = if catalog_updated { Some( data.infos()) } else { None };
            if hself.send_msg( SourceUpdate{ source: Arc::from( ALERT_WEST), catalog, updates }).await.is_err() {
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

/// concurrently retrieve the images of a chunk of cameras
async fn futures_join (client: &Client, chunk: &mut [Camera])->Vec<bool> {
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

/* #endregion connector */
