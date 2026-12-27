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

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::{File, remove_file}, io::{BufWriter,Write}, net::SocketAddr,
    path::{Path,PathBuf}, sync::Arc, time::Duration, ffi::OsStr,
};
use axum::Json;
use tokio::process::Command;
use serde::{Serialize,Deserialize};
use chrono::{DateTime,Utc, Datelike, Timelike};
use lazy_static::lazy_static;

use odin_macro::public_struct;
use odin_build::{define_load_asset, define_load_config, pkg_cache_dir};
use odin_common::{
    BoundingBox, atan, atan2, cartesian3::Cartesian3, cartographic::Cartographic, collections::RingDeque, cos, datetime,
    fs::{EnvPathBuf, path_str_to_fname, replace_env_var_path, replace_filename, gzip_path},
    fname::FilenameBuilder,
    geo::GeoRect, json_writer::{JsonWritable,JsonWriter}, push_all_str,
    ron::{TypedCompactRon, from_typed_compact_ron, to_typed_compact_ron},
    sin, sqrt, strings::extract_json_payload_object,
    utm::UtmRect
};
use odin_action::DynDataRefAction;
use odin_actor::{info,debug};
use odin_wx::WxDataSetRequest;
use odin_dem::DemSource;
use odin_gdal::{
    Crs, FillNoDataAlg, Raster, RasterFormat, Resampling, WarpTarget, WriteOptions,
    contour::write_contour_polygons, fill_nodata_raster, read_raster, read_raster_info, warp_raster, write_raster
};

//mod fetchdem;
pub mod actor;
pub use actor::{WindActor,WindActorMsg,server_subscribe_action, server_update_action};

pub mod errors;
use errors::{Result,OdinWindError};

use crate::errors::op_failed;
pub mod service;
pub use service::WindService;

pub mod server;
pub mod server_client;

lazy_static! {
    pub static ref PKG_CACHE_DIR: PathBuf = pkg_cache_dir!();
    pub static ref WX_HRRR: Arc<String> = Arc::new( "hrrr".to_string());
}

define_load_config!{}
define_load_asset!{}

#[derive(Serialize,Deserialize,Debug)]
pub struct WindConfig {
    pub fc_duration: Duration, // the duration for which we want to compute forecasts
    pub max_forecasts: usize, // max number of forecasts to keep for each region (in ringbuffer)
    pub windninja_cmd: EnvPathBuf, // pathname for windninja executable
    pub mesh_res: f64, // WindNinja mesh resolution in meters
    pub wind_height: f64, // above ground in meters

    pub dem: DemSource, // where to get the DEM grid from
    pub dem_res: f64, // dem pixel sizes in meters
}

#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct WindRegion {
    pub name: String,
    pub bbox: GeoRect,
}

impl WindRegion {
    pub fn new (name: impl ToString, bbox: GeoRect)->Self {
        WindRegion { name: name.to_string(), bbox }
    }
}

#[derive(Debug,Serialize,Deserialize)]
pub struct AddWindClient {
    pub wn_region: WindRegion,
    pub remote_addr: SocketAddr
}

impl TypedCompactRon<'_> for AddWindClient {}

#[derive(Debug)]
pub enum SubscribeResponse {
    Add(AddWindClientResponse),
    Remove(RemoveWindClientResponse)
}

/// the response to a AddWindClient message. This is fed into the subscribe_action
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct AddWindClientResponse {
    pub wn_region: WindRegion,
    pub is_new: bool,
    pub rejection: Option<String>, // if None then client request was accepted (but region might already be monitored)

    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_addr: Option<SocketAddr> // only present when sent internally
}

impl TypedCompactRon<'_> for AddWindClientResponse {}

#[derive(Debug,Serialize,Deserialize)]
pub struct RemoveWindClient {
    pub region: Option<String>, // of region
    pub remote_addr: SocketAddr
}

impl TypedCompactRon<'_> for RemoveWindClient {}

#[derive(Debug,Serialize,Deserialize)]
pub struct RemoveWindClientResponse {
    pub region: String,
}

/// the internal data structure that represents the input data for a single WindNinja run
/// this is an aggregate of all the data we need to feed into WindNinja. It currently has a lot of overlap with Forecast (which is
/// supposed to capture the *result* of a WindNinja run) but that might change. Since we turn WnJobs into Forecasts the overlap is acceptable
#[derive(Debug)]
#[public_struct]
struct WnJob {
    region: Arc<String>, // our region name
    date: DateTime<Utc>, // the hour for which this simulation is (base + step)
    step: usize, // informal - the wx forecast steo (hourly distance to base forecast)
    mesh_res: f64, // in meters
    wind_height: f64, // above ground in meters
    wx_src: Arc<String>,
    wx_path: Arc<PathBuf>, // WindNinja wx input (HRRR)
    dem_path: Arc<PathBuf>, // WindNinja DEM input
    wn_out_basename: Arc<String>
}

impl WnJob {
    // WindNinja has a different naming convention: BigSur_07-10-2025_1900_150m_huvw.tif
    pub fn get_wn_filename (&self)->String {
        let d = &self.date;
        format!("{}_{:02}-{:02}-{:4}_{:2}{:2}_{:.0}m_huvw.tif",
            path_str_to_fname( self.region.as_str()), d.month(), d.day(), d.year(), d.hour(), d.minute(), self.mesh_res)
    }

    pub fn get_wn_path (&self, suffix: &str) -> PathBuf {
        let mut filename = self.wn_out_basename.as_ref().clone();
        filename.push_str(suffix);
        pkg_cache_dir!().join( filename)
    }

    pub fn output_files_exist (&self)->bool {
        let mut filename = self.wn_out_basename.as_ref().clone();
        let l = filename.len();

        push_all_str!( filename, huvw_grid_suffix(), ".gz");
        let mut path = pkg_cache_dir!().join( &filename);
        if !path.is_file() { return false }

        filename.truncate(l);
        push_all_str!( filename, huvw_vector_suffix(),".gz");
        replace_filename( &mut path, &filename);
        if !path.is_file() { return false }

        filename.truncate(l);
        push_all_str!( filename, huvw_contour_suffix(),".gz");
        replace_filename( &mut path, &filename);
        if !path.is_file() { return false }

        true
    }
}

/// NOTE - the wn_out_base_name has to be kept in sync with WindNinja
impl From<WnJob> for Forecast {
    fn from (wn_job: WnJob) -> Self { // this consumes the WnJob so no need to clone
        Forecast {
            region: wn_job.region,
            date: wn_job.date,
            step: wn_job.step,
            mesh_res: wn_job.mesh_res,
            wind_height: wn_job.wind_height,
            wx_model: wn_job.wx_src,
            wx_path: wn_job.wx_path,
            dem_path: wn_job.dem_path,
            wn_out_base_name: wn_job.wn_out_basename,
        }
    }
}

/// aggregate with the results of a single WindNinja run
/// this is what we distribute as updates so it has to clone efficiently (use ARCs)
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Forecast {
    // what we get from the WnJob
    pub region: Arc<String>,

    pub date: DateTime<Utc>,    // for which this simulation was computed
    pub step: usize,            // hours from forecast (HRRR) base date (0 means latest HRRR data set - indicator for confidence)

    pub mesh_res: f64,          // WindNinja mesh resolution in meters
    pub wind_height: f64,       // of WindNinja computed values - above ground in meters
    pub wx_model: Arc<String>,    // this is the request model_name() (e.g. "hrrr", "ecmwf-ifs", ..)

    pub wx_path: Arc<PathBuf>,  // the wx data this forecast is based on
    pub dem_path: Arc<PathBuf>, // the DEM data this forecast is based on

    // the primary WindNinja output file basename (huvw UTM grid). All other filenames (WGS84 grid/vec and contour) derived from here
    pub wn_out_base_name: Arc<String>, // this does *not* include the extension as we use it as the base for several products
}

impl TypedCompactRon<'_> for Forecast {}

//--- the various paths of WindNinja computed products we derive from wn_out_base_name

pub fn get_tmp_path (wn_out_base_name: &str) -> PathBuf { pkg_cache_dir!().join( format!("{}__tmp.tif", wn_out_base_name)) }

// the WindNinja huvw grid based product suffixes
pub fn huvw_wgs84_suffix ()->&'static str { "__wgs84.tif" }
pub fn huvw_grid_suffix ()->&'static str { "__grid.csv" }
pub fn huvw_vector_suffix ()->&'static str { "__vector.csv" }
pub fn huvw_contour_suffix ()->&'static str { "__contour.json" }

// the wx based product suffixes
// TODO shift __hrrr__* prefix into caller (it's the model_name())
pub fn wx_wgs84_suffix ()->&'static str { "__wgs84.tif" }

pub fn wx_10_grid_suffix ()->&'static str { "__10__grid.csv" }
pub fn wx_10_vector_suffix ()->&'static str { "__10__vector.csv" }
pub fn wx_10_contour_suffix ()->&'static str { "__10__contour.json" }

pub fn wx_80_grid_suffix ()->&'static str { "__80__grid.csv" }
pub fn wx_80_vector_suffix ()->&'static str { "__80__vector.csv" }
pub fn wx_80_contour_suffix ()->&'static str { "__80__contour.json" }

/// the full output pathname (including file) for a WindNinja *_huvw.tif output file
/// Note that WindNinja has a different naming convention than ODIN, e.g.: BigSur_07-10-2025_1900_150m_hrrr_huvw.tif
/// (it does not capture the forecast step, i.e. we could overwrite a more actual forecast)
pub fn wn_output_path (dir: &PathBuf, region: &str, date: &DateTime<Utc>, mesh_res: f64, wx_model: &str) -> PathBuf {
    let fname = format!("{}_{:02}-{:02}-{:4}_{:02}{:02}_{:.0}m_{}_huvw.tif",
                        path_str_to_fname( region),
                        date.month(), date.day(), date.year(), date.hour(), date.minute(),
                        mesh_res, wx_model);
    dir.join( fname)
}

/// the ODIN forecast step output basename (without path and filename extension), e.g. `bay_area__2026-12-20-2100z__150m__hrrr__huvw`
/// this is the common prefix for all files derived from the WindNinja output (see [ODIN filename convention](https://odin-fire.org/book/conventions.html))
pub fn get_wn_out_basename (region: &str, date: DateTime<Utc>, bbox: &BoundingBox<f64>, mesh_res: f64, wx_model: &str) -> String {
    FilenameBuilder::new()
        .push_str( region)
        .push_hmz_dtg( &date)
        .push_float_unit( mesh_res, 0, "m")
        .push_str( wx_model)
        .push_str( "huvw")
        .finish_stem()
}

impl Forecast {

    /// the WindNinja output filename for this forecast
    pub fn get_wn_output_path (&self) -> PathBuf {
        wn_output_path( &PKG_CACHE_DIR, self.region.as_str(), &self.date, self.mesh_res, self.wx_model.as_str())
    }

    // TODO is the wx_src part of the base name or do we have to mix it in explicitly?
    pub fn get_wn_path (&self, suffix: &str) -> PathBuf {
        let filename = format!("{}{}", self.wn_out_base_name.as_ref(), suffix);
        pkg_cache_dir!().join( filename)
    }

    // TODO - add grid/contour for HRRR (3km resolution)

    pub fn to_json (&self)->String {
        let mut w = JsonWriter::with_capacity(512);
        w.write_object(|w| {
            w.write_field("region", self.region.as_str());
            w.write_field("date", datetime::to_epoch_millis(self.date));
            w.write_field("step", self.step as u64);
            w.write_field("mesh", self.mesh_res);
            w.write_field("wxSrc", self.wx_model.as_ref());
            w.write_field("urlBase", self.wn_out_base_name.as_str());
        });
        w.to_string()
    }

    pub fn write_partial_json_to (&self, w: &mut JsonWriter) {
         w.write_object(|w| {
            w.write_field("date", datetime::to_epoch_millis(self.date));
            w.write_field("step", self.step as u64);
            w.write_field("mesh", self.mesh_res);
            w.write_field("wxSrc", self.wx_model.as_ref());
            w.write_field("urlBase", self.wn_out_base_name.as_str());
        })
    }
}


/// data we need before we can create WnJobs. This is only kept in the WindActor
pub struct WnJobRegion {
    pub utm_rect: UtmRect,           // the (approximated) region bbox in UTM
    pub dem_path: Arc<PathBuf>,      // pathname to respective DEM file
    pub requests: Vec<Arc<WxDataSetRequest>>,
}

/// all available forecasts for a region, plus the respective clients for that region. This is where we store Forecast results
pub struct ForecastRegion {
    pub region: Arc<String>,
    pub bbox: GeoRect,
    pub client_addrs: HashSet<SocketAddr>,
    pub forecasts: VecDeque<Forecast> // this is a ringbuffer ordered by forecast date (note we only keep the most recent forecast for each hour)
}

impl ForecastRegion {
    pub fn new (region: Arc<String>, bbox: GeoRect, max_steps: usize)->Self {
        ForecastRegion {
            region,
            bbox,
            client_addrs: HashSet::new(),
            forecasts: VecDeque::with_capacity( max_steps)
        }
    }

    pub fn add_client (&mut self, remote_addr: SocketAddr) {
        self.client_addrs.insert( remote_addr);
    }

    pub fn remove_client (&mut self, remote_addr: &SocketAddr)->bool {
        self.client_addrs.remove( remote_addr)
    }

    pub fn add_forecast (&mut self, forecast: Forecast)->Option<&Forecast> {
        let mut fcs = &mut self.forecasts;
        for i in 0..fcs.len() {
            let f = &fcs[i];
            if f.date == forecast.date  {
                if forecast.step < f.step {  // this replaces an older, now obsolete forecast for the same hour
                    fcs[i] = forecast;
                    return Some( &fcs[i])

                } else {
                    println!("ignoring dead-on-arrival forecast {:?}", forecast);
                    return None
                }
            } else if f.date > forecast.date {
                println!("inserting previously missing forecast {:?}", forecast);
                fcs.insert_into_ringbuffer(i, forecast);
                return Some(&fcs[i])
            }
        }
        // if we get here we append (and possibly drop the first forecast)
        fcs.push_to_ringbuffer( forecast);
        fcs.back()
    }

    pub fn purge_old_forecasts (&mut self, cut_off: DateTime<Utc>) {
        let mut fcs = &mut self.forecasts;

        while let Some(f) = fcs.front() {
            if f.date < cut_off {
                fcs.pop_front();
            } else {
                break;
            }
        }
    }

    pub fn has_forecasts (&self)->bool { !self.forecasts.is_empty() }
}

impl JsonWritable for ForecastRegion {
    fn write_json_to (&self, w: &mut JsonWriter) {
        w.write_object(|w| {
            w.write_field("region", self.region.as_str());
            w.write_json_field("bbox", &self.bbox);
            w.write_array_field("forecasts", |w| {
                for f in &self.forecasts {
                    f.write_partial_json_to(w);
                }
            });
        })
    }
}

/// this is the data store snapshots are based on
pub type ForecastStore = HashMap<Arc<String>,ForecastRegion>;

/// message to request action execution with the current ForecastStore
#[derive(Debug)]
pub struct ExecSnapshotAction(pub DynDataRefAction<ForecastStore>);

pub fn purge_old_forecasts (fcs: &mut ForecastStore, cut_off: DateTime<Utc>) {
    for fcr in fcs.values_mut() {
        fcr.purge_old_forecasts(cut_off);
    }

    fcs.retain( |_,fcr| { fcr.has_forecasts()} );
}

pub fn forecast_regions_to_json (fcs: &ForecastStore)->String {
    let mut  w = JsonWriter::with_capacity( fcs.len() * 1024);
    w.write_object(|w| {
        w.write_array_field("regions", |w| {
            for fcr in fcs.values() {
                fcr.write_json_to(w);
            }
        });
    });

    w.to_string()
}

//--- derived windfield product generation
// the input `raster` is the WGS84 huvw raster, either WindNinja output or wx based (10m or 80m).
// Those can come from the same file(s) using different band sets (which is the case for direct wx datasets)

/// nodata value of WindNinja huvw output
const WN_NODATA: f64 = -9999.0;

/// project the UTM huvw WindNinja output at `wn_path` into a WGS84 (EPSG:4326) grid, fill the nodata cells around
/// the edges that are caused by the projection, store it as `tgt_path` GeoTIFF and return the raster
pub fn huvw_wgs84_raster (wn_path: impl AsRef<Path>, tgt_path: impl AsRef<Path>)->Result<Raster<f32>> {
    let wn: Raster<f32> = read_raster( wn_path, &[])?;
    let mut huvw = warp_raster( &wn, &WarpTarget::new( Crs::WGS84).with_nodata( WN_NODATA))?; // this has NODATA values around edges
    fill_nodata_raster( &mut huvw, 50, 3, FillNoDataAlg::InverseDistance)?;
    write_raster( tgt_path, &huvw, &WriteOptions::gtiff().with_predictor())?;
    Ok( huvw )
}

/// warp the (HRRR compliant) wx dataset at `wx_path` into the same WGS84 grid as the `huvw` raster and compute the
/// windspeed bands for 10m and 80m (since we need them for respective contours). The result is stored as `tgt_path`
/// GeoTIFF and has [u10, v10, u80, v80, s10, s80, h] bands (h is copied from `huvw`)
pub fn wx_wgs84_raster (wx_path: impl AsRef<Path>, huvw: &Raster<f32>, tgt_path: impl AsRef<Path>)->Result<Raster<f32>> {
    let wx_path = wx_path.as_ref();
    let info = read_raster_info( wx_path)?;

    // since the wx data set can contain extra fields we have to query/check the band numbers
    // NOTE this assumes HRRR compliant grib2 band metadata
    let band = |element: &str, level: &str| info.find_band( &[("GRIB_ELEMENT", element), ("GRIB_SHORT_NAME", level)]);
    let (Some(u10), Some(v10), Some(u80), Some(v80)) = (band("UGRD","10-HTGL"), band("VGRD","10-HTGL"), band("UGRD","80-HTGL"), band("VGRD","80-HTGL")) else {
        return Err( OdinWindError::OpFailedError( format!("invalid wx dataset {wx_path:?}")))
    };

    let src: Raster<f64> = read_raster( wx_path, &[u10, v10, u80, v80])?;
    let gt = huvw.grid.geo_transform;
    let (w, s, e, n) = huvw.grid.bounds();
    let tgt = WarpTarget::new( Crs::WGS84).with_bounds( w, s, e, n).with_resolution( gt[1], gt[5]).with_resampling( Resampling::CubicSpline);
    let warped = warp_raster( &src, &tgt)?; // resampled in f64, stored as f32 (as in GDAL with f64 source and f32 target)
    if warped.grid.width != huvw.width() || warped.grid.height != huvw.height() {
        return Err( op_failed!("warped wx grid {}x{} does not match huvw grid {}x{}", warped.width(), warped.height(), huvw.width(), huvw.height()))
    }

    let mut bands: Vec<Vec<f32>> = warped.bands.iter().map( |b| b.iter().map( |v| *v as f32).collect()).collect();

    // HRRR GRIB wind components are relative to the Lambert conformal grid axes - rotate to east/north
    if has_grid_relative_winds( &info)? {
        rotate_wx_winds( &info, &warped.grid, &mut bands, &[(0,1), (2,3)])?;
    }

    // compute the wind speed bands and copy the height band from huvw
    for (ui, vi) in [(0,1), (2,3)] {
        let spd: Vec<f32> = bands[ui].iter().zip( bands[vi].iter()).map( |(u,v)| (u.powi(2) + v.powi(2)).sqrt()).collect();
        bands.push( spd);
    }
    bands.push( huvw.bands[0].clone());

    let mut band_info = warped.band_info.clone();
    band_info.resize( bands.len(), Default::default());
    let wx = Raster { grid: warped.grid, bands, band_info, metadata: Vec::new() };
    write_raster( tgt_path, &wx, &WriteOptions::new( RasterFormat::GTiff))?;
    Ok( wx )
}

/// GRIB2 datasets on projected grids (HRRR: Lambert conformal) have grid-relative UGRD/VGRD components.
/// Datasets we create ourselves from other sources (e.g. Open-Meteo GeoTIFFs in EPSG:4326 or UTM) are earth-relative
fn has_grid_relative_winds (info: &odin_gdal::RasterInfo) -> Result<bool> {
    Ok( info.format == "GRIB" && match &info.grid.crs { Some(crs) => crs.is_projected()?, None => false } )
}

/// rotate the grid-relative (u,v) band pairs (0-based band indices) of the (already warped) EPSG:4326 `grid` values
/// into earth-relative components, using the grid orientation of the `wx` source projection at each target cell center
fn rotate_wx_winds (wx: &odin_gdal::RasterInfo, grid: &odin_gdal::GeoGrid, bands: &mut [Vec<f32>], uv_bands: &[(usize,usize)]) -> Result<()> {
    let src_crs = wx.grid.crs.as_ref().ok_or( op_failed!("wx dataset has no CRS"))?;
    let dx = wx.grid.geo_transform[1] * 0.1; // small step along the source grid x-axis
    let gt = grid.geo_transform;
    let (nx, ny) = (grid.width, grid.height);

    let mut lonlats = Vec::with_capacity( nx * ny);
    for row in 0..ny {
        for col in 0..nx {
            let (c, r) = (col as f64 + 0.5, row as f64 + 0.5);
            lonlats.push( (gt[0] + c*gt[1] + r*gt[2], gt[3] + c*gt[4] + r*gt[5]) );
        }
    }
    let angles = odin_hrrr::grid_rotation_at( src_crs, &lonlats, dx)
        .map_err( |e| op_failed!("failed to compute HRRR grid rotation: {e}"))?;

    for &(ub, vb) in uv_bands {
        for i in 0..angles.len() {
            let (sin_a, cos_a) = angles[i];
            (bands[ub][i], bands[vb][i]) = odin_hrrr::rotate_to_earth_relative( bands[ub][i], bands[vb][i], sin_a, cos_a);
        }
    }
    Ok(())
}

/// create the wind field CSV file that is the basis for client side particle animation from the provided
/// WGS84 huvw `raster` using `bands` (1-based) and store it as `path`
pub fn create_grid_csv (path: &PathBuf, raster: &Raster<f32>, bands: &[usize])->Result<()> {
    info!("creating grid CSV: {:?}", path);
    write_huvw_csv_grid( raster, path, bands)?;
    gzip_path( path)?; // this stores as "*.gz" so we can delete the uncompressed version
    remove_file( path)?;
    Ok(())
}

/// create the wind vector CSV file that is the basis for client side vector display from the provided
/// WGS84 huvw `raster` using `bands` (1-based) and store it as `path`
pub fn create_vector_csv (path: &PathBuf, raster: &Raster<f32>, bands: &[usize], mesh_res: f64)->Result<()> {
    info!("creating vector CSV: {:?}", path);
    write_huvw_csv_cell_vectors( raster, path, mesh_res, bands)?;
    gzip_path( path)?; // this stores as "*.gz" so we can delete the uncompressed version
    remove_file( path)?;
    Ok(())
}

/// create the GeoJSON contour file that is the basis for client side contour (polygon) rendering from the provided
/// WGS84 huvw `raster` using `band` (1-based) and store it as `path`.
/// Contouring on the native wind grid creates angular outlines (straight segments per cell) and many small fragments,
/// hence we up-sample before contouring (2x is sufficient - higher factors increase size without visible improvement)
pub fn create_contour_json (path: &PathBuf, raster: &Raster<f32>, band: usize)->Result<()> {
    info!("creating contour JSON: {:?}", path);
    let gt = raster.grid.geo_transform;
    let crs = raster.grid.crs.clone().ok_or( op_failed!("no CRS for contour raster"))?;
    let tgt = WarpTarget::new( crs).with_resolution( gt[1] / 2.0, gt[5] / 2.0).with_resampling( Resampling::CubicSpline);
    let upsampled = warp_raster( raster, &tgt)?;
    write_windspeed_contour( &upsampled, path, band)?;
    gzip_path( path)?;
    remove_file( path)?;
    Ok(())
}

/// the bands (1-based) of a huvw raster, the w band is optional
fn huvw_bands<'a> (raster: &'a Raster<f32>, bands: &[usize])->Result<(&'a [f32], &'a [f32], &'a [f32], Option<&'a [f32]>)> {
    if bands.len() < 3 { return Err( errors::OdinWindError::OpFailedError("not enough bands for huvw grid".into())) }
    let band = |b: usize| raster.bands.get( b.wrapping_sub(1)).map( |v| v.as_slice()).ok_or( op_failed!("invalid huvw band {b}"));
    Ok( (band( bands[0])?, band( bands[1])?, band( bands[2])?, if bands.len() > 3 { Some( band( bands[3])?) } else { None }) )
}

// this is saving huvw data as a CSV grid with the wind speed components for each grid position
// it is used as input data for particle system animations
pub fn write_huvw_csv_grid<P> (raster: &Raster<f32>, path: P, bands: &[usize])->Result<()> where P: AsRef<Path> {
    let (h_band, u_band, v_band, w_band) = huvw_bands( raster, bands)?;
    let (cols, rows) = (raster.width(), raster.height());
    let a = raster.grid.geo_transform;

    let x0 = a[0];
    let cx = a[1];
    let y0 = a[3];
    let cy = a[5];

    // the w band is optional (we might only have horizontal wind components in the input dataset)
    let mut w_line: Vec<f32> = vec![0.0; cols];
    w_line[0] = 0.1; // FIXME - something in the shaders breaks if there is only one w value
    // TODO - if we don't have a w_band (HRRR) we should approximate it from the terrain slope (in windspeed dir) for the 10m level

    let mut file = File::create(path)?;
    let mut buf = BufWriter::new( file);

    write!( buf, "# nx:{}, x0:{}, dx:{}, ny:{}, y0:{}, dy:{}\n", cols, x0, cx, rows, y0, cy);
    write!( buf, "h, u, v, w, spd\n");

    for j in 0..rows {
        let row = j*cols .. (j+1)*cols;
        let (h_line, u_line, v_line) = (&h_band[row.clone()], &u_band[row.clone()], &v_band[row.clone()]);
        if let Some(w_band) = w_band { w_line.copy_from_slice( &w_band[row]); }

        for i in 0..cols {
            let h = h_line[i];
            let u = u_line[i];
            let v = v_line[i];
            let w = w_line[i];
            let spd = (u*u + v*v + w*w).sqrt();
            write!( buf, "{:.1},{:.1},{:.1},{:.1},{:.1}\n", h, u, v, w, spd);
        }
    }

    buf.flush()?;
    Ok(())
}

// return a wind speed related factor we apply to the cell size
fn cell_scale_factor (spd: f64) ->f64 {
    if spd < 2.2352       { 0.4 }  // < 5 mph
    else if spd < 4.4704  { 0.5 }  // < 10 mph
    else if spd < 6.7056  { 0.6 }  // < 15 mph
    else if spd < 8.9408  { 0.7 }  // < 20 mph
    else if spd < 13.4112 { 0.8 }  // < 30 mph
    else                  { 0.9 }  // > 30 mph
}

/// note that vector origins are in ECEF and the length is relative (to the cell size) for display purposes.
/// Note also that the input raster has to be a WGS84 grid and x- and y- resolution (cell size) should be the same
pub fn write_huvw_csv_cell_vectors<P> (raster: &Raster<f32>, path: P, mesh_res: f64, bands: &[usize])->Result<()> where P: AsRef<Path> {
    let (h_band, u_band, v_band, w_band) = huvw_bands( raster, bands)?;
    let (cols, rows) = (raster.width(), raster.height());
    let a = raster.grid.geo_transform;

    let x0 = a[0];
    let cx = a[1];
    let y0 = a[3];
    let cy = a[5];
    let cx2 = cx / 2.0;
    let cy2 = cy / 2.0;

    let mut file = File::create(path)?;
    let mut buf = BufWriter::new( file);

    write!( buf, "# length:{}\n", cols*rows);
    write!( buf, "x0, y0, z0, x1, y1, z1, spd\n");

    for j in 0..rows {
        for i in 0..cols {
            let k = j*cols + i;
            let h = h_band[k] as f64;  // TODO - does this include wind height or do we have to add it explicitly?
            let u = u_band[k] as f64;
            let v = v_band[k] as f64;
            let w = w_band.map( |w| w[k] as f64).unwrap_or(0.0);

            let spd = sqrt(u*u + v*v + w*w); // in m/s

            // the grid values are for the respective grid cell centers. There is no rotation
            let lon_deg = x0 + (cx * i as f64) + cx2; // grid point longitude (degrees)
            let lat_deg = y0 + (cy * j as f64) + cy2; // grid point latitude (degrees)
            let cp = Cartographic::from_degrees( lon_deg, lat_deg, h);
            let p: Cartesian3 = cp.into();

            // those angles are geodetic
            let alpha = atan2( v, u); // bearing
            let beta = atan2( w, sqrt( u*u + v*v)); // pitch

            // with cell size < 1000m we can just approximate geodetic as cartesian
            let s = cell_scale_factor(spd);  // relative length of vector in deg
            let d_lon = cx*s * cos(alpha);
            let d_lat = -cy*s * sin(alpha);
            let d_h = mesh_res*s * sin(beta);

            let cp1 = Cartographic::from_degrees((lon_deg + d_lon), lat_deg + d_lat, h + d_h);
            let p1: Cartesian3 = cp1.into();

            // since cell size is assumed to be > 100m we don't need decimals. These vectors are only for display
            write!( buf, "{:.0},{:.0},{:.0},{:.0},{:.0},{:.0},{:.1}\n", p.x, p.y, p.z, p1.x, p1.y, p1.z, spd);
        }
    }

    buf.flush()?;
    Ok(())
}

/// write wind speed contour polygons of `band` (1-based) in 5mph steps (one (Multi)Polygon per speed range
/// `[minSpeed,maxSpeed]`) to `path`
pub fn write_windspeed_contour<P> (raster: &Raster<f32>, path: P, band: usize) -> Result<()> where P: AsRef<Path> {
    if raster.n_bands() < 5 { return Err( errors::OdinWindError::OpFailedError("invalid input data set".into())) }
    write_contour_polygons( raster, band, 2.2352, "minSpeed", "maxSpeed", path)?; // in m/sec, 5mph steps
    Ok(())
}

//--- single step WindNinja execution

pub async fn run_wn<S: AsRef<OsStr>> (windninja_cmd: S, cache_dir: &PathBuf, wn_job: &WnJob) -> Result<()> {
    let date = &wn_job.date;
    info!("running WindNinja on forecast file {:?} for time: {}", wn_job.wx_path, date);

    let huvw_suffix = format!("_{}_huvw", wn_job.wx_src); // we have to preserve the wx model to be able to run several of them

    let mut cmd = Command::new( windninja_cmd);
    cmd
        .arg( "--mesh_resolution").arg(wn_job.mesh_res.to_string())
        .arg( "--units_mesh_resolution").arg("m")
        .arg( "--output_wind_height").arg(wn_job.wind_height.to_string())
        .arg( "--units_output_wind_height").arg("m")
        .arg( "--elevation_file").arg( wn_job.dem_path.as_os_str())
        .arg( "--vegetation").arg("trees")  // FIXME - this should be computed from landfire.gov (grass,brush,trees)
        .arg( "--initialization_method").arg("wxModelInitialization")
        .arg( "--time_zone").arg("UTC")
        .arg( "--forecast_filename").arg( wn_job.wx_path.as_os_str())  // wx model file name
        .arg( "--forecast_time").arg( &wn_forecast_time(date)) // datetime string (UTC)
        .arg( "--start_year").arg( date.year().to_string())
        .arg( "--start_month").arg( date.month().to_string())
        .arg( "--start_day").arg( date.day().to_string())
        .arg( "--start_hour").arg( date.hour().to_string())
        .arg( "--stop_year").arg( date.year().to_string())
        .arg( "--stop_month").arg( date.month().to_string())
        .arg( "--stop_day").arg( date.day().to_string())
        .arg( "--stop_hour").arg( date.hour().to_string())
        .arg( "--write_goog_output").arg( "false")
        .arg( "--write_shapefile_output").arg( "false")
        .arg( "--write_pdf_output").arg( "false")
        .arg( "--write_farsite_atm").arg( "false")
        .arg( "--write_wx_model_goog_output").arg( "false")
        .arg( "--write_wx_model_shapefile_output").arg( "false")
        .arg( "--write_wx_model_ascii_output").arg( "false")
        .arg( "--write_wx_station_kml").arg( "false")
        .arg( "--huvw_suffix").arg( huvw_suffix)
        .arg( "--write_huvw_output").arg( "true")
        //.arg( "--write_huvw_0_output").arg( "true") // this only makes sense if we need the same grid points (e.g. for diffs)
        .arg( "--diurnal_winds").arg( "true")
        .arg( "--output_path").arg( cache_dir.as_os_str());

    //println!("@@--exec WN\n{:?}\n@@--", cmd);

    execute_cmd( &mut cmd).await
}

/// note this is for WindNinja, which implicitly assumes UTC (no zone)
fn wn_forecast_time (date: &DateTime<Utc>)->String {
    format!("{:4}{:02}{:02}T{:02}0000", date.year(), date.month(), date.day(), date.hour())
}

async fn execute_cmd( cmd: &mut Command) -> Result<()> {
    debug!("executing {cmd:?}");
    cmd.kill_on_drop(true);

    match cmd.spawn() {
        Ok(mut child) => {
            match child.wait().await {
                Ok(status) => {
                    info!("{:?} completed with status {}", cmd.as_std().get_program(), status);
                    Ok(())
                }
                Err(e) => Err( OdinWindError::ExecError(e.to_string()))
            }
        }
        Err(e) => Err( OdinWindError::ExecError(e.to_string()))
    }
}
