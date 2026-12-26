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

//! the [`HotspotImporter`] for Sentinel-3 SLSTR, which imports the active fires of the near-real-time SLSTR level 2
//! fire radiative power product (`SL_2_FRP___`, produced by EUMETSAT) from the Copernicus Data Space (CDSE).
//!
//! SLSTR has dedicated fire channels (F1 at 3.7µm with a high saturation temperature, in addition to the S7 MWIR
//! channel), which allows detection during day *and* night. Each ~3min granule contains separate netCDF files for
//! several detection schemes, of which we use
//!  - `FRP_MWIR1km_standard.nc` - the reference 1km MWIR detections (S7, or F1 if S7 is saturated), day and night
//!  - `FRP_SWIR500m.nc` - 500m SWIR (S6, 2.25µm) detections, which can find smaller and hotter fires
//!
//! Since granules of an overpass become available over time (usually ~1-2h after sensing) the importer processes new
//! granules of each recent overpass on every retrieval and publishes the accumulated hotspots, until the granules
//! cover the whole overpass or the max poll duration is exceeded. We only download the netCDF files we need through
//! the CDSE OData `Nodes` API (~50-450kB per file), not the whole products.
//!
//! See the product notice and the EUMETSAT "SLSTR L2 NRT FRP Product Data Format Specification" for details.

use std::{collections::{HashMap, HashSet, VecDeque}, path::Path, sync::Arc, time::Duration};
use async_trait::async_trait;
use bit_set::BitSet;
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use futures::{FutureExt, StreamExt, stream};
use serde::{Deserialize, Serialize};
use uom::si::{f64::{Length, Power, ThermodynamicTemperature}, length::meter, power::megawatt, thermodynamic_temperature::kelvin};
use odin_common::{
    angle::{Angle180, Latitude, Longitude}, cartesian3::Cartesian3, cartographic::Cartographic,
    datetime::{self, deserialize_duration}, geo::{GeoPoint, GeoRect}
};
use odin_gdal::gdal::{
    cpl::CslStringList, raster::{Group, MDArray}, vsi::{create_mem_file, unlink_mem_file}, Dataset, DatasetOptions, GdalOpenFlags
};
use crate::{
    set_hotspot_heights, compute_footprint, CompletedOverpass, Hotspot, HotspotConfidence, HotspotImporter, HotspotList, OrbitalSatelliteInfo,
    cdse::{CdseClient, CdseProduct},
    errors::{Result, OdinOrbitalError, op_failed},
    overpass::Overpass,
    sentinel3::{get_overpass_granules, granules_cover, SLSTR_FRP, Timeliness},
};

/* #region config ****************************************************************************************************/

/// the SLSTR FRP detection schemes we can import
#[derive(Debug,Clone,Copy,PartialEq,Eq,Hash,Serialize,Deserialize)]
pub enum FrpDetection {
    /// standard 1km MWIR detections (day and night)
    Mwir1km,
    /// 500m SWIR detections
    Swir500m,
}

impl FrpDetection {
    /// the netCDF file of this detection scheme within the product
    pub fn filename (&self)->&'static str {
        match self {
            FrpDetection::Mwir1km => "FRP_MWIR1km_standard.nc",
            FrpDetection::Swir500m => "FRP_SWIR500m.nc",
        }
    }
}

/// hotspot classes of the MWIR `classification` flags (bit masks)
pub const FRP_CLASSES: [(&str,u8); 6] = [
    ("vegetation_fire", 1), ("onshore_gas_flare", 2), ("offshore_gas_flare", 4), ("volcanic", 8), ("industrial", 16), ("solar_panel", 32)
];

/// configuration of Sentinel-3 SLSTR hotspot import (`sentinel3_hotspots.ron`)
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Sentinel3HotspotConfig {
    /// optional area of interest - if not set we import the hotspots of all granules that intersect the overpass swath
    #[serde(default)]
    pub bbox: Option<GeoRect>,

    /// delay after overpass end until we first look for granules (NRT FRP granules are published ~1-2h after sensing)
    #[serde(deserialize_with="deserialize_duration")]
    pub initial_delay: Duration,

    /// interval between polls for new granules
    #[serde(deserialize_with="deserialize_duration")]
    pub poll_interval: Duration,

    /// max time after overpass end we poll for new granules. Older overpasses are only processed once (e.g. on startup)
    #[serde(deserialize_with="deserialize_duration")]
    pub max_poll_duration: Duration,

    /// max number of concurrent file downloads
    pub max_jobs: usize,

    /// the detection schemes we import
    pub detections: Vec<FrpDetection>,

    /// MWIR hotspot classes we ignore (see [`FRP_CLASSES`]). SWIR detections within the footprint of an ignored MWIR
    /// hotspot are also ignored (the SWIR scheme has no classification)
    #[serde(default)]
    pub excluded_classes: Vec<String>,

    /// SWIR detections with a higher South Atlantic Anomaly confidence [%] are ignored (radiation induced artifacts)
    pub max_saa_confidence: f64,

    /// optional DEM to set terrain heights of hotspot positions (without it positions are on the ellipsoid surface,
    /// which shows as parallax between hotspot points and their ground clamped footprints if terrain is displayed)
    #[serde(default)]
    pub dem: Option<odin_dem::DemSource>,
}

impl Sentinel3HotspotConfig {
    /// the classification bit mask of `excluded_classes`
    pub fn excluded_class_mask (&self)->Result<u8> {
        let mut mask = 0u8;
        for c in &self.excluded_classes {
            match FRP_CLASSES.iter().find( |(name,_)| name == c) {
                Some((_,m)) => mask |= m,
                None => return Err( op_failed!("unknown FRP hotspot class '{c}' (valid: {})",
                                               FRP_CLASSES.iter().map( |(n,_)| *n).collect::<Vec<_>>().join(", ")))
            }
        }
        Ok(mask)
    }
}

/* #endregion config */

/* #region FRP product data ******************************************************************************************/

/// a fire pixel of a SLSTR FRP product
#[derive(Debug,Clone)]
pub struct FrpPixel {
    pub detection: FrpDetection,
    pub lat: f64,
    pub lon: f64,
    pub date: DateTime<Utc>,
    pub frp: f64,                            // [MW]
    pub conf: Option<HotspotConfidence>,     // MWIR only (confidence class)
    pub bt: Option<f64>,                     // MWIR fire pixel brightness temperature [K]
    pub class: u8,                           // MWIR classification flags (0 if not classified)
    pub saa: Option<f64>,                    // SWIR South Atlantic Anomaly confidence [%]
    pub scan: f64,                           // effective across-track pixel size [km]
    pub track: f64,                          // effective along-track pixel size [km]
}

/// read the fire pixels of a SLSTR FRP netCDF file (e.g. `FRP_MWIR1km_standard.nc`)
pub fn read_frp_file (path: impl AsRef<Path>, detection: FrpDetection)->Result<Vec<FrpPixel>> {
    let path = path.as_ref();
    let opts = DatasetOptions { open_flags: GdalOpenFlags::GDAL_OF_MULTIDIM_RASTER, ..Default::default() };
    let ds = Dataset::open_ex( path, opts)?;
    let root = ds.root_group()?;
    let res = match detection {
        FrpDetection::Mwir1km => read_mwir( &root),
        FrpDetection::Swir500m => read_swir( &root),
    };
    res.map_err( |e| op_failed!("failed to read SLSTR FRP file {path:?}: {e}"))
}

/// read the fire pixels of SLSTR FRP netCDF data in memory. `name` is only used for a unique GDAL memory file name
pub fn read_frp_bytes (name: &str, data: Vec<u8>, detection: FrpDetection)->Result<Vec<FrpPixel>> {
    odin_gdal::silence_hdf5_current_thread(); // TODO - remove hack when GDAL NetCDF driver is updated
    let mem_path = format!("/vsimem/{name}");
    create_mem_file( &mem_path, data)?;
    let res = read_frp_file( &mem_path, detection);
    let _ = unlink_mem_file( &mem_path);
    res
}

fn read_mwir (root: &Group)->Result<Vec<FrpPixel>> {
    let lat = read_f64( root, "latitude")?;
    let n = lat.len();
    let lon = read_n( root, "longitude", n)?;
    let time = read_n( root, "time", n)?;
    let frp = read_n( root, "FRP_MWIR", n)?;
    let conf = read_n( root, "confidence_class_MWIR", n)?;
    let bt = read_n( root, "MWIR_Fire_pixel_BT", n)?;
    let class = read_n( root, "classification", n)?;
    let scan = read_n( root, "eff_across_track_pixel_size", n)?;
    let track = read_n( root, "eff_along_track_pixel_size", n)?;

    (0..n).map( |i| Ok( FrpPixel {
        detection: FrpDetection::Mwir1km,
        lat: lat[i], lon: lon[i], date: frp_time( time[i])?, frp: frp[i],
        conf: Some( match conf[i] as i64 { 2 => HotspotConfidence::High, 1 => HotspotConfidence::Medium, _ => HotspotConfidence::Low }),
        bt: Some( bt[i]), class: class[i] as u8, saa: None, scan: scan[i], track: track[i]
    })).collect()
}

fn read_swir (root: &Group)->Result<Vec<FrpPixel>> {
    let lat = read_f64( root, "latitude_SWIR_500m")?;
    let n = lat.len();
    let lon = read_n( root, "longitude_SWIR_500m", n)?;
    let time = read_n( root, "time_SWIR_500m", n)?;
    let frp = read_n( root, "FRP_SWIR_500m", n)?;
    let saa = read_n( root, "confidence_SWIR_SAA_500m", n)?;
    let scan = read_n( root, "eff_across_track_pixel_size_SWIR_500m", n)?;
    let track = read_n( root, "eff_along_track_pixel_size_SWIR_500m", n)?;

    (0..n).map( |i| Ok( FrpPixel {
        detection: FrpDetection::Swir500m,
        lat: lat[i], lon: lon[i], date: frp_time( time[i])?, frp: frp[i],
        conf: None, bt: None, class: 0, saa: Some( saa[i]), scan: scan[i], track: track[i]
    })).collect()
}

/// FRP times are microseconds since 2000-01-01T00:00:00Z
fn frp_time (us: f64)->Result<DateTime<Utc>> {
    let base = Utc.with_ymd_and_hms( 2000, 1, 1, 0, 0, 0).unwrap();
    base.checked_add_signed( TimeDelta::microseconds( us as i64)).ok_or_else( || op_failed!("invalid FRP time {us}"))
}

fn open_array<'a> (root: &'a Group, name: &str)->Result<MDArray<'a>> {
    Ok( root.open_md_array( name, CslStringList::new())? )
}

/// read the physical values (with `scale_factor` and `add_offset` applied) of a 1-dim array
fn read_f64 (root: &Group, name: &str)->Result<Vec<f64>> {
    let a = open_array( root, name)?;
    let n = a.num_elements() as usize;
    if n == 0 { return Ok( Vec::new()) }
    let scale = a.attribute("scale_factor").map( |a| a.read_as_f64()).unwrap_or(1.0);
    let offset = a.attribute("add_offset").map( |a| a.read_as_f64()).unwrap_or(0.0);
    let mut v: Vec<f64> = a.read_as::<f64>( vec![0], vec![n])?;
    if scale != 1.0 || offset != 0.0 { for x in v.iter_mut() { *x = *x * scale + offset } }
    Ok(v)
}

/// read a 1-dim array that has to have `n` elements
fn read_n (root: &Group, name: &str, n: usize)->Result<Vec<f64>> {
    let v = read_f64( root, name)?;
    if v.len() != n { return Err( op_failed!("{name} has {} instead of {n} values", v.len())) }
    Ok(v)
}

/// filter the fire pixels of a granule: drop MWIR pixels of excluded classes, SWIR pixels with a high SAA confidence
/// and SWIR pixels within the footprint of an excluded MWIR pixel (the SWIR scheme has no classification)
pub fn filter_frp_pixels (pixels: Vec<FrpPixel>, excluded_mask: u8, max_saa_confidence: f64)->Vec<FrpPixel> {
    let excluded: Vec<(Cartographic,f64)> = pixels.iter()
        .filter( |p| p.detection == FrpDetection::Mwir1km && (p.class & excluded_mask) != 0)
        .map( |p| (Cartographic::from_degrees( p.lon, p.lat, 0.0), 500.0 * p.scan.max( p.track))) // half pixel size [m]
        .collect();

    pixels.into_iter().filter( |p| match p.detection {
        FrpDetection::Mwir1km => (p.class & excluded_mask) == 0,
        FrpDetection::Swir500m => {
            if p.saa.map( |c| c > max_saa_confidence).unwrap_or(false) { return false }
            let geo = Cartographic::from_degrees( p.lon, p.lat, 0.0);
            !excluded.iter().any( |(e,r)| e.distance_to( &geo) <= *r + 250.0 * p.scan.max( p.track))
        }
    }).collect()
}

/// convert a FRP fire pixel into a [`Hotspot`]
pub fn frp_to_hotspot (p: &FrpPixel, overpass: &Overpass)->Hotspot {
    let geo = Cartographic::from_degrees( p.lon, p.lat, 0.0);
    let pos = Cartesian3::from( &geo); // height is set later if we have a DEM

    let scan_m = p.scan * 1000.0;
    let track_m = p.track * 1000.0;

    let gp = overpass.closest_track_point( &pos);
    let geo_gp = Cartographic::from( gp);
    let alpha = geo.bearing_to( &geo_gp);
    let area = compute_footprint( &pos, track_m, scan_m, -alpha);

    Hotspot {
        pos, lon: Longitude::from_degrees( p.lon), lat: Latitude::from_degrees( p.lat), area,
        scan: Length::new::<meter>( scan_m), track: Length::new::<meter>( track_m),
        rot: Angle180::from_radians( alpha), dist: Length::new::<meter>( geo_gp.distance_to( &geo)),
        date: p.date,
        conf: Some( p.conf.unwrap_or( HotspotConfidence::Medium)), // SWIR detections don't have a confidence class
        temp: p.bt.map( |t| ThermodynamicTemperature::new::<kelvin>( t)),
        frp: Some( Power::new::<megawatt>( p.frp)),
        cluster: None
    }
}

/* #endregion FRP product data */

/* #region importer **************************************************************************************************/

/// max time difference between hotspots and their overpass interval (granules can extend beyond the overpass)
const MAX_OVERPASS_TIME_DIFF: TimeDelta = TimeDelta::minutes(2);

/// max time gap between granules that still counts as complete coverage of an overpass
const MAX_GRANULE_GAP: TimeDelta = TimeDelta::seconds(10);

/// processing state of an overpass
#[derive(Default)]
struct OverpassState {
    done: HashSet<String>,   // names of processed granules
    n_found: usize,          // number of granules in the catalog
    pixels: Vec<FrpPixel>,   // filtered fire pixels of all processed granules
    attempted: bool,         // did we process this overpass at least once
    complete: bool,
}

pub struct Sentinel3HotspotImporter {
    config: Sentinel3HotspotConfig,
    sat_info: Arc<OrbitalSatelliteInfo>,
    cdse: Arc<CdseClient>,
    excluded_mask: u8,
    states: HashMap<DateTime<Utc>,OverpassState>, // keyed by overpass start
}

impl Sentinel3HotspotImporter {
    pub fn new (config: Sentinel3HotspotConfig, sat_info: Arc<OrbitalSatelliteInfo>, cdse: Arc<CdseClient>)->Result<Self> {
        if crate::sentinel3::platform_for_sat_id( sat_info.sat_id).is_none() {
            return Err( op_failed!("{} ({}) is not a Sentinel-3 satellite", sat_info.name, sat_info.sat_id))
        }
        if config.detections.is_empty() { return Err( op_failed!("no SLSTR FRP detections configured")) }
        let excluded_mask = config.excluded_class_mask()?;
        if let Some(dem) = &config.dem { dem.check().map_err( |e| op_failed!("invalid S3 hotspot DEM: {e}"))? } // reports config errors
        Ok( Sentinel3HotspotImporter { config, sat_info, cdse, excluded_mask, states: HashMap::new() })
    }

    fn too_old (&self, cop: &CompletedOverpass<HotspotList>, now: DateTime<Utc>)->bool {
        now - cop.overpass.end > TimeDelta::from_std( self.config.max_poll_duration).unwrap_or( TimeDelta::hours(6))
    }

    /// download and read the configured detection files of a granule
    async fn get_granule_pixels (cdse: &CdseClient, granule: &CdseProduct, detections: &[FrpDetection])->Result<Vec<FrpPixel>> {
        let mut pixels = Vec::new();
        for det in detections {
            let file = det.filename();
            match cdse.get_product_file( granule, file).await? {
                Some(data) => pixels.append( &mut read_frp_bytes( &format!("{}_{file}", granule.name), data, *det)?),
                None => eprintln!("SLSTR FRP granule {} has no {file}", granule.name) // older baselines
            }
        }
        Ok(pixels)
    }

    /// process the new granules of an overpass. Returns true if the hotspot list has changed
    async fn process_overpass (&mut self, cop: &mut CompletedOverpass<HotspotList>, too_old: bool)->Result<bool> {
        let overpass = cop.overpass.clone();
        let bbox = self.config.bbox.as_ref().map( |r| r.to_wsen_degrees());

        let granules = get_overpass_granules( &self.cdse, &overpass, SLSTR_FRP, Timeliness::NearRealTime, bbox).await?;
        let state = self.states.entry( overpass.start).or_default();
        state.attempted = true;
        state.n_found = granules.len();

        let new_granules: Vec<&CdseProduct> = granules.iter().filter( |g| !state.done.contains( &g.name)).collect();
        let (cdse, detections) = (&self.cdse, &self.config.detections);
        let futs: Vec<_> = new_granules.into_iter().map( |g| {
            async move { (g, Self::get_granule_pixels( cdse, g, detections).await) }.boxed() // boxed to avoid async_trait lifetime issues
        }).collect();
        let results: Vec<_> = stream::iter( futs).buffer_unordered( self.config.max_jobs.max(1)).collect().await;

        let state = self.states.get_mut( &overpass.start).unwrap();
        let mut changed = false;
        for (g, res) in results {
            match res {
                Ok(pixels) => {
                    state.done.insert( g.name.clone());
                    state.pixels.extend( filter_frp_pixels( pixels, self.excluded_mask, self.config.max_saa_confidence));
                    changed = true;
                }
                Err(e) => eprintln!("SLSTR FRP import of {} failed: {e}", g.name) // retried on next poll
            }
        }

        let all_done = granules.iter().all( |g| state.done.contains( &g.name));
        state.complete = too_old || (all_done && granules_cover( &granules, overpass.start, overpass.end, MAX_GRANULE_GAP));

        // note we only publish lists if we got granules - an overpass without granules has no data (not "no hotspots")
        if changed || (cop.data.is_none() && state.complete && !state.done.is_empty()) {
            let bbox = self.config.bbox.as_ref();
            let (t0, t1) = (overpass.start - MAX_OVERPASS_TIME_DIFF, overpass.end + MAX_OVERPASS_TIME_DIFF);
            let hotspots: Vec<Hotspot> = state.pixels.iter()
                .filter( |p| p.date >= t0 && p.date <= t1)
                .filter( |p| bbox.map( |r| r.contains_point( &GeoPoint::from_lon_lat_degrees( p.lon, p.lat))).unwrap_or(true))
                .map( |p| frp_to_hotspot( p, &overpass))
                .collect();

            let progress = Some( (state.done.len(), Some( state.n_found)));
            let mut hsl = HotspotList::new( &overpass, hotspots).with_status( state.complete, progress);
            if let Some(dem) = &self.config.dem { // after HotspotList::new since clusters are computed on the ellipsoid
                if let Err(e) = set_hotspot_heights( &mut hsl.hotspots, dem).await { eprintln!("failed to set S3 hotspot heights: {e}") }
            }
            cop.data = Some( hsl);
            return Ok(true)
        }
        Ok(false)
    }
}

#[async_trait]
impl HotspotImporter for Sentinel3HotspotImporter {
    async fn import_hotspots (&mut self, _n_days: usize, cops: &mut VecDeque<CompletedOverpass<HotspotList>>)->Result<BitSet> {
        let now = datetime::utc_now();
        let mut retrieved = BitSet::new();
        let delay = TimeDelta::from_std( self.config.initial_delay).unwrap_or( TimeDelta::hours(1));

        for (i, cop) in cops.iter_mut().enumerate() {
            if self.is_complete( cop) || now < cop.overpass.end + delay { continue }
            let too_old = self.too_old( cop, now);
            match self.process_overpass( cop, too_old).await {
                Ok(true) => { retrieved.insert(i); }
                Ok(false) => {}
                Err(e) => eprintln!("SLSTR hotspot import for {} overpass {} failed: {e}", self.sat_info.name, cop.overpass.start)
            }
        }

        let starts: HashSet<DateTime<Utc>> = cops.iter().map( |c| c.overpass.start).collect();
        self.states.retain( |k,_| starts.contains( k)); // forget overpasses that were dropped
        Ok(retrieved)
    }

    fn last_reported (&self)->DateTime<Utc> { DateTime::<Utc>::MIN_UTC } // each overpass is processed separately

    fn get_download_schedule (&self, overpass_end: DateTime<Utc>)->DateTime<Utc> {
        overpass_end + TimeDelta::from_std( self.config.initial_delay).unwrap_or( TimeDelta::hours(1))
    }

    /// note that SLSTR acquires FRP data during day and night, i.e. we process ascending and descending overpasses.
    /// Old overpasses are processed once (e.g. on startup) since FRP granules are small
    fn is_complete (&self, cop: &CompletedOverpass<HotspotList>)->bool {
        match self.states.get( &cop.overpass.start) {
            Some(s) => s.complete || (s.attempted && self.too_old( cop, datetime::utc_now())),
            None => false
        }
    }

    fn retry_interval (&self)->TimeDelta { TimeDelta::from_std( self.config.poll_interval).unwrap_or( TimeDelta::minutes(15)) }

    fn max_retry_duration (&self)->TimeDelta {
        TimeDelta::from_std( self.config.max_poll_duration.saturating_sub( self.config.initial_delay)).unwrap_or( TimeDelta::hours(5))
    }

    fn covers_previous_overpasses (&self)->bool { false }

    /// complete cached lists are not processed again. Incomplete ones are shown until they are re-processed
    fn restore (&mut self, cop: &CompletedOverpass<HotspotList>)->bool {
        if let Some(hs) = &cop.data {
            if hs.complete {
                let state = self.states.entry( cop.overpass.start).or_default();
                state.attempted = true;
                state.complete = true;
                state.n_found = hs.progress.and_then( |(_,n)| n).unwrap_or(0);
            }
        }
        true
    }

    fn import_initially (&self)->bool { false } // granule downloads of all completed overpasses can take a while
}

/* #endregion importer */
