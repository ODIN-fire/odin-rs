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

use std::{collections::{HashMap,VecDeque}, fmt, time::{Duration as StdDuration,SystemTime}, path::{Path,PathBuf}, fs, sync::Arc};
use nalgebra::{ViewStorage,base::{Matrix,ArrayStorage,dimension::{Const,Dyn}}};
use chrono::{DateTime,Utc,TimeZone,Datelike,Timelike};
use satkit::{self,Instant,Duration,frametransform::qteme2itrf};
use serde::{Deserialize,Serialize};
use async_trait::async_trait;
use uom::si::{
    f64::{Length,ThermodynamicTemperature,Power},thermodynamic_temperature::kelvin, length::meter, power::megawatt,
};
use bit_set::BitSet;
use lazy_static::lazy_static;

use odin_build::{define_load_config,define_load_asset, pkg_cache_dir, pkg_data_dir};
use odin_common::fname::FilenameBuilder;
use odin_common::{
    angle::{ser_rounded5_angle, ser_rounded_angle, Angle180, Angle90, Latitude, Longitude},
    cartesian3::{ser_rounded_cartesian3, Cartesian3},
    cartographic::Cartographic, collections::empty_vec,
    datetime::{self, de_from_epoch_millis, ser_epoch_millis, days},
    fs::{ensure_writable_dir, get_modified_timestamp, set_modified_timestamp, set_filepath_contents},
    geo::{GeoPoint,GeoPolygon},
    json_writer::{JsonWritable, JsonWriter},
};
use odin_macro::public_struct;

lazy_static! {
    pub static ref PKG_CACHE_DIR: PathBuf = pkg_cache_dir!();
}

pub mod errors;
use errors::{OdinOrbitalError,Result,op_failed};

pub mod orbitinfo;
pub use orbitinfo::OrbitInfo;

pub mod overpass;
pub use overpass::Overpass;

pub mod overpass_actor;
pub use overpass_actor::{OverpassActor, OverpassActorMsg, OverpassStore, OverpassUpdate};

pub mod tle_store;
pub use tle_store::TleStore;

pub mod firms;
use firms::ViirsHotspotImporter;

pub mod hotspot_actor;
pub use hotspot_actor::{OrbitalHotspotActor, OrbitalActors, spawn_orbital_actors};

pub mod hotspot_service;
pub use hotspot_service::OrbitalHotspotService;

pub mod overpass_service;
pub use overpass_service::OrbitalOverpassService;

pub mod copernicus;
pub mod stac;
pub mod mosaic;
pub mod sentinel2;
pub mod sentinel2_l1c;
pub mod biome;
pub mod sentinel2_fire;
pub mod sentinel2_hotspots;
pub mod snapshot;
pub mod sentinel2_snapshot;
pub mod snapshot_service;
pub mod edge_hotspots;
pub mod sentinel2_edge;
pub mod mosaic_actor;
pub mod mosaic_service;
pub mod sentinel3_olci;
pub mod cdse;
pub mod sentinel3;
pub mod sentinel3_hotspots;
pub mod mosaic_snapshot;
pub mod jpss_viirs;

define_load_config!{}
define_load_asset!{}

/// the general information about an orbital satellite
/// this includes satellite identification, satellite sensor and overpass/data constraints
#[derive(Debug,Clone,Serialize,Deserialize)]
#[public_struct]
pub struct OrbitalSatelliteInfo {
    sat_id: u32,
    name: String,

    instrument: String,
    max_scan_angle: Angle90,

    /// average orbital height - used to determine z-bounds for given regions
    avg_height: Length,

    /// average swath width (single side)
    avg_swath_width: Length,

    avg_orbit_duration: StdDuration,

    /// time step for propagating orbits
    time_step: StdDuration,

    /// number of past days we initially compute overpasses and retrieve data for
    /// this is also used as the basis for the max file age (after which we drop cache entries)
    back_days: usize,

    // number of upcoming days we compute overpasses for
    forward_days: usize,

    /// max number of completed overpasses to keep
    max_completed: usize,

    /// max number of future overpasses to compute
    max_upcoming: usize,

    /// max number of TLEs to keep
    max_tles: usize,
}

impl OrbitalSatelliteInfo {
    pub fn step_dur (&self)->Duration { Duration::from_seconds( self.time_step.as_secs_f64()) }

    pub fn write_basic_json_to (&self, w: &mut JsonWriter) {
        w.write_object(|w| {
            w.write_field("satId", self.sat_id);
            w.write_field("name", &self.name);
            w.write_field("instrument", &self.instrument);
            w.write_field( "maxScanAngle", self.max_scan_angle.degrees());
            w.write_field("avgHeight", self.avg_height.get::<meter>());
            w.write_field( "avgSwathWidth", self.avg_swath_width.get::<meter>());
            w.write_field( "avgOrbitDuration", self.avg_orbit_duration.as_secs_f64() / 60.0)
        });
    }

    pub fn from_filenames (fnames: &Vec<&str>)->Result<Vec<Arc<OrbitalSatelliteInfo>>> {
        let mut sat_infos: Vec<Arc<OrbitalSatelliteInfo>> =Vec::with_capacity(fnames.len());

        for fname in fnames {
            let sat_info: OrbitalSatelliteInfo = load_config(fname)?;
            sat_infos.push( Arc::new(sat_info));
        }

        Ok( sat_infos )
    }
}

/// general confidence categories for hotspots
#[derive(Debug,Clone,Copy,Serialize,Deserialize)]
pub enum HotspotConfidence {
    Low, Medium, High
}
impl HotspotConfidence {
    pub fn index(&self) -> usize {
        *self as usize
    }
}

/// abstraction of hotspots measured by different instruments/satellites
/// we need this so that we don't have to use generic hotspot types (or associated item types in containers), which would
/// either restrict us to homogenous instruments (with redundant JS modules) or to using lots of trait objects
/// - which would still impose an abstraction unless we resort to the use of Any and downcasting
/// Preserving the raw input type should best be left to the specific importers
/// Note that we keep some redundant information here in order to save re-computation on the client side
#[derive(Debug,Clone,Serialize,Deserialize)]
#[public_struct]
struct Hotspot {
    pos: Cartesian3, // of hotspot, in ECEF
    lon: Longitude,  // geodetic hotspot coords
    lat: Latitude,
    area: [Cartesian3;4], // footprint of pixel on ellipsoid surface

    scan: Length,    // cross-scan length of pixel footprint in meters
    track: Length,   // along-track length of pixel footprint in meters
    rot: Angle180,   // rotation angle of pixel rect counting clockwise from north (bearing from pos to nearest overpass ground point)
    dist: Length,    // great-circle dist of hotspot from closest ground point

    date: DateTime<Utc>,
    conf: Option<HotspotConfidence>,

    //--- optionals (depending on instrument)
    temp: Option<ThermodynamicTemperature>,
    frp: Option<Power>,

    /// number of pixels in the cluster (connected neighbor pixels) this hotspot belongs to. Only set for high resolution
    /// instruments (see [`MAX_CLUSTER_PIXEL_SIZE`]), computed by [`HotspotList::new`]
    #[serde(default)]
    cluster: Option<u32>,
}

impl JsonWritable for Hotspot {
    fn write_json_to (&self, w: &mut JsonWriter) {
        w.write_object( |w| {
            w.write_field_with("pos", |w| self.pos.write_json_to(w));
            w.write_fmt_field("lon", &format!("{:.5}", self.lon.degrees() ));
            w.write_fmt_field("lat", &format!("{:.5}", self.lat.degrees() ));

            w.write_array_field("area", |w| {
                self.area[0].write_json_to(w);
                self.area[1].write_json_to(w);
                self.area[2].write_json_to(w);
                self.area[3].write_json_to(w);
            });

            w.write_field("scan", self.scan.get::<meter>().round() as i64);
            w.write_field("track", self.track.get::<meter>().round() as i64);
            w.write_field("rot", self.rot.degrees().round() as i64);
            w.write_field("dist", self.dist.get::<meter>().round() as i64);

            w.write_field("date", self.date.timestamp_millis());
            if let Some(conf) = self.conf { w.write_field("conf", conf.index() as u64) }

            if let Some(temp) = self.temp { w.write_field("temp", temp.get::<kelvin>().round() as i64) }
            if let Some(frp) = self.frp { w.write_field("frp", frp.get::<megawatt>().round() as i64) }
            if let Some(cluster) = self.cluster { w.write_field("cluster", cluster as u64) }
        });
    }
}

impl fmt::Display for Hotspot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let d = &self.date;
        write!( f, "{{ lon: {:.5}, lat: {:.5}", self.lon.degrees(), self.lat.degrees())?;
        write!( f, ", scan: {:.0} m, track: {:.0} m, rot: {:.0}, dist: {:.0}",
                 self.scan.get::<meter>(), self.track.get::<meter>(), self.rot.degrees(), self.dist.get::<meter>())?;
        write!( f, ", date: {:04}-{:02}-{:02}T{:02}:{:02}", d.year(), d.month(), d.day(), d.hour(), d.minute())?;
        if let Some(conf) = self.conf {
            write!( f, ", conf: {:?}", conf)?;
        }
        if let Some(temp) = self.temp {
            write!( f, ", temp: {:.0} K", temp.get::<kelvin>())?;
        }
        if let Some(frp) = self.frp {
            write!( f, ", frp: {:.2} MW", frp.get::<megawatt>())?;
        }
        write!( f, " }}")
    }
}


/// max pixel footprint size (scan and track) of hotspots for which we compute clusters. This is meant for high resolution
/// instruments (Landsat OLI 30m, Sentinel-2 MSI 20m) for which isolated pixels are mostly false alarms (reflections)
/// and which are mainly used for fire perimeter snapshots. Single pixels of low resolution instruments (VIIRS 375m,
/// MODIS 1km) can be real (early) detections and are therefore not clustered
pub const MAX_CLUSTER_PIXEL_SIZE: f64 = 100.0; // meters

/// max distance between pixel centers of neighbor hotspots in a cluster, in multiples of the (larger) pixel size.
/// 1.5 includes diagonal neighbors (1.41) but not pixels with a gap between them
pub const CLUSTER_DIST_FACTOR: f64 = 1.5;

/// set the terrain height of hotspot positions from the given DEM. Instruments report hotspots as geodetic lon/lat
/// without height, so `pos` is initially on the ellipsoid surface. Clients that show hotspots as points (which can't
/// be clamped to ground) need terrain heights to avoid parallax with ground clamped footprints.
/// Note this has to be called after [`compute_hotspot_clusters`] (neighbor distances are computed on the ellipsoid)
pub async fn set_hotspot_heights (hotspots: &mut [Hotspot], dem: &odin_dem::DemSource)->Result<()> {
    if hotspots.is_empty() { return Ok(()) }
    let locations: Vec<(f64,f64)> = hotspots.iter().map( |h| (h.lon.degrees(), h.lat.degrees())).collect();
    let heights = dem.get_heights( Some(0.0), &locations).await.map_err( |e| op_failed!("DEM height query failed: {e}"))?;
    if heights.len() != hotspots.len() { return Err( op_failed!("DEM returned {} heights for {} hotspots", heights.len(), hotspots.len())) }
    for (h, z) in hotspots.iter_mut().zip( heights) {
        h.pos = Cartesian3::from( &Cartographic::from_degrees( h.lon.degrees(), h.lat.degrees(), z));
        h.pos.round_to_decimals(0); // we don't need more than 1m
    }
    Ok(())
}

/// compute the (ellipsoid surface) footprint vertices (WS,ES,EN,WN before rotation) of a hotspot pixel at ECEF position `p`.
/// `track` and `scan` are the along-track and cross-scan dimensions of the pixel in meters,
/// `alpha` is the outgoing bearing from the hotspot to its closest ground track point
pub fn compute_footprint (p: &Cartesian3, track: f64, scan: f64, alpha: f64)->[Cartesian3;4] {
    let (u, u_east, u_north) = p.en_units();

    let dw = u_east * track / 2.0;
    let dh = u_north * scan / 2.0;

    let mut vertices: [Cartesian3;4] = [
        p - dw - dh, // WS
        p + dw - dh, // ES
        p + dw + dh, // EN
        p - dw + dh, // WN
    ];

    Cartesian3::rotate_all(&u, alpha, &mut vertices);
    Cartesian3::round_all( &mut vertices, 0);
    vertices
}

/// set the `cluster` size of all hotspots with footprints <= [`MAX_CLUSTER_PIXEL_SIZE`]. Clusters are connected
/// components of hotspots whose centers are within [`CLUSTER_DIST_FACTOR`] times their (larger) pixel size
pub fn compute_hotspot_clusters (hotspots: &mut [Hotspot]) {
    let pixel_size = |h: &Hotspot| h.scan.get::<meter>().max( h.track.get::<meter>());
    let idx: Vec<usize> = (0..hotspots.len()).filter( |&i| pixel_size( &hotspots[i]) <= MAX_CLUSTER_PIXEL_SIZE).collect();
    if idx.is_empty() { return }

    // spatial hash on ECEF coordinates with cells of the max neighbor distance, so that neighbors are in adjacent cells
    let cell = idx.iter().map( |&i| pixel_size( &hotspots[i])).fold( 0.0, f64::max) * CLUSTER_DIST_FACTOR;
    let key = |p: &Cartesian3| ((p.x / cell).floor() as i64, (p.y / cell).floor() as i64, (p.z / cell).floor() as i64);
    let mut grid: HashMap<(i64,i64,i64),Vec<usize>> = HashMap::new();
    for (k,&i) in idx.iter().enumerate() { grid.entry( key( &hotspots[i].pos)).or_default().push(k) }

    // union-find over idx positions
    let mut parent: Vec<usize> = (0..idx.len()).collect();
    fn find (parent: &mut [usize], mut k: usize)->usize {
        while parent[k] != k { parent[k] = parent[parent[k]]; k = parent[k]; }
        k
    }

    for (k,&i) in idx.iter().enumerate() {
        let (h, p) = (&hotspots[i], &hotspots[i].pos);
        let (cx,cy,cz) = key( p);
        for dx in -1..=1 { for dy in -1..=1 { for dz in -1..=1 {
            if let Some(cands) = grid.get( &(cx+dx, cy+dy, cz+dz)) {
                for &m in cands {
                    if m <= k { continue }
                    let o = &hotspots[idx[m]];
                    let max_dist = pixel_size( h).max( pixel_size( o)) * CLUSTER_DIST_FACTOR;
                    let (ex,ey,ez) = (p.x - o.pos.x, p.y - o.pos.y, p.z - o.pos.z);
                    if ex*ex + ey*ey + ez*ez <= max_dist * max_dist {
                        let (a,b) = (find( &mut parent, k), find( &mut parent, m));
                        if a != b { parent[a] = b }
                    }
                }
            }
        }}}
    }

    let roots: Vec<usize> = (0..idx.len()).map( |k| find( &mut parent, k)).collect();
    let mut sizes: HashMap<usize,u32> = HashMap::new();
    for r in &roots { *sizes.entry(*r).or_default() += 1 }
    for (k,&i) in idx.iter().enumerate() { hotspots[i].cluster = Some( sizes[&roots[k]]) }
}

/// max start time difference between a cached hotspot list and the overpass it is restored for
const MAX_CACHED_START_DIFF: chrono::TimeDelta = chrono::TimeDelta::seconds(60);

/// overpass data containing hotspots
/// note this structure can be used as a trampoline - if hotspots are empty the full data can be obtained from fname
#[derive(Debug,Clone,Serialize,Deserialize)]
#[public_struct]
pub struct HotspotList {
    sat_id: u32,
    start: DateTime<Utc>,
    end: DateTime<Utc>,

    high: usize,
    nominal: usize,
    low: usize,

    fname: String, // to retrieve the full hotspots if collapsed (hotspots are empty)
    hotspots: Vec<Hotspot>,

    /// import status (not sent to clients): false if the importer is still processing this overpass, i.e. the list
    /// can still get more hotspots (e.g. Sentinel-2 tiles that become available over several hours)
    #[serde(default="default_complete")]
    complete: bool,

    /// optional importer specific processing progress (done, expected), e.g. processed Sentinel-2 tiles
    #[serde(default)]
    progress: Option<(usize,Option<usize>)>,
}

fn default_complete()->bool { true }

impl HotspotList {
    pub fn new (op: &Overpass, mut hotspots: Vec<Hotspot>)->Self {
        compute_hotspot_clusters( &mut hotspots);
        let fname = Self::filename( op);

        let mut high = 0;
        let mut nominal = 0;
        let mut low = 0;
        for h in &hotspots {
            match h.conf {
                Some(HotspotConfidence::High) => high += 1,
                Some(HotspotConfidence::Medium) => nominal += 1,
                Some(HotspotConfidence::Low) => low += 1,
                None => {}
            }
        }

        HotspotList {
            sat_id: op.sat_id,
            start: op.start,
            end: op.end,
            high, nominal, low,
            fname,
            hotspots,
            complete: true,
            progress: None,
        }
    }

    /// set the import status of this list (default is complete without progress info)
    pub fn with_status (mut self, complete: bool, progress: Option<(usize,Option<usize>)>)->Self {
        self.complete = complete;
        self.progress = progress;
        self
    }

    /// the (cache) filename of the hotspot list for the given overpass, e.g. "40697__2026-12-16-1849z__12min__hotspots.json"
    /// (see [ODIN filename convention](https://odin-fire.org/book/conventions.html))
    pub fn filename (op: &Overpass)->String {
        FilenameBuilder::new()
            .push_int( op.sat_id as i64).push_hmz_dtg( &op.start).push_mins_duration( (op.end - op.start).to_std().unwrap_or_default())
            .push_str( "hotspots")
            .finish( "json")
    }

    pub fn save_to (&self, dir: impl AsRef<Path>)->Result<()> {
        set_filepath_contents( dir, &self.fname, self.to_full_json().as_bytes())?;
        Ok(())
    }

    /// load the hotspot list of the given overpass that was stored by [`HotspotList::save_to`] in `dir` (e.g. to
    /// restore hotspots of a previous run after a restart). Returns `Ok(None)` if there is no such file.
    /// Note the stored lists are lossy (rounded values), and clusters are restored as stored. Lists that were saved
    /// without import status are restored as incomplete
    pub fn load_from (dir: impl AsRef<Path>, op: &Overpass)->Result<Option<Self>> {
        let path = dir.as_ref().join( Self::filename( op));
        if !path.is_file() { return Ok(None) }

        let json: serde_json::Value = serde_json::from_slice( &fs::read( &path)?)
            .map_err( |e| op_failed!("invalid hotspot file {path:?}: {e}"))?;
        Self::from_full_json( &json, op).map(Some).map_err( |e| op_failed!("invalid hotspot file {path:?}: {e}"))
    }

    fn from_full_json (json: &serde_json::Value, op: &Overpass)->Result<Self> {
        use serde_json::Value;
        fn num (v: &Value, key: &str)->Result<f64> { v.get(key).and_then( Value::as_f64).ok_or_else( || op_failed!("missing or invalid '{key}'")) }
        fn opt_num (v: &Value, key: &str)->Option<f64> { v.get(key).and_then( Value::as_f64) }
        fn cart3 (v: &Value)->Result<Cartesian3> { Ok( Cartesian3::new( num(v,"x")?, num(v,"y")?, num(v,"z")?)) }
        fn date (v: &Value, key: &str)->Result<DateTime<Utc>> {
            let millis = v.get(key).and_then( Value::as_i64).ok_or_else( || op_failed!("missing or invalid '{key}'"))?;
            DateTime::from_timestamp_millis( millis).ok_or_else( || op_failed!("invalid '{key}' timestamp"))
        }

        // overpasses get re-computed with new TLEs, i.e. start times can differ slightly from the stored ones
        let sat_id = num( json, "satId")? as u32;
        if sat_id != op.sat_id || (date( json, "start")? - op.start).abs() > MAX_CACHED_START_DIFF {
            return Err( op_failed!("overpass mismatch"))
        }

        let mut hotspots = Vec::new();
        for h in json.get("hotspots").and_then( Value::as_array).ok_or_else( || op_failed!("missing 'hotspots'"))? {
            let area = h.get("area").and_then( Value::as_array).filter( |a| a.len() == 4).ok_or_else( || op_failed!("missing or invalid 'area'"))?;
            hotspots.push( Hotspot {
                pos: cart3( h.get("pos").ok_or_else( || op_failed!("missing 'pos'"))?)?,
                lon: Longitude::from_degrees( num(h,"lon")?),
                lat: Latitude::from_degrees( num(h,"lat")?),
                area: [ cart3(&area[0])?, cart3(&area[1])?, cart3(&area[2])?, cart3(&area[3])? ],
                scan: Length::new::<meter>( num(h,"scan")?),
                track: Length::new::<meter>( num(h,"track")?),
                rot: Angle180::from_degrees( num(h,"rot")?),
                dist: Length::new::<meter>( num(h,"dist")?),
                date: date( h, "date")?,
                conf: opt_num(h,"conf").and_then( |c| match c as u64 {
                    0 => Some(HotspotConfidence::Low), 1 => Some(HotspotConfidence::Medium), 2 => Some(HotspotConfidence::High), _ => None
                }),
                temp: opt_num(h,"temp").map( |t| ThermodynamicTemperature::new::<kelvin>(t)),
                frp: opt_num(h,"frp").map( |p| Power::new::<megawatt>(p)),
                cluster: opt_num(h,"cluster").map( |c| c as u32),
            });
        }

        let complete = json.get("complete").and_then( Value::as_bool).unwrap_or(false);
        let progress = json.get("progress").and_then( Value::as_array).filter( |a| a.len() == 2).and_then( |a| {
            Some( (a[0].as_u64()? as usize, a[1].as_u64().map( |n| n as usize)) )
        });

        Ok( HotspotList {
            sat_id, start: op.start, end: op.end,
            high: num( json, "high")? as usize, nominal: num( json, "nominal")? as usize, low: num( json, "low")? as usize,
            fname: Self::filename( op),
            hotspots, complete, progress
        })
    }

    pub fn len (&self)->usize {
        self.hotspots.len()
    }

    pub fn collapse (&mut self) {
        self.hotspots = empty_vec();
    }

    pub fn is_collapsed (&self)->bool {
        self.hotspots.is_empty()
    }

    fn write_common_json_fields_to (&self, w: &mut JsonWriter) {
        w.write_field( "satId", self.sat_id);
        w.write_field( "start", self.start.timestamp_millis());
        w.write_field( "end", self.end.timestamp_millis());
        w.write_field( "high", self.high as u64);
        w.write_field( "nominal", self.nominal as u64);
        w.write_field( "low", self.low as u64);
        w.write_field( "fname", &self.fname);
    }

    pub fn write_collapsed_json_to (&self, w: &mut JsonWriter) {
        w.write_object( |w| self.write_common_json_fields_to(w));
    }

    pub fn to_collapsed_json (&self)->String {
        let mut w = JsonWriter::with_capacity(128);
        w.write_object( |w| self.write_common_json_fields_to(w));
        w.to_string()
    }

    // note this is still lossy as it formats/rounds values. Use serde_json::to_string() if required to be loss-less
    pub fn to_full_json (&self)->String {
        let mut w = JsonWriter::with_capacity(128 + self.len() * 128);
        w.write_object( |w|{
            self.write_common_json_fields_to(w);
            w.write_field( "complete", self.complete); // import status, needed to restore cached lists
            if let Some((done,expected)) = self.progress {
                let expected = expected.map( |n| n.to_string()).unwrap_or( "null".to_string());
                w.write_fmt_field( "progress", &format!("[{done},{expected}]"));
            }
            w.write_field_with( "hotspots", |w| self.hotspots.write_json_to(w));
        });
        w.to_string()
    }

    pub fn to_collapsed_json_array (hs: &Vec<&HotspotList>)->String {
        let mut w = JsonWriter::with_capacity(hs.len() * 128);
        w.write_array(|w| {
            for h in hs { h.write_collapsed_json_to(w); }
        });
        w.to_string()
    }
}

pub fn save_retrieved_hotspots_to (dir: impl AsRef<Path>, retrieved: &BitSet, completed: &VecDeque<CompletedOverpass<HotspotList>>)->Result<()> {
    for i in retrieved.iter() {
        if let Some(hs) = &completed[i].data {
            hs.save_to( &dir)?;
        }
    }
    Ok(())
}

/// the interface of importers used by OrbitalHotspotActor
#[async_trait]
pub trait HotspotImporter {
    /// import latest hotspots from current date with up to n_days of history and store in respective CompletedOverpasses
    async fn import_hotspots (&mut self, n_days: usize, cops: &mut VecDeque<CompletedOverpass<HotspotList>>) -> Result<BitSet>;

    /// what is the last date for which we got any hotspot data (might not be for our overpasses)
    fn last_reported (&self)->DateTime<Utc>;

    /// get the download time for the provided overpass end (might be either a const delay of depending on ground stations)
    fn get_download_schedule (&self, overpass_end: DateTime<Utc>) -> DateTime<Utc>;

    //--- retrieval policy (defaults are for products that are retrieved as a whole, such as FIRMS day files)

    /// do we have all the data for this overpass (default: if it has any data)
    fn is_complete (&self, cop: &CompletedOverpass<HotspotList>)->bool { cop.data.is_some() }

    /// interval between retries if data is not yet complete
    fn retry_interval (&self)->chrono::TimeDelta { chrono::TimeDelta::minutes(10) }

    /// how long after the first scheduled download we keep retrying
    fn max_retry_duration (&self)->chrono::TimeDelta { chrono::TimeDelta::minutes(60) }

    /// does a retrieval also cover previous overpasses (e.g. FIRMS day files), i.e. can we skip retries if the next
    /// overpass ends soon. Importers that process each overpass separately return false
    fn covers_previous_overpasses (&self)->bool { true }

    /// does the importer accept a cached hotspot list (from a previous run) for the given overpass, which is called
    /// on startup with the restored list in `cop.data`. Importers that accept it have to update their own state
    /// accordingly, i.e. they should not re-process overpasses with complete cached lists. Returning false drops the
    /// list. The default is false since importers that retrieve whole data sets anyways (e.g. FIRMS) don't need it
    fn restore (&mut self, cop: &CompletedOverpass<HotspotList>)->bool { false }

    /// do we import hotspots for all completed overpasses on startup before we announce data (default). Importers
    /// that process each overpass separately and potentially for a long time (e.g. Sentinel-2 tiles) should return
    /// false, in which case data (e.g. restored hotspots) is announced right away and overpasses are processed by
    /// normally scheduled retrievals
    fn import_initially (&self)->bool { true }
}

/// this is a dummy HotspotImporter that does not import anything but does so right away
/// Useful to hook up new satellites in order to see their orbits/coverage
pub struct NoHotspotImporter {}

#[async_trait]
impl HotspotImporter for NoHotspotImporter {
    async fn import_hotspots (&mut self, n_days: usize, cops: &mut VecDeque<CompletedOverpass<HotspotList>>) -> Result<BitSet> {
        Ok(BitSet::with_capacity(0))
    }

    fn last_reported (&self)->DateTime<Utc> {
        datetime::utc_now() + datetime::days(1000) // make sure we never reschedule any "unavailable" data
    }

    fn get_download_schedule (&self, overpass_end: DateTime<Utc>) -> DateTime<Utc> {
        overpass_end
    }
}

/// aggregation of orbit segment and resulting instrument data (to be filled in once such data becomes available)
#[derive(Clone)]
#[public_struct]
pub struct CompletedOverpass<T> {
    overpass: Arc<Overpass>, // the time & trajectory (shared with the OverpassActor and other data product actors)
    data: Option<T>     // e.g. hotspots received for this overpass - optional since we might not have received data yet
}

impl<T> CompletedOverpass<T> {
    pub fn new (overpass: Arc<Overpass>)->Self { CompletedOverpass { overpass, data: None } }
}

//--- general utility functions and types

pub fn instant_now()->Instant {
    // TODO - this should use sim time
    Instant::now()
}

pub fn instant_from_datetime<Z> (dt: DateTime<Z>)->Instant where Z:TimeZone {
    Instant::from_unixtime( dt.timestamp_millis() as f64 / 1000.0)
}

pub fn duration_std (dur: StdDuration) -> Duration { Duration::from_seconds( dur.as_secs_f64()) }
pub fn duration_secs_f64 (secs: f64) -> Duration { Duration::from_seconds(secs) }
pub fn duration_minutes (minutes: usize) -> Duration { Duration::from_minutes(minutes as f64) }
pub fn duration_hours (hours: usize) -> Duration { Duration::from_hours(hours as f64) }
pub fn duration_days (days: usize) -> Duration { Duration::from_days(days as f64) }

pub fn instant_from_datetime_spec (ds: &str) -> Result<Instant> {
    datetime::parse_datetime(ds).ok_or( op_failed!("invalid datetime spec {}", ds)).map( |dt| instant_from_datetime(dt))
}

pub fn get_time_vec (orbit_duration: Duration, time_step: Duration, start_time: Instant)->Vec<Instant> {
    let n = (orbit_duration.as_seconds() / time_step.as_seconds()).ceil() as usize + 5; // the TLE mean_motion is just that - mean
    let mut t = start_time;

    let mut tv: Vec<Instant> = Vec::with_capacity(n);
    for i in 0..n {
        tv.push(t);
        t += time_step;
    }

    tv
}

pub type ColumnVec<'a> = Matrix<f64, Const<3>, Const<1>, ViewStorage<'a, f64, Const<3>, Const<1>, Const<1>, Const<3>>>;


/// the directory for satkit data files (ephemeris, gravity models, earth orientation parameters and space weather):
/// `ODIN_ROOT/data/odin_orbital/satkit`.
/// Since these are not transient cache data (and some of them are large) we keep them in the data dir, where they
/// are not affected by cache scrubbing. Use the `get_ephemeris` tool to explicitly retrieve or update them
pub fn satkit_data_dir ()->PathBuf {
    pkg_data_dir!().join("satkit")
}

/// name of the (empty) file in the satkit data dir whose modification time records the last `update_orbital_data()`
const SATKIT_UPDATE_STAMP: &str = ".odin_last_update";

/// has satkit been successfully initialized (data dir set and data files available)
static IS_SATKIT_INITIALIZED: std::sync::Mutex<bool> = std::sync::Mutex::new(false);

/// lazy (on demand) initialization of satkit, which has to be called before satkit uses any of its data files (JPL
/// ephemeris, earth orientation parameters, space weather etc.). This is called by [`orbitinfo::OrbitInfo::new()`],
/// which is the single entry point for orbit propagation in odin_orbital (it is also used by the
/// [`overpass::OverpassCalculator`]), i.e. clients normally don't have to call it explicitly. It is cheap to call
/// again once initialization succeeded.
///
/// Initialization sets the satkit data dir to [`satkit_data_dir()`] (i.e. this depends on ODIN_ROOT) and retrieves
/// the data files if there is no ephemeris yet, or updates them if the last update was more than a day ago. Failed
/// updates of existing data files are only reported (we can still use the old ones). If retrieval of missing files
/// fails an error is returned and initialization is re-tried in the next call.
///
/// Note this is not a crate constructor since constructor order is platform dependent (e.g. we could not use a
/// temporary ODIN_ROOT in tests) and retrieval of satkit data files should only happen if we compute orbits.
/// It might block (download), i.e. async callers should use `spawn_blocking` (see [`init_orbital_data_async()`])
pub fn init_orbital_data ()->Result<()> {
    let mut is_initialized = IS_SATKIT_INITIALIZED.lock().unwrap_or_else( |e| e.into_inner());
    if *is_initialized { return Ok(()) }

    let dir = satkit_data_dir();
    println!("using ephemeris from {:?}", dir);
    ensure_writable_dir(&dir).map_err( |e| op_failed!("failed to create satkit data dir {dir:?}: {e}"))?;
    satkit::utils::set_datadir(&dir).map_err( |e| op_failed!("failed to set satkit data dir {dir:?}: {e}"))?;

    if has_ephemeris(&dir) {
        if let Err(e) = update_orbital_data( false) { eprintln!("failed to update satkit data in {dir:?}, using existing files: {e}") }
    } else {
        println!("no satkit ephemeris found in {dir:?} - retrieving (use get_ephemeris to do this explicitly)");
        update_orbital_data( true).map_err( |e| op_failed!("failed to retrieve satkit data into {dir:?}: {e}"))?;
    }

    *is_initialized = true;
    Ok(())
}

/// async version of [`init_orbital_data()`] that runs the (potentially blocking) initialization in a blocking task
pub async fn init_orbital_data_async ()->Result<()> {
    if *IS_SATKIT_INITIALIZED.lock().unwrap_or_else( |e| e.into_inner()) { return Ok(()) }
    tokio::task::spawn_blocking( init_orbital_data).await.map_err( |e| op_failed!("satkit initialization task failed: {e}"))?
}

/// do we have a JPL ephemeris file (`linux_p*.4XX` or `lnxp*.4XX`) in the given dir. This is the largest satkit
/// data file and the one that is neither compiled into satkit nor regularly updated
fn has_ephemeris (dir: &Path)->bool {
    fs::read_dir(dir).map( |rd| {
        rd.flatten().any( |e| {
            let name = e.file_name().to_string_lossy().to_string();
            (name.starts_with("linux_p") || name.starts_with("lnxp")) && name.rsplit('.').next().is_some_and( |ext| ext.len() == 3 && ext.starts_with('4'))
        })
    }).unwrap_or(false)
}

/// update the satkit data files if they have not been updated within the last day or if `force` is set.
/// Note that satkit only downloads static files (ephemeris, gravity models) if they are missing, and refreshes
/// the regularly updated files (earth orientation and space weather) according to their publication cadence.
/// In long running servers this should be called periodically (once per day).
///
/// The time of the last update is kept in the modification time of a separate stamp file. We can't use the dir
/// modification time since satkit (>= 0.24) creates and removes a write probe file in the data dir when resolving it,
/// which made the dir look up-to-date on every call
pub fn update_orbital_data (force: bool)->Result<()> {
    let dir = satkit::utils::datadir().map_err(|_| op_failed!("no satkit data dir set"))?;
    let stamp = dir.join(SATKIT_UPDATE_STAMP);
    let now = SystemTime::now();
    let is_outdated = match get_modified_timestamp(&stamp) {
        Some(last_update) => now.duration_since(last_update).map(|d| d > days(1)).unwrap_or(true), // stamp in the future -> update
        None => true
    };

    if force || is_outdated {
        satkit::utils::update_datafiles( None, false).map_err( |e| op_failed!("failed to update satkit data dir: {}", e))?;
        fs::write( &stamp, b"")?; // sets the modification time to now
    } else {
        println!("satkit data up-to-date");
    }

    Ok(())
}

// load the GeoPolygon config with the provided name and make sure it is both concave and vertices are ordered clockwise
pub fn load_region_config (filename: &str)->Result<GeoPolygon> {
    let mut poly: GeoPolygon = load_config(filename)?;
    if !poly.is_convex() {
        return Err( op_failed!("region config is not a convex polygon"))
    }

    poly.make_clockwise();

    Ok(poly)
}

#[macro_export]
macro_rules! col_vec3 {
    ($m:ident,$col:expr) => {
        {
            let i: usize = $col;
            vector![ $m[(0,i)], $m[(1,i)], $m[(2,i)]]
        }
    }
}

#[macro_export]
macro_rules! cart3 {
    ($m:ident) => {
        Cartesian3::new( $m[(0,0)], $m[(1,0)], $m[(2,0)])
    }
}

/* #region HTTP helpers *********************************************************************************************/

/// max number of attempts for HTTP GET requests (transient connection errors are not uncommon for large downloads)
pub const MAX_ATTEMPTS: usize = 3;

/// GET `url` with up to [`MAX_ATTEMPTS`] attempts on connection errors and server errors (5xx)
pub async fn get_with_retry (client: &reqwest::Client, url: &str)->Result<Vec<u8>> {
    let mut last_err = String::new();
    for attempt in 0..MAX_ATTEMPTS {
        if attempt > 0 { tokio::time::sleep( std::time::Duration::from_secs( 2 * attempt as u64)).await }
        match client.get( url).send().await {
            Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                Ok(bytes) => return Ok( bytes.to_vec()),
                Err(e) => last_err = e.to_string()
            },
            Ok(resp) if resp.status().is_server_error() => last_err = resp.status().to_string(),
            Ok(resp) => return Err( op_failed!("retrieving {url} failed: {}", resp.status())),
            Err(e) => last_err = error_chain( &e)
        }
    }
    Err( op_failed!("retrieving {url} failed after {MAX_ATTEMPTS} attempts: {last_err}"))
}

/// download `url` into the file `path` with up to [`MAX_ATTEMPTS`] attempts on connection errors, interrupted
/// transfers and server errors (5xx). Returns the number of downloaded bytes. Partial files are removed on failure
pub async fn download_with_retry (client: &reqwest::Client, url: &str, path: &Path)->Result<u64> {
    use std::io::Write;
    let mut last_err = String::new();
    for attempt in 0..MAX_ATTEMPTS {
        if attempt > 0 { tokio::time::sleep( std::time::Duration::from_secs( 2 * attempt as u64)).await }
        match client.get( url).send().await {
            Ok(mut resp) if resp.status().is_success() => {
                let mut file = fs::File::create( path)?;
                let mut len: u64 = 0;
                let res: std::result::Result<(),String> = loop {
                    match resp.chunk().await {
                        Ok(Some(chunk)) => {
                            len += chunk.len() as u64;
                            if let Err(e) = file.write_all( &chunk) { let _ = fs::remove_file( path); return Err( e.into()) }
                        }
                        Ok(None) => break Ok(()),
                        Err(e) => break Err( e.to_string())
                    }
                };
                match res {
                    Ok(()) => { file.flush()?; return Ok(len) }
                    Err(e) => { drop(file); let _ = fs::remove_file( path); last_err = e }
                }
            }
            Ok(resp) if resp.status().is_server_error() => last_err = resp.status().to_string(),
            Ok(resp) => return Err( op_failed!("retrieving {url} failed: {}", resp.status())),
            Err(e) => last_err = error_chain( &e)
        }
    }
    Err( op_failed!("retrieving {url} failed after {MAX_ATTEMPTS} attempts: {last_err}"))
}

/// the error message including its sources (reqwest connection errors only say "error sending request" at top level)
fn error_chain (e: &dyn std::error::Error)->String {
    let mut msg = e.to_string();
    let mut src = e.source();
    while let Some(s) = src { msg.push_str( ": "); msg.push_str( &s.to_string()); src = s.source() }
    msg
}

/* #endregion HTTP helpers */
