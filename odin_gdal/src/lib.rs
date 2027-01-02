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

pub mod errors;
pub mod apps;
pub mod warp;
pub mod contour;
pub mod grid;
pub mod dem;
pub mod geods;
pub mod geods_srv;
pub mod wms_srv;
pub mod cmap;
pub mod colorize;
pub mod draw;
pub mod viewshed;
pub mod truecolor;

use lazy_static::lazy_static;
use static_init::{constructor};
use std::{
    collections::HashMap, ffi::{CStr, CString}, fs::{self,File}, marker::PhantomData, ops::{Fn, Index, Sub},
    path::{Path,PathBuf}, ptr::{null, null_mut}, sync::Mutex, io::Write, ops::Range
};
use libc::{c_void,c_char,c_uint, c_int};
use trait_set::trait_set;
use clap::ValueEnum;
use tdigest::TDigest;

// the gdal crate is an implementation detail of odin_gdal - its types must not be part of the API that is used by other
// crates (see doc/odin_gdal.md "GDAL version support and migration strategy")
use gdal::{
    self, Driver, DriverManager, Metadata, MetadataEntry, Dataset, GeoTransform, GeoTransformEx, DatasetOptions, GdalOpenFlags,
    cpl::CslStringList,
    raster::{GdalType, GdalDataType, RasterBand, Buffer, RasterCreationOptions, ColorEntry, ColorTable, PaletteInterpretation},
    spatial_ref::{CoordTransform, CoordTransformOptions, SpatialRef},
    errors::{GdalError,CplErrType},
};

use gdal_sys::{self,
    CPLErr, CPLErrorReset, GDALGetDefaultRAT, GDALRATGetColumnCount, GDALRATGetRowCount,
    GDALRATFieldType,GDALRATGetValueAsString, GDALRATGetValueAsDouble, GDALRATGetValueAsInt,
    GDALFillNodata, GDALRasterAttributeTableH, GDALRATFieldType::GFT_String, GDALRATGetTypeOfCol,
    OGRErr, OSRExportToWkt, OSRNewSpatialReference, OSRSetFromUserInput
};
use geo::{Coord, Rect};

use odin_build::{pkg_cache_dir, define_load_config};
use odin_common::{
    BoundingBox, IndexBounds2D,
    fs::{existing_non_empty_file_from_path,get_filename_extension},
    geo::{GeoPoint, GeoRect}, macros::if_let, num_type::NumericType, ranges::LinearRange,
    utm::{UtmZone, geo_to_utm_zone, naive_utm_zone, utm_zone}
};
use crate::errors::{Result,misc_error, last_gdal_error, OdinGdalError, gdal_error, map_gdal_error, op_failed};

lazy_static! {
    pub static ref CACHE_DIR: PathBuf = { pkg_cache_dir!() };

    // note that we can't automatically populate this by iterating over DriverManager since some
    // drivers use the same file extension
    static ref EXT_MAP: HashMap<&'static str, &'static str> = HashMap::from( [ // file extension -> driver short name
        //-- well known raster drivers
        ("tif", "GTiff"),
        ("tiff", "GTiff"),

        ("png", "PNG"),
        ("webp", "WEBP"),
        ("nc", "netCDF"),
        ("grib2", "GRIB"),

        //--- vector drivers
        ("json", "GeoJSON"),
        ("geojson", "GeoJSON"),
        ("ndjson", "GeoJSONSeq"),
        ("csv", "CSV"),
        ("gpx", "GPX"),
        ("kml", "KML"),
        ("svg", "SVG"),
        ("pdf", "PDF"),
        ("shp", "ESRI Shapefile"),

        //... and many more to follow (see http://gdal.org/drivers
    ]);

    pub static ref DCAP_CREATECOPY: CString = CString::new("DCAP_CREATECOPY").unwrap();
    pub static ref DCAP_CREATE: CString = CString::new("DCAP_CREATE").unwrap();

    pub static ref MEM: CString = CString::new("MEM").unwrap();
    pub static ref GTIFF: CString = CString::new("GTiff").unwrap();
    pub static ref EMPTY: CString = CString::new("").unwrap();
}

/// use this to protect non-threadsafe GDAL operations
static GLOB_GDAL_MUTEX: Mutex<usize> = Mutex::new(0);

define_load_config!{}

/// process wide GDAL settings (`gdal.ron`), which are applied when this crate is loaded (before `main`)
#[derive(serde::Deserialize,Debug,Clone)]
pub struct GdalConfig {
    /// max size of the GDAL raster block cache (`GDAL_CACHEMAX`). None keeps the GDAL default (5% of RAM). Note the
    /// cache holds blocks of all open datasets (e.g. tiles of written GeoTIFFs until they are closed), i.e. large
    /// caches can cause memory spikes in servers
    #[serde(default)]
    pub cache_max: Option<GdalCacheMax>,

    /// default number of threads GDAL uses internally (`GDAL_NUM_THREADS`) if an operation does not specify it
    /// explicitly. Default is 1. None keeps the GDAL default, which means all CPUs for some drivers (esp. JPEG2000
    /// decoding of Sentinel-2 data). Multi-threaded JPEG2000 block reads are not safe in processes that concurrently
    /// write other rasters (GDAL block cache defect, observed as SIGSEGV in `GDALRasterBand::UnreferenceBlock`).
    /// ODIN functions that benefit from threads (e.g. COG and overview creation) set their thread count explicitly
    #[serde(default="default_num_threads")]
    pub num_threads: Option<u32>,

    /// number of threads the OpenJPEG codec uses to decode a JPEG2000 image or block (`OPJ_NUM_THREADS`), e.g. for
    /// Sentinel-2 L1C tiles. Default is 4. These threads are internal to OpenJPEG and do not use the GDAL block cache,
    /// i.e. they are safe with `num_threads: Some(1)` (8 threads decode a 10980x10980 TCI tile in 2.3s, 1 thread in
    /// 12.2s). None leaves the decoder thread count to GDAL, i.e. `num_threads`
    #[serde(default="default_jp2_decode_threads")]
    pub jp2_decode_threads: Option<u32>,
}

fn default_num_threads ()->Option<u32> { Some(1) }
fn default_jp2_decode_threads ()->Option<u32> { Some(4) }

impl Default for GdalConfig {
    fn default ()->Self {
        GdalConfig { cache_max: None, num_threads: default_num_threads(), jp2_decode_threads: default_jp2_decode_threads() }
    }
}

/// GDAL block cache size specification
#[derive(serde::Deserialize,Debug,Clone,Copy,PartialEq)]
pub enum GdalCacheMax {
    Mb(u64),      // absolute size in megabytes
    Percent(f64), // percentage of physical RAM
}

impl GdalCacheMax {
    /// the GDAL_CACHEMAX config option value (GDAL interprets values below 100000 as megabytes, otherwise as bytes)
    pub fn spec (&self)->String {
        match self {
            GdalCacheMax::Mb(mb) => if *mb < 100_000 { mb.to_string() } else { (mb * 1024 * 1024).to_string() },
            GdalCacheMax::Percent(p) => format!("{}%", p.clamp( 0.0, 100.0))
        }
    }
}

/// apply a GdalConfig. Explicit GDAL_CACHEMAX, GDAL_NUM_THREADS and OPJ_NUM_THREADS environment variables take
/// precedence over the config values. This has to be called before GDAL allocates its block cache, i.e. before any
/// raster IO, and while the process is still single threaded since it sets the (process) environment variable
/// OPJ_NUM_THREADS (normally it is called from our crate initializer)
pub fn apply_gdal_config (config: &GdalConfig) {
    if let Some(cache_max) = &config.cache_max {
        if std::env::var("GDAL_CACHEMAX").is_err() {
            if let Err(e) = gdal::config::set_config_option( "GDAL_CACHEMAX", &cache_max.spec()) {
                odin_common::report_config_error( format!("failed to set GDAL_CACHEMAX to {}: {e}", cache_max.spec()));
            }
        }
    }
    if let Some(n) = config.num_threads {
        if std::env::var("GDAL_NUM_THREADS").is_err() {
            if n == 0 {
                odin_common::report_config_error( "invalid gdal.ron num_threads: 0 (has to be > 0)".to_string());
            } else if let Err(e) = gdal::config::set_config_option( "GDAL_NUM_THREADS", &n.to_string()) {
                odin_common::report_config_error( format!("failed to set GDAL_NUM_THREADS to {n}: {e}"));
            }
        }
    }
    if let Some(n) = config.jp2_decode_threads {
        if std::env::var("OPJ_NUM_THREADS").is_err() {
            if n == 0 {
                odin_common::report_config_error( "invalid gdal.ron jp2_decode_threads: 0 (has to be > 0)".to_string());
            } else {
                // GDAL only leaves the OpenJPEG thread count to the codec if this env var is set (it is not a GDAL
                // config option). SAFETY: see function doc - called before other threads are started
                unsafe { std::env::set_var( "OPJ_NUM_THREADS", n.to_string()) }
            }
        }
    }
}

/// set a GDAL configuration option that only applies to (virtual) file paths starting with `path_prefix`, e.g.
/// `set_path_option( "/vsis3/sentinel-s2-l1c/", "AWS_NO_SIGN_REQUEST", "YES")`. This is preferable to global config
/// options if different remote sources need different settings (e.g. credentials or regions)
pub fn set_path_option (path_prefix: &str, key: &str, value: &str)->Result<()> {
    let c_prefix = CString::new( path_prefix)?;
    let c_key = CString::new( key)?;
    let c_value = CString::new( value)?;
    unsafe { gdal_sys::VSISetPathSpecificOption( c_prefix.as_ptr(), c_key.as_ptr(), c_value.as_ptr()); }
    Ok(())
}

/// enable and reset the GDAL network statistics for /vsicurl/, /vsis3/ etc. (process global)
pub fn reset_network_stats ()->Result<()> {
    gdal::config::set_config_option( "CPL_VSIL_NETWORK_STATS_ENABLED", "YES")?;
    unsafe { gdal_sys::VSINetworkStatsReset(); }
    Ok(())
}

/// the GDAL network statistics as JSON string (see `VSINetworkStatsGetAsSerializedJSON`). Requires a prior
/// [`reset_network_stats`] call to enable statistics
pub fn get_network_stats ()->String {
    unsafe {
        let p = gdal_sys::VSINetworkStatsGetAsSerializedJSON( null_mut());
        if p.is_null() { return String::new() }
        let s = CStr::from_ptr( p).to_string_lossy().into_owned();
        gdal_sys::VSIFree( p as *mut c_void);
        s
    }
}

#[constructor(0)]
extern "C" fn _initialize_gdal() {
    gdal::config::set_error_handler(no_error_output);

    // initialize libhdf5 and look up H5Eset_auto2 while we are still single threaded. HDF5 library initialization is
    // not thread safe, i.e. doing this on first use races with the first HDF5 call of the GDAL netCDF driver in other
    // threads (observed as SIGSEGV in H5D_init)
    std::sync::LazyLock::force( &H5E_SET_AUTO);

    // gdal.ron is optional, but if there is one it has to be valid. Panics would abort the process (we are not in main yet)
    let res = std::panic::catch_unwind( || load_config::<GdalConfig>( "gdal.ron"));
    match res {
        Ok(Ok(config)) => apply_gdal_config( &config),
        Ok(Err(odin_build::OdinBuildError::ResourceNotFoundError(_))) => apply_gdal_config( &GdalConfig::default()),
        Ok(Err(e)) => odin_common::report_config_error( format!("invalid gdal.ron: {e}")),
        Err(_) => odin_common::report_config_error( "loading gdal.ron failed"),
    }
}

fn no_error_output (cpl_et: CplErrType, ec: i32, msg: &str) {}

/// Note that filename extension has to be lower case
pub fn get_driver_name_for_filename (filename: &str) -> Option<&'static str> {
    get_filename_extension(filename).and_then( |ext| EXT_MAP.get( ext)).map(|v| &**v)
}

/// Note that filename extension has to be lowercase
pub fn get_driver_name_for_extension (ext: &str) -> Option<&'static str> {
    EXT_MAP.get( ext).map(|v| &**v)
}

// the reverse lookup
pub fn get_extension_for_driver_name( driver_name: &str)->Option<&'static str> {
    for (k,v) in EXT_MAP.iter() {
        if *v == driver_name { return Some(*k) }
    }
    None
}

pub fn get_gtiff_driver ()->gdal::Driver {
    DriverManager::get_driver_by_name("GTiff").unwrap() // safe to unwrap - GTiff is a builtin GDAL driver
}

pub fn is_gtiff_driver (driver: &gdal::Driver)->bool {
    driver.short_name() == "GTiff"
}

pub fn is_tiff_ext(ext: &str)->bool {
    ext == "tif" || ext == "tiff"
}

pub fn get_mem_driver ()->gdal::Driver {
    DriverManager::get_driver_by_name("MEM").unwrap() // safe to unwrap - MEM is a builtin GDAL driver
}

/// Note that filename extension has to be lowercase
pub fn get_driver_from_filename (filename: &str) -> Option<gdal::Driver> {
    get_filename_extension(filename)
        .and_then( |ext| EXT_MAP.get( ext))
        .and_then( |n| DriverManager::get_driver_by_name(&**n).ok())
}

pub fn get_driver_from_path<P: AsRef<Path>> (path: P)->Option<gdal::Driver> {
    let ext = path.as_ref().extension()?.to_str()?;
    get_driver_for_extension(ext)
}

pub fn get_driver_for_extension (ext: &str) -> Option<gdal::Driver> {
    get_driver_name_for_extension(ext).and_then(|n| get_driver_by_name(n))
}

pub fn get_driver_by_name (driver_name: &str)->Option<gdal::Driver> {
    DriverManager::get_driver_by_name( driver_name).ok()
}

pub fn driver_supports_create (driver: &gdal::Driver)->bool {
    let res = driver.metadata_item( "DCAP_CREATE", "");
    res.is_some()
}

pub fn driver_supports_create_copy (driver: &gdal::Driver)->bool {
    let res = driver.metadata_item( "DCAP_CREATECOPY", "");
    res.is_some()
}

pub fn pc_char_to_string (pc_char: *const c_char) -> String {
    let cstr = unsafe { CStr::from_ptr(pc_char) };
    String::from_utf8_lossy(cstr.to_bytes()).to_string()
}

pub fn ok_true <F> (cond: bool, err: F) -> Result<()> where F: FnOnce()->String {
    if cond { Ok(()) } else { Err( OdinGdalError::MiscError(err())) }
}

pub fn ok_not_zero <F> (res: c_int, err: F) -> Result<()> where F: FnOnce()->String {
    if res != 0 { Ok(()) } else {  Err( OdinGdalError::MiscError(err())) }
}

pub fn ok_non_null <R,F> (ptr: *const R, err: F) -> Result<*const R>  where F: FnOnce()->String {
    if ptr != null() { return Ok(ptr) } else {  Err(OdinGdalError::MiscError(err())) }
}

pub fn ok_mut_non_null <R,F> (ptr: *mut R, err: F) -> Result<*mut R>  where F: FnOnce()->String {
    if ptr != null_mut() { return Ok(ptr) }  else {  Err(OdinGdalError::MiscError(err())) }
}

pub fn ok_ce_none (res: CPLErr::Type) -> Result<()> {
    if res == CPLErr::CE_None { return Ok(()) } else { Err(last_gdal_error()) }
}

pub fn gdal_badarg(details: String) -> GdalError {
    GdalError::BadArgument(details)
}

/// this is mostly here so that we don't directly call gdal functions from clients
pub fn open_dataset<P: AsRef<Path>> (path: P) -> Result<Dataset> {
    Ok( Dataset::open(path)? )
}

pub fn open_dataset_for_update<P:AsRef<Path>> (path: P)->Result<Dataset> {
    let dso = DatasetOptions {
        open_flags: GdalOpenFlags::GDAL_OF_UPDATE,
        allowed_drivers: None,
        open_options: None,
        sibling_files: None
    };
    Ok( Dataset::open_ex(path, dso)? )
}

// here to avoid direct calls of gdal functions outside of odin_gdal
pub fn get_rasterband<'a>( ds: &'a Dataset, band_no: usize)->Result<RasterBand<'a>> {
    Ok( ds.rasterband(band_no)? )
}

/// run the provided closure with the global GDAL error handler disabled. Note this does not
/// change the return value but prevents GDAL from printing errors and warnings to the console
pub fn run_quiet<T,F> (f: F)->Result<T> where F: Fn()->Result<T> {
    let lock = GLOB_GDAL_MUTEX.lock().unwrap();
    unsafe { gdal_sys::CPLPushErrorHandler( Some(gdal_sys::CPLQuietErrorHandler)); }
    let result = f();
    unsafe { gdal_sys::CPLPopErrorHandler(); }
    result
}

// some NetCDF files (e.g. GoesR data sets) cause error messages printed to the console if
// the SRS does not conform to CF-1. If the dataset still works correctly (e.g. because
// we explicitly do coordinate transformation) use this function to open the Dataset without
// annoying console output
pub fn quiet_nc_dataset( nc_path: impl AsRef<Path>, var_name: &str) -> Result<Dataset> {
    let path = format!("NETCDF:{:?}:{:?}", nc_path.as_ref(), var_name);

    // work around the "Unhandled X/Y axis unit rad. SRS will ignore axis unit and be likely wrong" warning
    /* does not work
    let dso = DatasetOptions {
        open_flags: GdalOpenFlags::GDAL_OF_READONLY,
        allowed_drivers: None,
        open_options: Some( &["IGNORE_XY_AXIS_NAME_CHECKS=YES"] ),
        sibling_files: None
    };
    Ok( Dataset::open_ex(path, dso)? )
    */

    run_quiet( move || Ok( Dataset::open(&path)? ) )
}

pub fn nc_dataset( nc_path: impl AsRef<Path>, var_name: &str) -> Result<Dataset> {
    let path = format!("NETCDF:{:?}:{:?}", nc_path.as_ref(), var_name);
    Ok( Dataset::open(&path)? )
}

pub fn to_csl_string_list (strings: &Vec<String>) -> Result<Option<CslStringList>> {
    if ! strings.is_empty() { // don't allocate if there is nothing to convert
        let mut co_list =  CslStringList::new();
        for s in strings {
            co_list.add_string(s.as_str())?;
        }
        Ok(Some(co_list))
    } else {
        Ok(None)
    }
}

pub fn get_default_create_opts_from_filename (filename: &str)->RasterCreationOptions {
    if filename.ends_with(".tif") || filename.ends_with(".gtiff") {
        get_gtiff_create_opts()
    } else {
        no_create_opts()
    }
}

pub fn get_gtiff_create_opts ()->RasterCreationOptions {
    RasterCreationOptions::from_iter( ["COMPRESS=DEFLATE", "PREDICTOR=2"])
}

pub fn no_create_opts ()->RasterCreationOptions {
    RasterCreationOptions::new()
}

#[macro_export]
macro_rules! gdal_badarg {
    ($msg: literal) => {
        gdal_badarg(format!($msg))
    };

    ($fmt_str: literal , $($arg:expr),+) => {
        gdal_badarg(format!($fmt_str, $($arg),+))
    }
}

pub fn new_geotransform (x_upper_left: f64, x_resolution: f64, row_rotation: f64,
                         y_upper_left: f64, col_rotation: f64, y_resolution: f64) -> GeoTransform {
    [x_upper_left,x_resolution,row_rotation,y_upper_left,col_rotation,y_resolution]
}

pub fn geotransform_from_bbox (bbox: Rect<f64>, x_resolution: f64, y_resolution: f64) -> GeoTransform {
    new_geotransform(bbox.min().x, x_resolution,0.0,
                     bbox.max().y, 0.0, y_resolution)
}

//--- SpatialRef based coordinate transformations

pub fn bounds_center (x_min: f64, y_min: f64, x_max: f64, y_max: f64) -> (f64,f64) {
    let x_center = (x_min + x_max) / 2.0;
    let y_center = (y_min + y_max) / 2.0;
    (x_center, y_center)
}

pub fn transform_point_2d (transform: &CoordTransform, x: f64, y: f64) -> Result<(f64,f64)> {
    let mut ax: [f64;1] = [x];
    let mut ay: [f64;1] = [y];
    let mut az: [f64;0] = [];

    transform.transform_coords(&mut ax, &mut ay, &mut az)?;
    Ok((ax[0],ay[0]))
}

pub fn geo_bbox_to_utm (bbox: &BoundingBox<f64>, interior:  bool) -> (BoundingBox<f64>,UtmZone) {
    let ll_geo = GeoPoint::from_lon_lat_degrees( bbox.west, bbox.south);
    let lr_geo = GeoPoint::from_lon_lat_degrees( bbox.east, bbox.south);
    let ul_geo = GeoPoint::from_lon_lat_degrees( bbox.west, bbox.north);
    let ur_geo = GeoPoint::from_lon_lat_degrees( bbox.east, bbox.north);

    let center_geo = GeoPoint::from_lon_lat(
        (ll_geo.longitude() + lr_geo.longitude()) / 2.0,
        (ll_geo.latitude() + ul_geo.latitude()) / 2.0
    );

    let zone = naive_utm_zone( &center_geo);

    let ll_utm = geo_to_utm_zone(&ll_geo, zone).unwrap();
    let ul_utm = geo_to_utm_zone(&ul_geo, zone).unwrap();
    let lr_utm = geo_to_utm_zone(&lr_geo, zone).unwrap();
    let ur_utm = geo_to_utm_zone(&ur_geo, zone).unwrap();

    let (west, east) = if interior {
        ( ll_utm.easting.max( ul_utm.easting), lr_utm.easting.min( ur_utm.easting) )
    } else {
        ( ll_utm.easting.min( ul_utm.easting), lr_utm.easting.max( ur_utm.easting) )
    };
    (BoundingBox {west, south: ll_utm.northing, east, north: ul_utm.northing}, zone)
}

pub fn transform_geo_to_utm_bounds (west_deg: f64, south_deg: f64, east_deg: f64, north_deg: f64,
                                       interior:  bool, utm_zone: Option<u32>, is_south: bool) -> Result<(f64,f64,f64,f64,u32)> {
    let s_srs = srs_epsg_4326(); // axis order is lat,lon, uom: degrees

    let (t_srs,zone) = if let Some(zone) = utm_zone {
        let zone_base = if is_south { 32700 } else { 32600 };
        (srs_epsg( zone_base + zone)?, zone)
    } else {
        let (lon_center,lat_center) = bounds_center(west_deg,south_deg,east_deg,north_deg);
        srs_utm_from_lon_lat(lon_center, lat_center, utm_zone)?
    };

    //let transform = CoordTransform::new(&s_srs, &t_srs)?;
    let mut ct_options = CoordTransformOptions::new()?;
    ct_options.desired_accuracy( 0.0);
    ct_options.set_ballpark_allowed(false);
    let transform = CoordTransform::new_with_options(&s_srs, &t_srs, &ct_options)?;

    let (x_ll,y_ll) = transform_point_2d( &transform, south_deg, west_deg)?;
    let (x_lr,y_lr) = transform_point_2d( &transform, south_deg, east_deg)?;
    let (x_ul,y_ul) = transform_point_2d( &transform, north_deg, west_deg)?;
    let (x_ur,y_ur) = transform_point_2d( &transform, north_deg, east_deg)?;

    if interior {
        Ok( (x_ll.max(x_ul),  y_ll.max(y_lr), x_lr.min(x_ur), y_ul.min(y_ur), zone) )
    } else {
        Ok( (x_ll.min(x_ul),  y_ll.min(y_lr), x_lr.max(x_ur), y_ul.max(y_ur), zone) )
    }
}

pub fn transform_utm_to_geo_bounds (west_m: f64, south_m: f64, east_m: f64, north_m: f64, interior: bool, utm_zone: u32, is_south: bool) -> Result<(f64,f64,f64,f64)> {
    let zone_base = if is_south { 32700 } else { 32600 };
    let s_srs = srs_epsg( zone_base + utm_zone)?;
    let t_srs = srs_epsg_4326();

    let mut ct_options = CoordTransformOptions::new()?;
    ct_options.desired_accuracy( 0.0);
    ct_options.set_ballpark_allowed(false);
    let transform = CoordTransform::new_with_options(&s_srs, &t_srs, &ct_options)?;

    let (y_ll,x_ll) = transform_point_2d( &transform, west_m, south_m)?;
    let (y_lr,x_lr) = transform_point_2d( &transform, east_m, south_m)?;
    let (y_ul,x_ul) = transform_point_2d( &transform, west_m, north_m)?;
    let (y_ur,x_ur) = transform_point_2d( &transform, east_m, north_m)?;

    if interior {
        Ok( (x_ll.max(x_ul),  y_ll.max(y_lr), x_lr.min(x_ur), y_ul.min(y_ur)) )
    } else {
        Ok( (x_ll.min(x_ul),  y_ll.min(y_lr), x_lr.max(x_ur), y_ul.max(y_ur)) )
    }
}

// watch out - if source or target are geographic we might have to swap axis order
// (we don't want to change axis_mapping_strategy in the provided SpatialRefs though)
// TODO - round trips between epsg:4326 and UTM produce differing results also in lat/northing, find out why
pub fn transform_bounds_2d (s_srs: &SpatialRef, t_srs: &SpatialRef,
                            x_min: f64, y_min: f64,
                            x_max: f64, y_max: f64,
                            opt_densify_pts: Option<i32>) -> Result<(f64,f64,f64,f64)> {

    let s_is_geo = s_srs.is_geographic();
    let t_is_geo = t_srs.is_geographic();

    let mut bounds: [f64;4] = if s_is_geo && !t_is_geo { [y_min,x_min,y_max,x_max] } else { [x_min,y_min,x_max,y_max] };
    let densify_pts: i32 = if let Some(dp) = opt_densify_pts { dp } else { 21 }; // default recommended by GDAL OCTTransformBounds doc

    let mut ct_options = CoordTransformOptions::new()?;
    ct_options.desired_accuracy( 0.0);
    ct_options.set_ballpark_allowed(false);

    //CoordTransform::new(s_srs,t_srs)
    CoordTransform::new_with_options(s_srs,t_srs, &ct_options)
        .and_then( |transform| transform.transform_bounds(&mut bounds, densify_pts))
        .map_err(|e| {
            gdal_error(e)})
        .and_then( |a| {
            let ta = if t_is_geo && !s_is_geo { (a[1], a[0], a[3], a[2]) } else { (a[0], a[1], a[2], a[3]) };
            Ok(ta)
        })
}

/* #region well known SpatialRefs *********************************************************************************/

pub fn srs_lon_lat () -> SpatialRef { SpatialRef::from_epsg(4326).unwrap() }
pub fn srs_epsg_4326 () -> SpatialRef { SpatialRef::from_epsg(4326).unwrap() }

pub fn srs_utm_10_n() -> SpatialRef { SpatialRef::from_epsg(32610).unwrap() } // US Pacific coast (north west  CA)
pub fn srs_utm_11_n() -> SpatialRef { SpatialRef::from_epsg(32611).unwrap() } // south/east CA, east WA, east OR, west ID, west MT, west AZ, NV
pub fn srs_utm_12_n() -> SpatialRef { SpatialRef::from_epsg(32612).unwrap() } // UT, AZ, east ID, central MT, west WY, west CO, west NM
pub fn srs_utm_13_n() -> SpatialRef { SpatialRef::from_epsg(32613).unwrap() } // east MT, east WY, CO, NM, west ND, west SD

pub fn srs_epsg (utm_zone: u32) -> Result<SpatialRef> {
    Ok(SpatialRef::from_epsg(utm_zone)?)
}

pub fn srs_utm_n (zone: u32) -> Result<SpatialRef> {
    Ok(SpatialRef::from_epsg(32600 + zone)?)
}

pub fn srs_utm_s (zone: u32) -> Result<SpatialRef> {
    Ok(SpatialRef::from_epsg(32700 + zone)?)
}

pub fn srs_utm_from_lon_lat (lon_deg: f64, lat_deg: f64, opt_zone: Option<u32>) -> Result<(SpatialRef,u32)> { // TODO - use Longitude,Latitude
    let utm_zone = if let Some(zone) = opt_zone {
        if zone <= 60 { zone } else {
            return Err(misc_error(format!("invalide UTM zone: {}", zone)));
        }
    } else {
		let geo_point = GeoPoint::from_lon_lat_degrees(lon_deg, lat_deg);
        utm_zone( &geo_point)
    };

    let epsg_base = if lat_deg < 0.0 { 32700 } else { 32600 };
    Ok(SpatialRef::from_epsg(epsg_base + utm_zone).map( |srs| (srs,utm_zone))?)
}

/* #endregion well known SpatialRefs */

/* #region generic Dataset/Rasterband access *********************************************************************************/

trait_set! {
  pub trait GdalValueType = std::fmt::Debug + std::fmt::Display + Copy + From<u8> + GdalType;
}

/// aggregate of indices and corresponding value of a 2D grid point
/// note this makes no assumption about axis order, it just uses whatever is in the dataset
#[derive(Debug)]
pub struct GridPoint<T> {
    pub i0: usize,
    pub i1: usize,
    pub value: T
}

impl <T> GridPoint<T> {
    #[inline]
    pub fn position(&self)->(isize,isize) { (self.i0 as isize, self.i1 as isize) }

    #[inline]
    pub fn transposed_position(&self)->(isize,isize) { (self.i1 as isize, self.i0 as isize) }
}


/// get vec of GridPoint2D elements that match the provided predicate
/// note that the RasterBand::read_* functions swap axis order
pub fn find_grid_points<T,P> (ds: &Dataset, band_index: usize, predicate: P)->Result<Vec<GridPoint<T>>>
    where T: GdalValueType, P: Fn(T)->bool
{
    let band = ds.rasterband(band_index)?;
    let x_size = band.x_size();
    let y_size = band.y_size();
    let mut scan_line: Vec<T> = Vec::with_capacity( x_size);
    scan_line.resize( x_size, 0.into());

    // unfortunately we don't know the value upfront but with large grids a 2-pass solution would be probably more expensive
    let mut result: Vec<GridPoint<T>> = Vec::new();

    for i1 in 0..y_size {
        band.read_into_slice( (0, i1 as isize), (x_size,1), (x_size,1), &mut scan_line, None)?;
        for i0 in 0..x_size {
            let value = scan_line[i0];
            if predicate(value) {
                result.push( GridPoint{i0,i1,value})
            }
        }
    }
    Ok(result)
}

// a version that uses a caller provided closure to iterate over a whole data row, thus allowing optimizations
// such as inlining or simd to speed up
pub fn find_grid_points_in_slice<T,F> (ds: &Dataset, band_index: usize, accumulator: F)->Result<Vec<GridPoint<T>>>
    where T: GdalValueType, F: Fn(usize,&[T],&mut Vec<GridPoint<T>>)
{
    let band = ds.rasterband(band_index)?;
    let x_size = band.x_size();
    let y_size = band.y_size();
    let mut scan_line: Vec<T> = Vec::with_capacity( x_size);
    scan_line.resize( x_size, 0.into());
    let mut result: Vec<GridPoint<T>> = Vec::new();

    for i1 in 0..y_size {
        band.read_into_slice( (0, i1 as isize), (x_size,1), (x_size,1), &mut scan_line, None)?;
        accumulator( i1, &scan_line, &mut result);
    }
    Ok(result)
}

// this assumes positions are in the same SRS as the dataset
pub fn get_values_for_positions (ds: &Dataset, band_index: usize, sub_no_data: Option<f64>, pts: &[(f64,f64)]) -> Result<Vec<f64>> {
    let band = ds.rasterband(band_index)?;
    let pixel_to_geo = ds.geo_transform()?;
    let geo_to_pixel = pixel_to_geo.invert()?;
    let mut data = [0.0f64;1];
    let no_data = band.no_data_value();
    let mut result: Vec<f64> = Vec::with_capacity(pts.len());

    if no_data.is_some() && sub_no_data.is_some() {
        let no_data = no_data.unwrap();
        let sub_no_data = sub_no_data.unwrap();

        for mut p in pts {
            let xy = geo_to_pixel.apply( p.0, p.1);
            let xy = (xy.0.round() as isize, xy.1.round() as isize);
            let v = if band.read_into_slice( xy, (1,1), (1,1), &mut data, None).is_ok() {data[0]} else {sub_no_data};
            result.push( if v == no_data {sub_no_data} else {v})
        }
    } else {
        let no_data = sub_no_data.unwrap_or( band.no_data_value().unwrap_or(0.0));

        for mut p in pts {
            let xy = geo_to_pixel.apply( p.0, p.1);
            let xy = (xy.0.round() as isize, xy.1.round() as isize);
            let v = if band.read_into_slice( xy, (1,1), (1,1), &mut data, None).is_ok() {data[0]} else {no_data};
            result.push( v)
        }
    }

    Ok(result)
}

/// get Vec of values for given `Vec<GridPoint2D>` reference
pub fn get_grid_point_values<T,U> (ds: &Dataset, band_index: usize, sub_no_data: T, pts: &Vec<GridPoint<U>> )->Result<Vec<T>>
    where T: GdalValueType + Into<f64>, U: GdalValueType
{
    let band = ds.rasterband(band_index)?;
    let mut result: Vec<T> = Vec::with_capacity(pts.len());
    let mut data = [T::from(0u8);1];

    if let Some(no_data) = band.no_data_value() {
        for p in pts {
            let v = if band.read_into_slice( p.position(), (1,1), (1,1), &mut data, None).is_ok() {data[0]} else {sub_no_data};
            result.push( if v.into() == no_data {sub_no_data} else {v} );
        }
    } else { // no no_data value set for band
        for p in pts {
            let v = if band.read_into_slice( p.position(), (1,1), (1,1), &mut data, None).is_ok() {data[0]} else {sub_no_data};
            result.push( v);
        }
    }

    Ok(result)
}

/// retrieve the whole data of a Rasterband as a contiguous `Vec<T>`
pub fn get_rasterband_as_vec<T> (ds: &Dataset, band_index: usize)->Result<Vec<T>> where T: GdalValueType {
    let band = ds.rasterband(band_index)?;
    let size = band.size();
    let buf: Buffer<T> = band.read_as( (0,0), size, size, None)?;
    let (_shape, vs) = buf.into_shape_and_vec();
    Ok( vs )
}

// retrieve the whole Rasterband data and store it in a pre-allocated slice
// Note it is the callers responsibility to ensure the slice has the right len
pub fn read_rasterband_into_slice<T> (ds: &Dataset, band_index: usize, vs: &mut [T])->Result<()> where T: GdalValueType {
    let band = ds.rasterband(band_index)?;
    let size = band.size();
    if vs.len() != size.0 * size.1 {
        return Err( op_failed!("incompatible slice len for band (expected {}, found {})", size.0 * size.1, vs.len()))
    }

    band.read_into_slice((0,0), size, size, vs, None)?;

    Ok(())
}

/// set the whole Rasterband data from a contiguous `Vec<T>`
/// Note it is the callers responsibility to ensure the right order (row major) in vec
pub fn set_rasterband_from_vec<T> (ds: &mut Dataset, band_index: usize, vs: Vec<T>) ->Result<()> where T: GdalValueType {
    let mut band = ds.rasterband( band_index)?;
    let size = ds.raster_size(); // note the band might not be set yet, which means band.size() might be the default value

    if vs.len() != size.0 * size.1 {
        return Err( op_failed!("incompatible vec size for band (expected {}, found {})", size.0 * size.1, vs.len()))
    }

    // NOTE - gdal::raster::Buffer shape is (cols,rows), i.e. the same order as size (and the reverse of ndarray). Using
    // (rows,cols) here makes GDAL resample the buffer into the band window, which scrambles non-square rasters
    let mut buffer = Buffer::new( size, vs);
    band.write( (0,0), size, &mut buffer)?;
    //ds.flush_cache();

    Ok(())
}

pub fn get_vec_f64<T> (ds: &Dataset, band_index: usize)->Result<Vec<f64>>
    where T: GdalValueType + Into<f64>
{
    let band = ds.rasterband(band_index)?;
    let scale = if let Some(v) = band.scale() { v } else { 1.0 };
    let offset = if let Some(v) = band.offset() { v } else { 0.0 };
    let buf: Buffer<T> = band.read_as( (0,0), band.size(), band.size(), None)?;
    let data = buf.data();
    let len = data.len();
    let mut values: Vec<f64> = Vec::with_capacity(len);
    values.resize( len, 0.0);

    for i in 0..len {
        values[i] = (data[i].into()) * scale + offset;
    }

    Ok(values)
}

pub fn replace_rasterband_value<T> (ds: &mut Dataset, band_index: usize, old_value: T, new_value: T)->Result<()> where T: GdalValueType + PartialEq {
    let mut band = ds.rasterband(band_index)?;
    let (width,height) = ds.raster_size();
    let mut n = 0;

    let mut buffer: Buffer<T> = band.read_as(
        (0, 0),
        (width, height),
        (width, height),
        None
        //Some(gdal::raster::ResampleAlg::NearestNeighbour),
    )?;

    for j in 0..height {
        for i in 0..width {
            let val = buffer[(j,i)];
            if val == old_value {
                buffer[(j,i)] = new_value;
                n += 1;
            }
        }
    }

    if n > 0 {
        band.write((0, 0), (width, height), &mut buffer)?;
    }

    Ok(())
}


/// replace all `src` pixel values of band `band_index` with `tgt` in-place and return the number of replaced pixels.
/// This processes the band block-by-block (the native unit of tiled/striped datasets), which is fast and memory efficient
/// even for huge datasets since it does not create a copy. Stored band statistics are removed if pixels were replaced
/// (as `gdal_edit -unsetstats` does). If `dry_run` is set we only count matching pixels.
/// Use this e.g. to fix datasets with de-facto nodata values that differ from their declared nodata, or to replace nodata
/// with regular values for clients that cannot handle nodata.
/// Note this fails if `src` or `tgt` cannot be represented exactly by the band data type
pub fn swap_rasterband_value (ds: &mut Dataset, band_index: usize, src: f64, tgt: f64, dry_run: bool)->Result<u64> {
    macro_rules! cast {
        ($v:expr, $t:ty) => {{
            let bv = $v as $t;
            if bv as f64 != $v { return Err( misc_error( format!("value {} cannot be represented by band type {}", $v, stringify!($t)))) }
            bv
        }}
    }

    if src == tgt { return Err( misc_error( format!("src and tgt values are the same: {src}"))) }

    let mut band = ds.rasterband( band_index)?;
    let n = match band.band_type() {
        GdalDataType::UInt8   => swap_band_blocks( &mut band, cast!(src,u8), cast!(tgt,u8), dry_run)?,
        GdalDataType::Int8    => swap_band_blocks( &mut band, cast!(src,i8), cast!(tgt,i8), dry_run)?,
        GdalDataType::UInt16  => swap_band_blocks( &mut band, cast!(src,u16), cast!(tgt,u16), dry_run)?,
        GdalDataType::Int16   => swap_band_blocks( &mut band, cast!(src,i16), cast!(tgt,i16), dry_run)?,
        GdalDataType::UInt32  => swap_band_blocks( &mut band, cast!(src,u32), cast!(tgt,u32), dry_run)?,
        GdalDataType::Int32   => swap_band_blocks( &mut band, cast!(src,i32), cast!(tgt,i32), dry_run)?,
        GdalDataType::UInt64  => swap_band_blocks( &mut band, cast!(src,u64), cast!(tgt,u64), dry_run)?,
        GdalDataType::Int64   => swap_band_blocks( &mut band, cast!(src,i64), cast!(tgt,i64), dry_run)?,
        GdalDataType::Float32 => swap_band_blocks( &mut band, cast!(src,f32), cast!(tgt,f32), dry_run)?,
        GdalDataType::Float64 => swap_band_blocks( &mut band, src, tgt, dry_run)?,
        t => return Err( misc_error( format!("unsupported band type {}", t.name())))
    };

    if n > 0 && !dry_run {
        unset_band_statistics( &mut band)?;
        drop(band);
        ds.flush_cache()?;
    }

    Ok(n)
}

/// note that GDAL returns full sized buffers for partial edge blocks, i.e. matches outside of the valid raster area
/// do not write invalid data
fn swap_band_blocks<T: Copy + GdalType + PartialEq> (band: &mut RasterBand, src: T, tgt: T, dry_run: bool)->Result<u64> {
    let (cols,rows) = band.size();
    let (bw,bh) = band.block_size();
    let mut n_total: u64 = 0;

    for by in 0..rows.div_ceil(bh) {
        for bx in 0..cols.div_ceil(bw) {
            let mut buf = band.read_block::<T>( (bx,by))?;
            let mut n: u64 = 0;
            for v in buf.data_mut().iter_mut() {
                if *v == src {
                    *v = tgt;
                    n += 1;
                }
            }
            if n > 0 && !dry_run {
                band.write_block( (bx,by), &mut buf)?;
            }
            n_total += n;
        }
    }

    Ok(n_total)
}

/// replace the nodata pixels of band `band_index` in the dataset file `path` with a regular `value` (in-place).
/// This is for clients that cannot handle nodata (e.g. external executables such as Elmfire and WindNinja, which
/// get thrown off by DEM nodata values for open sea). Returns the number of replaced pixels (0 if band has no declared nodata).
/// Note that the band still declares its nodata value afterwards - there just are no pixels with it anymore
pub fn replace_nodata_in_file<P: AsRef<Path>> (path: P, band_index: usize, value: f64)->Result<u64> {
    let mut ds = open_dataset_for_update( path)?;
    let nodata = ds.rasterband( band_index)?.no_data_value();
    if let Some(nodata) = nodata {
        swap_rasterband_value( &mut ds, band_index, nodata, value, false)
    } else {
        Ok(0)
    }
}

/// remove the STATISTICS_* metadata items from the band, e.g. because they don't match modified values anymore
pub fn unset_band_statistics (band: &mut RasterBand)->Result<()> {
    if let Some(items) = band.metadata_domain("") {
        let mut sl = CslStringList::new();
        for item in items.iter().filter( |i| !i.starts_with("STATISTICS_")) {
            if let Some((k,v)) = item.split_once('=') {
                sl.set_name_value( k, v)?;
            }
        }
        unsafe {
            let domain = CString::new("")?;
            gdal_sys::GDALSetMetadata( band.c_rasterband() as gdal_sys::GDALMajorObjectH, sl.as_ptr(), domain.as_ptr());
        }
    }
    Ok(())
}

/// the linear range of a (1-dimensional, equidistant) coordinate variable such as the `x` and `y` scan angles of
/// GOES-R netCDF files, computed from the first and last value (with band scale and offset applied)
pub fn get_linear_range<T> (ds: &Dataset, band_index: usize)->Result<LinearRange<f64>>
    where T: GdalValueType + Into<f64> + Sub<Output=T>
{
    let band = ds.rasterband(band_index)?;
    let n = band.x_size();
    let scale = if let Some(v) = band.scale() { v } else { 1.0 };
    let offset = if let Some(v) = band.offset() { v } else { 0.0 };
    let mut data = [T::from(0u8);1];

    // this is slightly more expensive because of two reads but base this on the whole range to minimize truncation errors

    band.read_into_slice( (0isize,0isize), (1,1), (1,1), &mut data, None)?;
    let first = data[0].into() * scale + offset;

    band.read_into_slice( ((n-1) as isize, 0isize), (1,1), (1,1), &mut data, None)?;
    let last = data[0].into() * scale + offset;

    let inc = if n > 1 { (last - first) / ((n - 1) as f64) } else { 0.0 }; // n values span n-1 increments

    Ok( LinearRange::new( first, inc, n) )
}

/* #endregion generic Dataset/Rasterband access */


/* #region misc high level functions *************************************************************************************************/

/// create an image with given width,height from VRT
pub fn create_wh_image_from_ds <P,Q> (
    bbox: &BoundingBox<f64>, tgt_epsg: u32, width: u32, height: u32,
    img_extension: &str, opts: &Option<CslStringList>,
    ds_path: P, file_path: Q
) -> Result<()>
    where P: AsRef<Path>, Q: AsRef<Path>
{
    let src_ds =  Dataset::open(ds_path)?;
    let tgt_srs = SpatialRef::from_epsg( tgt_epsg)?;
    let driver_name = get_driver_name_for_extension( img_extension).ok_or(misc_error(format!("unsupported image type {}", img_extension)))?;

    let mut warp = warp::SimpleWarpBuilder::new( &src_ds, file_path)?;

    warp.set_tgt_srs( &tgt_srs);
    warp.set_tgt_extent_from_bbox( bbox);
    warp.set_tgt_size( width as i32, height as i32);
    warp.set_tgt_format( driver_name)?;

    if let Some(ref opts) = *opts {
        warp.set_create_options( opts);
    }

    warp.exec()?;
    Ok(())
}

/// create an image with given resolution from VRT (width,height are computed)
pub fn create_res_image_from_ds <P,Q> (
    bbox: &BoundingBox<f64>, tgt_epsg: u32, res_x: f64, res_y: f64,
    img_extension: &str, opts: &Option<CslStringList>,
    vrt_path: P, file_path: Q
) -> Result<()>
    where P: AsRef<Path>, Q: AsRef<Path>
{
    let src_ds =  Dataset::open(vrt_path)?;
    let tgt_srs = SpatialRef::from_epsg( tgt_epsg)?;
    let driver_name = get_driver_name_for_extension( img_extension).ok_or(misc_error(format!("unsupported image type {}", img_extension)))?;

    let mut warp = warp::SimpleWarpBuilder::new( &src_ds, file_path)?;

    warp.set_tgt_srs( &tgt_srs);
    warp.set_tgt_extent_from_bbox( bbox);
    warp.set_tgt_resolution( res_x, res_y);
    warp.set_tgt_format( driver_name)?;

    if let Some(ref opts) = *opts {
        warp.set_create_options( opts);
    }

    warp.exec()?;
    Ok(())
}

pub fn get_values_for_vrt_positions (vrt_path: impl AsRef<Path>, band_index: usize, sub_no_data: Option<f64>, pts: &[(f64,f64)]) -> Result<Vec<f64>>
{
    let ds =  Dataset::open(vrt_path)?;
    get_values_for_positions( &ds, band_index, sub_no_data, pts)
}

pub fn get_values_for_ds_positions (ds_path: impl AsRef<Path>, band_index: usize, sub_no_data: Option<f64>, srs: &SpatialRef, pts: &mut [(f64,f64)]) -> Result<Vec<f64>>
{
    let ds =  Dataset::open(ds_path)?;

    let ds_srs = ds.spatial_ref()?;
    if ds_srs != *srs {
        let transform = CoordTransform::new( srs, &ds_srs)?;
        let mut xs: Vec<f64> = Vec::with_capacity( pts.len());
        let mut ys: Vec<f64> = Vec::with_capacity( pts.len());
        for p in pts.iter() {
            xs.push( p.0);
            ys.push( p.1);
        }
        transform.transform_coords( &mut xs, &mut ys, &mut [])?;
        for i in 0..pts.len() {
            pts[i] = (xs[i], ys[i]);
        }
    }

    get_values_for_positions( &ds, band_index, sub_no_data, pts)
}

pub fn compress_create_opts ()->RasterCreationOptions {
    let mut co = RasterCreationOptions::new();
    co.add_name_value("COMPRESS", "DEFLATE");
    co.add_name_value("PREDICTOR", "2");
    co
}

pub fn crop_mem_dataset (ds: &Dataset, idx_bounds: &IndexBounds2D)->Result<Dataset> {
    let driver = get_mem_driver();
    //let driver = get_gtiff_driver();
    crop_dataset( ds, &driver, "", None, idx_bounds)
}

/// crop the provided dataset by cutting top/bottom lines that contain more nodata values than the given threshold and
/// skip leading/trailing columns with nodata from the rest.
/// This function is mainly useful when warping a dataset between different SRS that do not preserve bounds (e.g. from UTM to WGS84)
/// Note the east/south values of idx_bounds are *exclusive*
pub fn crop_dataset<P> (ds: &Dataset, driver: &Driver, path: P, create_opts: Option<RasterCreationOptions>, idx_bounds: &IndexBounds2D) -> Result<Dataset>
    where P: AsRef<Path>
{
    let (n_cols, n_rows) = ds.raster_size();
    let n_bands = ds.raster_count();

    if n_bands < 1 { return Err( op_failed!("no rasterbands in dataset")) }
    if ! is_homogenous(ds) { return Err( op_failed!("dataset not homogenous")) } // we need all rasterbands to be of the same type
    if idx_bounds.right_bound() > n_cols || idx_bounds.bottom_bound() > n_rows {
        return Err( op_failed!("crop bounds exceed image"))
    }

    let band_type = ds.rasterband(1)?.band_type();
    let mut tgt_ds = create_dataset( &driver, path, idx_bounds.width, idx_bounds.height, n_bands, band_type, create_opts)?;

    // we keep projection and SRS but we have to adapt the geo-transform
    tgt_ds.set_projection( &ds.projection());
    tgt_ds.set_spatial_ref( &ds.spatial_ref()?);

    let mut gt = ds.geo_transform()?;
    gt[0] += idx_bounds.left as f64 * gt[1]  + idx_bounds.top as f64 * gt[2]; // x_left
    gt[3] += idx_bounds.top as f64 * gt[5] + idx_bounds.left as f64 * gt[4];  // y_top
    tgt_ds.set_geo_transform( &gt);

    for k in 1..=n_bands {
        let src_band = ds.rasterband(k)?;
        let mut tgt_band = tgt_ds.rasterband(k)?;
        tgt_band.set_no_data_value( src_band.no_data_value())?; // preserve nodata values
        copy_rasterband( &src_band, &mut tgt_band, idx_bounds.left, idx_bounds.top, idx_bounds.width, idx_bounds.height)?;
    }

    Ok(tgt_ds)
}

/// create a cropped version of the provided dataset that has the outer bounds of the data pixels
/// this is useful if we have a small region of defined pixels within a larger image and need to downsample the result
/// (e.g. to create contours from the defined pixels)
pub fn crop_to_exterior_data<P> (ds: &Dataset, path: P, create_opts: Option<RasterCreationOptions>) -> Result<Dataset>
    where P: AsRef<Path>
{
    let (n_cols, n_rows) = ds.raster_size();
    let idx_bounds = get_exterior_data_bounds( ds, 1)?;
    let driver = ds.driver();
    crop_dataset( ds, &driver, path, create_opts, &idx_bounds)
}

/// crop the provided dataset by cutting top/bottom lines that contain more nodata values than the given threshold and
/// skip leading/trailing columns with nodata from the rest.
/// This function is mainly useful when warping a dataset between different SRS that do not preserve bounds (e.g. from UTM to WGS84)
pub fn crop_to_interior_data<P> (ds: &Dataset, path: P, create_opts: Option<RasterCreationOptions>) -> Result<Dataset>
    where P: AsRef<Path>
{
    let idx_bounds = get_interior_data_bounds(ds, 1)?;
    let driver = ds.driver();
    crop_dataset( ds, &driver, path, create_opts, &idx_bounds)
}

/// check if dimensions and raster type of all bands are the same
pub fn is_homogenous (ds: &Dataset)->bool {
    let (n_cols, n_rows) = ds.raster_size();
    let n_bands = ds.raster_count();
    if n_bands == 0 { return false }

    let band = ds.rasterband(1).unwrap(); // we checked if there is at least one
    let band_type = band.band_type();
    let (w,h) = band.size();
    if w != n_cols || h != n_rows { return false }

    for i in 2..=n_bands {
        let band = ds.rasterband(i).unwrap();
        if band.band_type() != band_type { return false }
        let (w,h) = band.size();
        if w != n_cols || h != n_rows { return false }
    }

    true
}

pub fn create_dataset<P> (driver: &Driver, path: P, width: usize, height: usize, n_bands: usize, data_type: GdalDataType, co: Option<RasterCreationOptions>)->Result<Dataset>
    where P: AsRef<Path>
{
    use GdalDataType::*;

    let co = match co {
        Some(co) => co,
        None => no_create_opts()
    };

    match data_type {
        UInt8   => Ok( driver.create_with_band_type_with_options::<u8,P>(path, width, height, n_bands, &co)? ),
        UInt16  => Ok( driver.create_with_band_type_with_options::<u16,P>(path, width, height, n_bands, &co)? ),
        UInt32  => Ok( driver.create_with_band_type_with_options::<u32,P>(path, width, height, n_bands, &co)? ),
        UInt64  => Ok( driver.create_with_band_type_with_options::<u64,P>(path, width, height, n_bands, &co)? ),
        Int8    => Ok( driver.create_with_band_type_with_options::<i8,P>(path, width, height, n_bands, &co)? ),
        Int16   => Ok( driver.create_with_band_type_with_options::<i16,P>(path, width, height, n_bands, &co)? ),
        Int32   => Ok( driver.create_with_band_type_with_options::<i32,P>(path, width, height, n_bands, &co)? ),
        Int64   => Ok( driver.create_with_band_type_with_options::<i64,P>(path, width, height, n_bands, &co)? ),
        Float32 => Ok( driver.create_with_band_type_with_options::<f32,P>(path, width, height, n_bands, &co)? ),
        Float64 => Ok( driver.create_with_band_type_with_options::<f64,P>(path, width, height, n_bands, &co)? ),
        _ => Err( OdinGdalError::MiscError("unsupported GDAL data type".into()))
    }
}

pub fn copy_mem_dataset (ds: &Dataset)->Result<Dataset> {
    let driver = get_mem_driver();
    let options = no_create_opts();
    Ok ( ds.create_copy( &driver, "", &options)? )
}

pub fn copy_dataset<P: AsRef<Path>> (ds: &Dataset, path: P, co: Option<RasterCreationOptions>)->Result<Dataset> {
    let driver = get_driver_from_path( path.as_ref()).ok_or( op_failed!("no driver for file extension of: {:?}", path.as_ref()))?;
    let options = co.unwrap_or( no_create_opts());

    Ok ( ds.create_copy( &driver, path, &options)? )
}

pub fn copy_full_rasterband (src: &RasterBand, tgt: &mut RasterBand)->Result<()> {
    let (w,h) = tgt.size();
    copy_rasterband( src, tgt, 0, 0, w, h)
}

/// copy rasterband source window (given by min,max index values)
pub fn copy_rasterband( src: &RasterBand, tgt: &mut RasterBand, min_x: usize, min_y: usize, width: usize, height: usize)->Result<()> {
    use GdalDataType::*;

    let data_type = src.band_type();
    if data_type != tgt.band_type() { return Err( OdinGdalError::MiscError("different rasterband types".into()) ) }

    match data_type {
        UInt8   => copy_rasterband_type::<u8>(  src, tgt, min_x, min_y, width, height),
        UInt16  => copy_rasterband_type::<u16>( src, tgt, min_x, min_y, width, height),
        UInt32  => copy_rasterband_type::<u32>( src, tgt, min_x, min_y, width, height),
        UInt64  => copy_rasterband_type::<u64>( src, tgt, min_x, min_y, width, height),
        Int8    => copy_rasterband_type::<i8>(  src, tgt, min_x, min_y, width, height),
        Int16   => copy_rasterband_type::<i16>( src, tgt, min_x, min_y, width, height),
        Int32   => copy_rasterband_type::<i32>( src, tgt, min_x, min_y, width, height),
        Int64   => copy_rasterband_type::<i64>( src, tgt, min_x, min_y, width, height),
        Float32 => copy_rasterband_type::<f32>( src, tgt, min_x, min_y, width, height),
        Float64 => copy_rasterband_type::<f64>( src, tgt, min_x, min_y, width, height),
        _ => Err( OdinGdalError::MiscError("unsupported GDAL data type".into()))
    }
}

fn copy_rasterband_type <T: Copy + GdalType> (src: &RasterBand, tgt: &mut RasterBand, min_x: usize, min_y: usize, width: usize, height: usize)->Result<()> {
    let mut buffer: Buffer<T> = src.read_as(
        (min_x as isize, min_y as isize),
        (width, height),
        (width, height),
        None
        //Some(gdal::raster::ResampleAlg::NearestNeighbour),
    )?;

    tgt.write((0, 0), (width, height), &mut buffer)?;

    /*
    for j in 0..height {
        let mut buf = src.read_as::<T>( (min_x as isize, (min_y + j) as isize), (width,1), (width,1), None)?;
        tgt.write( (0 as isize, j as isize), (width,1), &mut buf)?;
    }
    */

    Ok(())
}

pub fn copy_dataset_rasterbands (src_ds: &Dataset, src_band: usize, tgt_ds: &mut Dataset, tgt_band: usize)->Result<()> {
    let (sw, sh) = src_ds.raster_size();
    let (tw, th) = tgt_ds.raster_size();
    if (sw != tw) || (sh != th) { return Err( OdinGdalError::MiscError("different raster sizes".into())) }

    let src = src_ds.rasterband(src_band)?;
    let mut tgt = tgt_ds.rasterband(tgt_band)?;

    copy_rasterband( &src, &mut tgt, 0, 0, sw-1, sh-1)
}

/// compute the values of a RasterBand line-by-line from provided input bands
/// note that input and output bands have to have the same size and compatible types
pub fn compute_rasterband_lines<T,F> (input_bands: &[&RasterBand], output_band: &mut RasterBand, init_val: T, mut f: F)->Result<()>
    where T: Copy + GdalType, F: FnMut(&Vec<Vec<T>>,&mut [T])
{
    let (w,h) = output_band.size();

    let n_input = input_bands.len();
    let mut input_lines: Vec<Vec<T>> = input_bands.iter().map(|b| vec![init_val;w]).collect();

    let mut output_buf: Buffer<T> = Buffer::new((w,1), vec![init_val; w]);

    for j in 0..h {
        for i in 0..n_input {
            input_bands[i].read_into_slice( (0 as isize, j as isize), (w,1), (w,1), &mut input_lines[i], None)?;
        }
        f( input_lines.as_ref(), output_buf.data_mut());
        output_band.write( (0 as isize, j as isize), (w,1), &mut output_buf)?;
    }

    Ok(())
}

#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
pub enum FillNoDataAlg {
    InverseDistance,
    NearestNeighbor
}

/// replace nodata values by interpolation from neighboring values
pub fn fill_nodata (ds: &mut Dataset, max_dist: usize, smoothing_passes: usize, fill_alg: FillNoDataAlg) -> Result<()> {
    unsafe {
        let mut options = CslStringList::new();
        match fill_alg {
            FillNoDataAlg::InverseDistance => options.add_string("INTERPOLATION=INV_DIST"),
            FillNoDataAlg::NearestNeighbor => options.add_string("INTERPOLATION=NEAREST")
        };

        let n_bands = ds.raster_count();

        for i in 1..=n_bands {
            let band = ds.rasterband(i)?;
            let h_band = band.c_rasterband();

            let c_res = gdal_sys::GDALFillNodata( h_band, null_mut(), max_dist as f64, 0, smoothing_passes as c_int, options.as_ptr(), None, null_mut());
            if c_res != gdal_sys::CPLErr::CE_None {
                return Err(last_gdal_error());
            }
        }

        Ok(())
    }
}

/// get the min/max index values for rows and columns that include all data.
/// Since this is called on potentially large input images we process those by scanlines
/// NOTE - the `east` and `south` index values are *exclusive* so that `bbox.width()` and `bbox.height()` still return valid values
/// Note also that we might have interior nodata scanlines so we can't stop at the first one following a data scanline
pub fn get_exterior_data_bounds (ds: &Dataset, band_no: usize)->Result<IndexBounds2D> {
    let (n_cols, n_rows) = ds.raster_size();
    let mut min_col = n_cols; // those are iteratively updated - set safe initial min/max
    let mut max_col = 0;
    let mut min_row = n_rows;
    let mut max_row = 0;

    let mut bottom_done = false;

    let band = ds.rasterband(band_no)?;

    if let Some(nodata_value) = band.no_data_value() {
        let mut scanline = vec![ nodata_value; n_cols]; // scanline buffer
        let mut min_leading = n_cols;
        let mut min_trailing = n_cols;

        for j in 0..n_rows {
            band.read_into_slice( (0 as isize, j as isize), (n_cols,1), (n_cols,1), &mut scanline, None)?;
            let mut i0 = n_cols;
            let mut i1 = 0;
            for i in 0..n_cols {
                if scanline[i] != nodata_value {
                    i0 = i0.min(i);
                    i1 = i1.max(i+1); // max_col is exclusive
                }
            }
            if i0 < n_cols || i1 > 0 { // scanline has some data values
                min_col = min_col.min(i0);
                max_col = max_col.max(i1);
                min_row = min_row.min( j);

                bottom_done = false; // reset in case we had interior nodata scanlines

            } else { // scanline contains no data
                if !bottom_done {
                    max_row = j;
                    bottom_done = true;
                }
            }
        }
    } // nothing to do if we don't hava a nodata value

    Ok( IndexBounds2D::new( min_col, min_row, (max_col - min_col), (max_row - min_row)) )
}

/// get min/max row/column indices of provided dataset so that the returned sub-region does not contain any nodata values.
/// NOTE - this assumes the data area edges are continuous and not concave (flaring out to opposite edges)
/// this is the case for WGS_84 <-> UTM conversions but not necessarily for for other SRS
/// the algorithm first determines the top and bottom row for which the number of leading/trailing NODATA pixels is not decreasing anymore
/// and then gets the minimum/maximum scanline indices for pixels with valid data in between those min/max lines
pub fn get_interior_data_bounds (ds: &Dataset, ref_band: usize) -> Result<IndexBounds2D> {
    let (n_cols, n_rows) = ds.raster_size();
    let n_bands = ds.raster_count();
    if ref_band > n_bands { return Err(OdinGdalError::MiscError("reference band index out of range".into())) }

    let mut min_x = 0;
    let mut max_x = n_cols-1;
    let mut min_y = 0;
    let mut max_y = n_rows-1;

    let band = ds.rasterband(ref_band)?;
    if let Some(nodata_value) = band.no_data_value() { // nothing to do if we don't hava a nodata value
        let (b_cols,b_rows) = band.size();
        if b_cols != n_cols || b_rows != n_rows { return Err(OdinGdalError::MiscError("dataset has non-uniform dimensions".into())) }

        let mut scanline = vec![ nodata_value; n_cols]; // scanline buffer

        let mut last_total = n_cols;
        //--- get top row within [min_x..max_x]
        for j in 0..n_rows {
            band.read_into_slice( (0 as isize, j as isize), (n_cols,1), (n_cols,1), &mut scanline, None)?;
            let (n_leading, n_trailing, n_total) = count_nodata( &scanline, nodata_value);
            if n_leading + n_trailing < n_total { return Err(OdinGdalError::MiscError("upper data edge is not convex".into())) }

            if n_total >= last_total {
                min_y = if n_total > last_total {j-1} else {j};
                break;
            }
            last_total = n_total;
        }

        //--- get bottom row within [min_x..max_x]
        let mut last_total = n_cols;
        for j in (0..n_rows).rev() {
            band.read_into_slice( (0 as isize, j as isize), (n_cols,1), (n_cols,1), &mut scanline, None)?;
            let (n_leading, n_trailing, n_total) = count_nodata( &scanline, nodata_value);
            if n_leading + n_trailing < n_total { return Err(OdinGdalError::MiscError("lower data edge is not convex".into())) }

            if n_total >= last_total {
                max_y = if n_total > last_total {j+1} else {j};
                break;
            }
            last_total = n_total;
        }

        //--- get min/max x in between
        for j in min_y..=max_y {
            band.read_into_slice( (0 as isize, j as isize), (n_cols,1), (n_cols,1), &mut scanline, None)?;
            let (n_leading, n_trailing, n_total) = count_nodata( &scanline, nodata_value);
            if n_leading + n_trailing < n_total { return Err(OdinGdalError::MiscError("data area has holes".into())) }

            min_x = usize::max( min_x, n_leading);
            max_x = usize::min( max_x, n_cols - n_trailing -1);
        }
    }

    Ok( IndexBounds2D { left: min_x, top: min_y, width: (max_x - min_x + 1), height: (max_y - min_y + 1) } )
}

fn count_nodata (scanline: &[f64], nodata_value: f64)->(usize,usize,usize) {
    let mut n_leading = 0;
    let mut n_trailing = 0;

    //--- count leading nodata
    for i in 0..scanline.len() {
        if scanline[i] == nodata_value { n_leading += 1 } else { break }
    }
    let mut n_total = n_leading;

    if n_leading < scanline.len() {
        //--- count trailing nodata
        for i in (0..scanline.len()).rev() {
            if scanline[i] == nodata_value { n_trailing += 1 } else { break }
        }
        n_total += n_trailing;

        //--- count nodata in-between leading and trailing
        for i in n_leading..scanline.len()-n_trailing {
            if scanline[i] == nodata_value {
                n_total += 1
            }
        }

    } else { // scanline does not contain any data
        n_trailing = n_leading;
    }

    (n_leading, n_trailing, n_total)
}


pub fn read_row <T: Copy + GdalType> (band: &RasterBand, row: isize, buf: &mut [T])->Result<()> {
    let cols = buf.len();
    Ok( band.read_into_slice( (0, row), (cols,1), (cols,1), buf, None)? )
}

/// check if provided Metadata reference has all the provided (domain,key,value) items
pub fn has_meta_info<M> (meta: &M, item_specs: &[(&str,&str,Option<&str>)])->bool where M: Metadata {
    for (domain,key,value) in item_specs {
        if !has_meta_info_item( meta, domain, key, value.clone()) { return false }
    }
    true
}

pub fn has_meta_info_item<M> (meta: &M, domain: &str, key: &str, expected_val: Option<&str>)->bool where M: Metadata {
    if let Some(val) = meta.metadata_item( key, domain) {
        if let Some(expected_val) = expected_val {
            if expected_val != val { return false }
        }
        true
    } else {
        false
    }
}

pub fn set_band_meta (ds: &mut Dataset, band_no: usize, kvs: &[(&str,&str,&str)])->Result<()> {
    let mut band = ds.rasterband( band_no)?;

    for (k,v,d) in kvs {
        if *k == "Description" { band.set_description( v)? }
        else {
            band.set_metadata_item( *k, *v, *d)?;
        }
    }

    Ok(())
}

/// find the index of the rasterband that has all the specified `(domain,key,Option<val>)` meta infos
pub fn find_rasterband_index (ds: &Dataset, item_specs: &[(&str,&str,Option<&str>)]) -> Option<u32> {
    for i in 0..ds.raster_count() {
        let band_index = i + 1;
        if let Ok(band) = ds.rasterband( band_index) {
            if has_meta_info( &band, item_specs) {
                return Some(band_index as u32)
            }
        }
    }

    None
}

#[macro_export]
macro_rules! rasterband_index_for {
    ( $ds:ident, $( ( $dom:expr,$key:expr,$val:expr ) ),+ ) =>
    {
        {
            let mut res: Option<u32> = None;
            for i in 0..$ds.raster_count() {
                let band_index = i + 1;
                if let Ok(band) = $ds.rasterband( band_index) {
                    $(
                        if !odin_gdal::has_meta_info_item( &band, $dom, $key, $val) { continue }
                    )*
                    res = Some(band_index as u32);
                    break;
                }
            }
            res
        }
    }
}

#[derive(Debug)]
pub struct RasterExtent {
    pub cols: usize,
    pub left: f64,
    pub right: f64,
    pub dx: f64,

    pub rows: usize,
    pub top: f64,
    pub bottom: f64,
    pub dy: f64
}

impl From<&RasterExtent> for BoundingBox<f64> {
    fn from (ri: &RasterExtent)->Self {
        BoundingBox { west: ri.left, south: ri.bottom, east: ri.right, north: ri.top }
    }
}

pub fn get_raster_extent (ds: &Dataset)->Result<RasterExtent> {
    let (cols,rows) = ds.raster_size();
    let a = ds.geo_transform()?;

    let left = a[0];
    let dx = a[1];
    let right = left + (dx * cols as f64);

    let top = a[3];
    let dy = a[5];
    let bottom = top + (dy * rows as f64);

    Ok( RasterExtent { cols, left, right, dx, rows, top, bottom, dy } )
}

pub fn get_bbox (ds: &Dataset)->Result<BoundingBox<f64>> {
    let (w,h) = ds.raster_size();
    let width = w as f64;
    let height = h as f64;
    let gt = ds.geo_transform()?;

    let min_x = gt[0];
    let max_y = gt[3];

    let max_x = gt[0] + width * gt[1] + height * gt[2];
    let min_y = gt[3] + width * gt[4] + height * gt[5];

    Ok( BoundingBox::new( min_x, min_y, max_x, max_y) )
}

pub fn get_geo_rect (ds: &Dataset)->Result<GeoRect> {
    if is_epsg4326(ds) {
        let bbox = get_bbox( ds)?;
        Ok( GeoRect::from_wsen_degrees( bbox.west, bbox.south, bbox.east, bbox.north) )
    } else {
        Err( op_failed!("srs is not EPSG 4326") )
    }
}

pub fn is_epsg4326 (ds: &Dataset)->bool {
    ds.spatial_ref().map( |srs| srs == SpatialRef::from_epsg(4326).unwrap()).is_ok() // Ok to unrwap - we know EPSG 4326 is valid
}

pub fn get_resolution (ds: &Dataset)->Result<(f64,f64)> {
    let a = ds.geo_transform()?;
    Ok( (a[1], a[5]) )
}


/// syntactic sugar for creating CslStringLists. Note this panics if an invalid string (that cannot be translated into
/// a C string) is provided. This should only be used
#[macro_export]
macro_rules! csl_string_list {
    ( $( $kv:expr ),* ) => {
        'block: {
            let mut co_list = CslStringList::new();
            $(
                if let Err(e) = co_list.add_string( $kv) {
                    break 'block Err(e)
                }
            )*
            Ok( co_list )
        }
    }
}

/* #endregion misc high level functions */

/// a value of a raster attribute table cell
#[derive(Debug,Clone,PartialEq)]
pub enum RatValue { Int(i64), Real(f64), Str(String) }

/// a raster attribute table (RAT), e.g. the class names and colors of categorical rasters
#[derive(Debug,Clone)]
pub struct AttributeTable {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<RatValue>>,
}

impl AttributeTable {
    pub fn n_rows (&self)->usize { self.rows.len() }
    pub fn n_cols (&self)->usize { self.columns.len() }

    pub fn column_index (&self, name: &str)->Option<usize> { self.columns.iter().position( |c| c == name) }

    pub fn get (&self, row: usize, col: usize)->Option<&RatValue> { self.rows.get( row)?.get( col) }

    /// integer value of cell (`row`,`col`), `None` if out of range or not an integer column
    pub fn get_i64 (&self, row: usize, col: usize)->Option<i64> {
        if let Some(RatValue::Int(v)) = self.get( row, col) { Some(*v) } else { None }
    }

    /// float value of cell (`row`,`col`), `None` if out of range or not a real column
    pub fn get_f64 (&self, row: usize, col: usize)->Option<f64> {
        if let Some(RatValue::Real(v)) = self.get( row, col) { Some(*v) } else { None }
    }

    /// string value of cell (`row`,`col`), `None` if out of range or not a string column
    pub fn get_str (&self, row: usize, col: usize)->Option<&str> {
        if let Some(RatValue::Str(v)) = self.get( row, col) { Some(v.as_str()) } else { None }
    }
}

/// read the default raster attribute table of band number `band` (1-based). Returns `None` if the band has none
pub fn read_attribute_table (path: impl AsRef<Path>, band: usize)->Result<Option<AttributeTable>> {
    let ds = Dataset::open( path.as_ref())?;
    let band = ds.rasterband( band)?;
    unsafe {
        let h_rat = GDALGetDefaultRAT( band.c_rasterband());
        if h_rat.is_null() { return Ok(None) }
        let n_cols = GDALRATGetColumnCount( h_rat);
        let n_rows = GDALRATGetRowCount( h_rat);
        let columns: Vec<String> = (0..n_cols).map( |c| pc_char_to_string( gdal_sys::GDALRATGetNameOfCol( h_rat, c))).collect();
        let types: Vec<GDALRATFieldType::Type> = (0..n_cols).map( |c| GDALRATGetTypeOfCol( h_rat, c)).collect();
        let rows = (0..n_rows).map( |r| {
            (0..n_cols).map( |c| match types[c as usize] {
                GDALRATFieldType::GFT_Integer => RatValue::Int( GDALRATGetValueAsInt( h_rat, r, c) as i64),
                GDALRATFieldType::GFT_Real => RatValue::Real( GDALRATGetValueAsDouble( h_rat, r, c)),
                _ => RatValue::Str( pc_char_to_string( GDALRATGetValueAsString( h_rat, r, c))),
            }).collect()
        }).collect();
        Ok( Some( AttributeTable { columns, rows }))
    }
}

pub fn check_same_size (dss: &Vec<Dataset>)->bool {
    let (width,height) = dss[0].raster_size();
    for i in 1..dss.len() {
        let (w,h) = dss[i].raster_size();
        if w != width || h != height {
            return false;
        }
    }

    true
}

/// stack band M of each of the N input datasets and stack them into a new dataset with M bands.
/// All input datasets have to have same dimension, number of bands and data type
pub fn stack_band<P: AsRef<Path>> (inputs: &Vec<Dataset>, band_no: usize, path: P)->Result<Dataset> {
    if inputs.is_empty() { return Err(misc_error("no input datasets".into())) }

    let first = &inputs[0];
    let (w0,h0) = first.raster_size();
    let n0 = first.raster_count();
    if band_no > n0 { return Err(misc_error("not enough rasterbands in input".into())) }
    let t0 = first.rasterband(band_no)?.band_type();

    for i in 1..inputs.len() {
        let ds = &inputs[i];
        if ds.raster_count() != n0 || ds.raster_size() != (w0,h0) || ds.rasterband(band_no)?.band_type() != t0 {
            return Err(misc_error("input bands do not have same dimension, number of bands and raster type".into()));
        }
    }

    let path_name = path.as_ref().to_str().ok_or(misc_error("invalid output path".into()))?;
    let drv = get_driver_from_filename( path_name).ok_or(misc_error("unsupported output driver".into()))?;

    let co = if drv.short_name() == "GTiff" { Some( compress_create_opts()) } else { None };
    let mut tgt_ds = create_dataset( &drv, path, w0, h0, n0, t0, co)?;

    tgt_ds.set_geo_transform( &first.geo_transform()?);
    tgt_ds.set_projection( &first.projection());
    tgt_ds.set_spatial_ref( &first.spatial_ref()?);

    for i in 0..inputs.len() {
        let src_ds = &inputs[i];
        let src_band = src_ds.rasterband(band_no)?;

        copy_full_rasterband( &src_band, &mut tgt_ds.rasterband(band_no)?)?;
    }

    Ok(tgt_ds)
}

pub fn get_min_max_band_value (ds: &Dataset, band_no: usize)->Result<(f64,f64)> {
    let v_range = get_band_value_range( ds, band_no)?;
    Ok( (v_range.start, v_range.end) )
}

pub fn get_band_value_range (ds: &Dataset, band_no: usize)->Result<Range<f64>> {
    let band = ds.rasterband(band_no)?;
    let (width, height) = ds.raster_size();
    let nodata_val = band.no_data_value();

    let mut min_val = f64::MAX;
    let mut max_val = f64::MIN;

    for y in 0..height {
        let line_buf: Buffer<f64> = band.read_as(
            (0, y as isize),
            (width, 1),
            (width, 1),
            None,
        )?;
        for &val in line_buf.data().iter() {
            if let Some(nd) = nodata_val {
                if val == nd {
                    continue; // Skip NoData values
                }
            }
            if val < min_val { min_val = val; }
            if val > max_val { max_val = val; }
        }
    }

    Ok( min_val..max_val )
}

pub fn get_band_value_percentile_range (ds: &Dataset, band_no: usize, pct_range: Option<Range<f64>>)->Result<Range<f64>> {
    let band = ds.rasterband(band_no)?;
    let (width, height) = ds.raster_size();
    let nodata_val = if let Some(ndv) = band.no_data_value() { ndv } else { f64::NAN };

    let mut digest = TDigest::new_with_size(100);

    for y in 0..height {
        let line_buf: Buffer<f64> = band.read_as((0, y as isize), (width, 1), (width, 1), None)?;
        let data = line_buf.data();

        for i in 0..width {
            if data[i] != nodata_val {
                digest.push(data[i]);
            }
        }
    }
    digest.flush();

    let (lower_p, upper_p) = if let Some(r) = pct_range { (r.start, r.end) } else { (0.0, 1.0) };

    let lower = digest.estimate_quantile(lower_p).ok_or( op_failed!("no lower quantile"))?;
    let upper = digest.estimate_quantile(upper_p).ok_or( op_failed!("no upper quantile"))?;

    Ok( lower..upper )
}

/// we provide this convenience wrapper since get_band_value_percentile_range() is considerably more expensive
pub fn get_adjusted_band_value_range (src_ds: &Dataset, band_no: usize, pct_range: Option<Range<f64>>)->Result<Range<f64>> {
    if pct_range.is_some() {
        get_band_value_percentile_range( &src_ds, band_no, pct_range)
    } else {
        get_band_value_range( &src_ds, band_no)
    }
}

pub fn copy_srs<P: AsRef<Path>> (src_ds: &Dataset, dst_ds: &mut Dataset, dst_path: Option<&P>)->Result<()> {

    if let Ok(geo_transform) = src_ds.geo_transform() {
        dst_ds.set_geo_transform(&geo_transform)?;
    }
    if let Ok(srs) = src_ds.spatial_ref() {
        dst_ds.set_spatial_ref( &srs)?;
    }

    let projection = src_ds.projection();
    if !projection.is_empty() {
        dst_ds.set_projection(&projection);

        if let Some(dst_path) = dst_path {
            if needs_prj( dst_path) {
                let prj_path = dst_path.as_ref().with_extension("prj");
                let mut prj_file = File::create(prj_path)?;
                prj_file.write_all(projection.as_bytes())?;
            }
        }
    }

    Ok(())
}

pub fn needs_prj<P: AsRef<Path>> (path: &P)->bool {
    if let Some(ext) = path.as_ref().extension() {
        ext == "png" || ext == "jpg" || ext == "jpeg"
    } else {
        false
    }
}

pub fn create_cloned_mem_ds<T: GdalType, P: AsRef<Path>> (src_ds: &Dataset, n_bands: usize, dst_path: Option<&P>)->Result<Dataset> {
    let (width, height) = src_ds.raster_size();
    let mem_driver = DriverManager::get_driver_by_name("MEM")?;
    let mut dst_ds = mem_driver.create_with_band_type::<T, _>("", width, height, n_bands)?;
    copy_srs( src_ds, &mut dst_ds, dst_path)?;

    Ok( dst_ds )
}

pub fn copy_proj (src_ds: &Dataset, tgt_ds: &mut Dataset)->Result<()> {
    tgt_ds.set_geo_transform( &src_ds.geo_transform()?);
    tgt_ds.set_projection( &src_ds.projection());
    tgt_ds.set_spatial_ref( &src_ds.spatial_ref()?);

    Ok(())
}

/* #region ODIN GDAL abstractions *********************************************************************************/

// these are the (backend independent) types of the odin_gdal API. Client crates should use them instead of `gdal`
// types, which will eventually not be exported anymore (see "odin_gdal abstraction layer" in odin_gdal.md)

/// a file in the GDAL in-memory file system (`/vsimem/`) that can be opened by all raster functions (e.g. downloaded
/// data). The file is removed when this object is dropped
pub struct MemFile { path: String }

impl MemFile {
    /// create `/vsimem/odin_mem_<n>_<name>` (`name` should keep the file extension to support format detection)
    pub fn new (name: &str, data: Vec<u8>)->Result<Self> {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add( 1, std::sync::atomic::Ordering::Relaxed);
        let path = format!("/vsimem/odin_mem_{n}_{}", name.replace('/', "_"));
        gdal::vsi::create_mem_file( &path, data)?;
        Ok( MemFile { path })
    }

    pub fn path (&self)->&str { &self.path }
}

impl Drop for MemFile {
    fn drop (&mut self) { let _ = gdal::vsi::unlink_mem_file( &self.path); }
}

/// coordinate reference system definition, independent of the GDAL/OGR spatial reference implementation
#[derive(Debug,Clone,PartialEq)]
pub enum Crs {
    /// EPSG code (e.g. 4326 for WGS84 lon/lat)
    Epsg(u32),
    /// OGC WKT definition
    Wkt(String),
    /// PROJ definition string (e.g. "+proj=geos ..")
    Proj(String),
}

impl Crs {
    /// geographic WGS84 coordinates (EPSG:4326). Note that ODIN always uses (lon,lat) order for coordinates
    pub const WGS84: Crs = Crs::Epsg(4326);

    pub fn is_wgs84 (&self)->bool { *self == Crs::WGS84 }

    /// the OGC WKT representation of this Crs
    pub fn to_wkt (&self)->Result<String> {
        match self {
            Crs::Wkt(wkt) => Ok(wkt.clone()),
            _ => Ok( self.to_spatial_ref()?.to_wkt()?)
        }
    }

    /// is this a projected (as opposed to a geographic) CRS
    pub fn is_projected (&self)->Result<bool> { Ok( self.to_spatial_ref()?.is_projected()) }

    pub fn is_geographic (&self)->Result<bool> { Ok( self.to_spatial_ref()?.is_geographic()) }

    /// semantic equality (e.g. an EPSG code and its WKT definition are the same CRS)
    pub fn is_same (&self, other: &Crs)->Result<bool> {
        if self == other { return Ok(true) }
        Ok( self.to_spatial_ref()? == other.to_spatial_ref()?)
    }

    /// EPSG code if the SpatialRef has an EPSG authority, WKT otherwise
    pub(crate) fn from_spatial_ref (srs: &SpatialRef)->Result<Crs> {
        if srs.auth_name().as_deref() == Some("EPSG") {
            if let Ok(code) = srs.auth_code() { return Ok( Crs::Epsg( code as u32)) }
        }
        Ok( Crs::Wkt( srs.to_wkt()?))
    }

    /// the GDAL SpatialRef for this Crs, with traditional GIS (lon/lat, east/north) axis order
    pub(crate) fn to_spatial_ref (&self)->Result<SpatialRef> {
        let mut srs = match self {
            Crs::Epsg(code) => SpatialRef::from_epsg( *code)?,
            Crs::Wkt(wkt) => SpatialRef::from_wkt( wkt)?,
            Crs::Proj(proj) => SpatialRef::from_proj4( proj)?,
        };
        srs.set_axis_mapping_strategy( gdal::spatial_ref::AxisMappingStrategy::TraditionalGisOrder);
        Ok(srs)
    }
}

/// a georeferenced raster grid: size (in cells), affine geotransform (GDAL convention, i.e.
/// `[x_origin, cell_width, row_rotation, y_origin, col_rotation, -cell_height]` for the upper left corner) and Crs
#[derive(Debug,Clone,PartialEq)]
pub struct GeoGrid {
    pub width: usize,
    pub height: usize,
    pub geo_transform: [f64;6],
    /// `None` for rasters without spatial reference (e.g. plain images)
    pub crs: Option<Crs>,
}

impl GeoGrid {
    pub fn new (width: usize, height: usize, geo_transform: [f64;6], crs: Option<Crs>)->Self {
        GeoGrid { width, height, geo_transform, crs }
    }

    /// north-up grid with the upper left corner at (`west`,`north`) and cells of `dx` x `dy` (positive) CRS units
    pub fn north_up (west: f64, north: f64, dx: f64, dy: f64, width: usize, height: usize, crs: Crs)->Self {
        GeoGrid { width, height, geo_transform: [ west, dx, 0.0, north, 0.0, -dy.abs() ], crs: Some(crs) }
    }

    pub fn len (&self)->usize { self.width * self.height }

    /// is this a north-up grid (no rotation, positive cell width, negative cell height)
    pub fn is_north_up (&self)->bool {
        let gt = &self.geo_transform;
        gt[2] == 0.0 && gt[4] == 0.0 && gt[1] > 0.0 && gt[5] < 0.0
    }

    /// CRS coordinates of the upper left corner of cell (`col`,`row`)
    pub fn cell_origin (&self, col: f64, row: f64)->(f64,f64) {
        let gt = &self.geo_transform;
        (gt[0] + col * gt[1] + row * gt[2], gt[3] + col * gt[4] + row * gt[5])
    }

    /// (west, south, east, north) bounds of a north-up grid in CRS units
    pub fn bounds (&self)->(f64,f64,f64,f64) {
        let (x0, y0) = self.cell_origin( 0.0, 0.0);
        let (x1, y1) = self.cell_origin( self.width as f64, self.height as f64);
        (x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
    }

    /// the bounds of a north-up grid with geographic (lon/lat) CRS as GeoRect
    pub fn geo_rect (&self)->Result<GeoRect> {
        match &self.crs {
            Some(crs) if crs.is_geographic()? => {
                let (w, s, e, n) = self.bounds();
                Ok( GeoRect::from_wsen_degrees( w, s, e, n) )
            }
            _ => Err( misc_error( "grid CRS is not geographic".into()))
        }
    }

    /// the sub grid for the cell window (`x0`,`y0`,`width`,`height`)
    pub fn window (&self, x0: usize, y0: usize, width: usize, height: usize)->GeoGrid {
        let (x, y) = self.cell_origin( x0 as f64, y0 as f64);
        let gt = &self.geo_transform;
        GeoGrid { width, height, geo_transform: [ x, gt[1], gt[2], y, gt[4], gt[5] ], crs: self.crs.clone() }
    }

    pub(crate) fn from_dataset (ds: &Dataset)->Result<Self> {
        let (width, height) = ds.raster_size();
        let geo_transform = ds.geo_transform().unwrap_or( [0.0, 1.0, 0.0, 0.0, 0.0, 1.0]); // GDAL default
        let crs = match ds.spatial_ref() { Ok(srs) => Some( Crs::from_spatial_ref( &srs)?), Err(_) => None };
        Ok( GeoGrid { width, height, geo_transform, crs })
    }

    pub(crate) fn set_on_dataset (&self, ds: &mut Dataset)->Result<()> {
        ds.set_geo_transform( &self.geo_transform)?;
        if let Some(crs) = &self.crs { ds.set_spatial_ref( &crs.to_spatial_ref()?)? }
        Ok(())
    }

    /// create a single band in-memory (MEM driver) dataset for this grid
    pub(crate) fn create_mem_ds<T: GdalType> (&self, n_bands: usize)->Result<Dataset> {
        let mem = DriverManager::get_driver_by_name("MEM")?;
        let mut ds = mem.create_with_band_type::<T,_>( "", self.width, self.height, n_bands)?;
        self.set_on_dataset( &mut ds)?;
        Ok(ds)
    }
}

/// write `rows` rows starting at row `y0` of pixel-interleaved data (e.g. RGBA) for all `n_bands` bands of `ds` with a
/// single dataset level RasterIO call. This is required for lossy pixel interleaved compression (e.g. WEBP), which
/// would accumulate compression losses if bands are written separately (tiles getting flushed from the block cache
/// and re-compressed before all bands are written)
pub(crate) fn write_interleaved_rows<T: GdalType + Copy> (ds: &Dataset, y0: usize, width: usize, rows: usize, n_bands: usize, data: &[T])->Result<()> {
    if data.len() != width * rows * n_bands { return Err( misc_error( format!("interleaved data size {} does not match {width}x{rows}x{n_bands}", data.len()))) }
    let mut band_map: Vec<i32> = (1..=n_bands as i32).collect();
    let pixel_size = std::mem::size_of::<T>();
    let res = unsafe {
        gdal_sys::GDALDatasetRasterIO(
            ds.c_dataset(), gdal_sys::GDALRWFlag::GF_Write,
            0, y0 as i32, width as i32, rows as i32,
            data.as_ptr() as *mut c_void, width as i32, rows as i32,
            T::gdal_ordinal(), n_bands as i32, band_map.as_mut_ptr(),
            (pixel_size * n_bands) as i32, (pixel_size * n_bands * width) as i32, pixel_size as i32) // pixel, line, band spacing
    };
    if res != CPLErr::CE_None { return Err( last_gdal_error()) }
    Ok(())
}


/// the stored data type of raster bands
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum PixelType { U8, I8, U16, I16, U32, I32, U64, I64, F32, F64 }

impl PixelType {
    /// the standard (GDAL, VRT) name of the type, e.g. "UInt16" or "Float32"
    pub fn name (&self)->&'static str {
        match self { PixelType::U8 => "Byte", PixelType::I8 => "Int8", PixelType::U16 => "UInt16", PixelType::I16 => "Int16",
                     PixelType::U32 => "UInt32", PixelType::I32 => "Int32", PixelType::U64 => "UInt64", PixelType::I64 => "Int64",
                     PixelType::F32 => "Float32", PixelType::F64 => "Float64" }
    }

    pub fn size_bytes (&self)->usize {
        match self { PixelType::U8 | PixelType::I8 => 1, PixelType::U16 | PixelType::I16 => 2,
                     PixelType::U32 | PixelType::I32 | PixelType::F32 => 4, _ => 8 }
    }

    pub(crate) fn from_gdal (t: GdalDataType)->Option<Self> {
        match t {
            GdalDataType::UInt8 => Some(PixelType::U8), GdalDataType::Int8 => Some(PixelType::I8),
            GdalDataType::UInt16 => Some(PixelType::U16), GdalDataType::Int16 => Some(PixelType::I16),
            GdalDataType::UInt32 => Some(PixelType::U32), GdalDataType::Int32 => Some(PixelType::I32),
            GdalDataType::UInt64 => Some(PixelType::U64), GdalDataType::Int64 => Some(PixelType::I64),
            GdalDataType::Float32 => Some(PixelType::F32), GdalDataType::Float64 => Some(PixelType::F64),
            _ => None
        }
    }
}

/// the Rust types we can use for raster band values
pub trait Pixel: GdalType + Copy + Default + PartialEq + Send + Sync + 'static {
    const PIXEL_TYPE: PixelType;
    /// `v` converted with Rust `as` semantics (saturating for integer types)
    fn from_f64 (v: f64)->Self;
    fn to_f64 (self)->f64;
}
macro_rules! impl_pixel { ($($t:ty => $p:ident),*) => { $(
    impl Pixel for $t {
        const PIXEL_TYPE: PixelType = PixelType::$p;
        fn from_f64 (v: f64)->Self { v as $t }
        fn to_f64 (self)->f64 { self as f64 }
    }
)* } }
impl_pixel!( u8 => U8, i8 => I8, u16 => U16, i16 => I16, u32 => U32, i32 => I32, u64 => U64, i64 => I64, f32 => F32, f64 => F64);

/// properties of a raster band
#[derive(Debug,Clone,Default,PartialEq)]
pub struct BandInfo {
    pub nodata: Option<f64>,
    pub description: Option<String>,
    /// physical value = stored value * scale + offset
    pub scale: Option<f64>,
    pub offset: Option<f64>,
    /// (key,value) pairs of the default metadata domain (e.g. GRIB_ELEMENT)
    pub metadata: Vec<(String,String)>,
    /// RGBA color table of paletted (8/16 bit integer) bands, indexed by the stored value
    pub palette: Option<Vec<[u8;4]>>,
    /// number of overview levels (only set when read from a file)
    pub n_overviews: usize,
    /// stored type of the band (only set when read from a file)
    pub pixel_type: Option<PixelType>,
    /// (width,height) of the storage blocks (tiles or strips, only set when read from a file)
    pub block_size: (usize,usize),
}

impl BandInfo {
    pub fn new (nodata: Option<f64>)->Self { BandInfo { nodata, ..Default::default() } }

    pub fn with_description (mut self, descr: &str)->Self { self.description = Some(descr.to_string()); self }

    pub fn with_palette (mut self, palette: &[[u8;4]])->Self { self.palette = Some(palette.to_vec()); self }

    pub fn with_metadata (mut self, kvs: &[(&str,&str)])->Self {
        for (k,v) in kvs { self.set_metadata_item( k, v) }
        self
    }

    pub fn metadata_item (&self, key: &str)->Option<&str> { metadata_item( &self.metadata, key) }

    pub fn set_metadata_item (&mut self, key: &str, value: &str) { set_metadata_item( &mut self.metadata, key, value) }
}

fn metadata_item<'a> (md: &'a [(String,String)], key: &str)->Option<&'a str> {
    md.iter().find( |(k,_)| k == key).map( |(_,v)| v.as_str())
}

fn set_metadata_item (md: &mut Vec<(String,String)>, key: &str, value: &str) {
    match md.iter_mut().find( |(k,_)| k == key) {
        Some(e) => e.1 = value.to_string(),
        None => md.push( (key.to_string(), value.to_string()))
    }
}

/// raster file properties (without band data)
#[derive(Debug,Clone)]
pub struct RasterInfo {
    pub grid: GeoGrid,
    /// short name of the file format (GDAL driver), e.g. "GTiff" or "GRIB"
    pub format: String,
    /// stored type of the first band (GDAL rasters can have bands of different types)
    pub pixel_type: Option<PixelType>,
    pub band_info: Vec<BandInfo>,
    /// (key,value) pairs of the default dataset metadata domain
    pub metadata: Vec<(String,String)>,
}

impl RasterInfo {
    pub fn n_bands (&self)->usize { self.band_info.len() }

    /// properties of band number `band` (1-based)
    pub fn band (&self, band: usize)->Option<&BandInfo> { self.band_info.get( band.wrapping_sub(1)) }

    /// value of metadata item `key` for band number `band` (1-based)
    pub fn band_metadata_item (&self, band: usize, key: &str)->Option<&str> { self.band( band)?.metadata_item( key) }

    /// value of dataset metadata item `key`
    pub fn metadata_item (&self, key: &str)->Option<&str> { metadata_item( &self.metadata, key) }

    /// band numbers (1-based) for which `pred` returns true for any of their metadata items
    pub fn find_bands (&self, pred: impl Fn(&str,&str)->bool)->Vec<usize> {
        self.band_info.iter().enumerate().filter( |(_,bi)| bi.metadata.iter().any( |(k,v)| pred(k,v))).map( |(i,_)| i+1).collect()
    }

    /// the first band number (1-based) that has all the given (key,value) metadata items
    pub fn find_band (&self, kvs: &[(&str,&str)])->Option<usize> {
        self.band_info.iter().position( |bi| kvs.iter().all( |(k,v)| bi.metadata_item(k) == Some(*v))).map( |i| i+1)
    }
}

/// a raster with all values of the selected bands in memory (row-major, top-down). This is the primary value type of
/// the odin_gdal API to read, compute and write raster data
#[derive(Debug,Clone)]
pub struct Raster<T: Pixel> {
    pub grid: GeoGrid,
    /// row-major values per band, each of `grid.width * grid.height` length
    pub bands: Vec<Vec<T>>,
    /// properties per band (same length as `bands`)
    pub band_info: Vec<BandInfo>,
    /// (key,value) pairs of the default dataset metadata domain
    pub metadata: Vec<(String,String)>,
}

impl<T: Pixel> Raster<T> {
    /// a raster with `n_bands` bands that are filled with `value`
    pub fn filled (grid: GeoGrid, n_bands: usize, value: T, nodata: Option<f64>)->Self {
        let len = grid.len();
        Raster { grid, bands: vec![ vec![value; len]; n_bands], band_info: vec![BandInfo::new(nodata); n_bands], metadata: Vec::new() }
    }

    /// a single band raster from row-major `values`
    pub fn from_values (grid: GeoGrid, values: Vec<T>, nodata: Option<f64>)->Result<Self> {
        Self::from_bands( grid, vec![values], nodata)
    }

    /// a raster from row-major band `values` that all have the same `nodata` value
    pub fn from_bands (grid: GeoGrid, bands: Vec<Vec<T>>, nodata: Option<f64>)->Result<Self> {
        let n = bands.len();
        let raster = Raster { grid, bands, band_info: vec![BandInfo::new(nodata); n], metadata: Vec::new() };
        raster.check_size()?;
        Ok( raster )
    }

    pub fn width (&self)->usize { self.grid.width }
    pub fn height (&self)->usize { self.grid.height }
    pub fn n_bands (&self)->usize { self.bands.len() }

    /// value of band index `bi` (0-based) at (`col`,`row`)
    pub fn get (&self, bi: usize, col: usize, row: usize)->T { self.bands[bi][row * self.grid.width + col] }

    pub fn set (&mut self, bi: usize, col: usize, row: usize, v: T) { let w = self.grid.width; self.bands[bi][row * w + col] = v }

    /// nodata value of band index `bi` (0-based)
    pub fn nodata (&self, bi: usize)->Option<f64> { self.band_info.get( bi).and_then( |b| b.nodata) }

    /// add a band with row-major `values`
    pub fn push_band (&mut self, values: Vec<T>, info: BandInfo)->Result<()> {
        if values.len() != self.grid.len() { return Err( misc_error( format!("{} values for {}x{} grid", values.len(), self.grid.width, self.grid.height))) }
        self.bands.push( values);
        self.band_info.push( info);
        Ok(())
    }

    /// value of metadata item `key` of band index `bi` (0-based)
    pub fn band_metadata_item (&self, bi: usize, key: &str)->Option<&str> { self.band_info.get( bi)?.metadata_item( key) }

    /// set metadata item `key` of band index `bi` (0-based)
    pub fn set_band_metadata_item (&mut self, bi: usize, key: &str, value: &str) { self.band_info[bi].set_metadata_item( key, value) }

    /// value of dataset metadata item `key`
    pub fn metadata_item (&self, key: &str)->Option<&str> { metadata_item( &self.metadata, key) }

    pub fn set_metadata_item (&mut self, key: &str, value: &str) { set_metadata_item( &mut self.metadata, key, value) }

    /// is `v` a nodata (declared nodata or NaN) value of band index `bi` (0-based)
    pub fn is_nodata (&self, bi: usize, v: T)->bool {
        let v = v.to_f64();
        v.is_nan() || self.nodata( bi) == Some(v)
    }

    /// (min..max) range of the valid (non-nodata, non-NaN) values of band index `bi` (0-based), `None` if there are none
    pub fn value_range (&self, bi: usize)->Option<Range<f64>> {
        let (mut min, mut max) = (f64::MAX, f64::MIN);
        for v in &self.bands[bi] {
            if !self.is_nodata( bi, *v) {
                let v = v.to_f64();
                if v < min { min = v }
                if v > max { max = v }
            }
        }
        if min <= max { Some(min..max) } else { None }
    }

    /// (lower..upper) quantile estimates (0..1) of the valid values of band index `bi` (0-based)
    pub fn percentile_range (&self, bi: usize, pct_range: Range<f64>)->Option<Range<f64>> {
        let mut digest = TDigest::new_with_size(100);
        for v in &self.bands[bi] {
            if !self.is_nodata( bi, *v) { digest.push( v.to_f64()) }
        }
        digest.flush();
        Some( digest.estimate_quantile( pct_range.start)? .. digest.estimate_quantile( pct_range.end)? )
    }

    /// the quantile range if `pct_range` is set, the (min..max) value range otherwise
    pub fn adjusted_value_range (&self, bi: usize, pct_range: Option<Range<f64>>)->Option<Range<f64>> {
        match pct_range {
            Some(r) => self.percentile_range( bi, r),
            None => self.value_range( bi)
        }
    }

    /// the (cell index) bounds of all valid (non-nodata) values of band index `bi` (0-based). This is empty if the
    /// band has no valid values and the whole raster if the band has no nodata value
    pub fn exterior_data_bounds (&self, bi: usize)->IndexBounds2D {
        let (w, h) = (self.grid.width, self.grid.height);
        if self.nodata( bi).is_none() { return IndexBounds2D::new( 0, 0, w, h) }

        let (mut c0, mut c1, mut r0, mut r1) = (w, 0, h, 0); // c1, r1 are exclusive
        for (row, line) in self.bands[bi].chunks( w).enumerate() {
            if let Some(i0) = line.iter().position( |v| !self.is_nodata( bi, *v)) {
                let i1 = line.iter().rposition( |v| !self.is_nodata( bi, *v)).unwrap_or( i0) + 1;
                c0 = c0.min( i0);
                c1 = c1.max( i1);
                r0 = r0.min( row);
                r1 = row + 1;
            }
        }
        if c0 >= c1 { IndexBounds2D::new( 0, 0, 0, 0) } else { IndexBounds2D::new( c0, r0, c1 - c0, r1 - r0) }
    }

    /// a copy of the cell window `bounds` (all bands)
    pub fn crop (&self, bounds: &IndexBounds2D)->Result<Raster<T>> {
        let (w, h) = (self.grid.width, self.grid.height);
        let (x0, y0, cw, ch) = (bounds.left, bounds.top, bounds.width, bounds.height);
        if x0 + cw > w || y0 + ch > h { return Err( misc_error( format!("crop window {x0},{y0} {cw}x{ch} outside of {w}x{h} raster"))) }

        let bands = self.bands.iter().map( |vs| {
            let mut c = Vec::with_capacity( cw * ch);
            for row in y0..y0+ch { c.extend_from_slice( &vs[row*w + x0 .. row*w + x0 + cw]) }
            c
        }).collect();
        Ok( Raster { grid: self.grid.window( x0, y0, cw, ch), bands, band_info: self.band_info.clone(), metadata: self.metadata.clone() } )
    }

    /// replace all `src` values of band index `bi` (0-based) with `tgt` and return the number of replaced values
    pub fn replace_value (&mut self, bi: usize, src: T, tgt: T)->usize {
        let mut n = 0;
        for v in self.bands[bi].iter_mut() {
            if *v == src { *v = tgt; n += 1 }
        }
        n
    }

    fn check_size (&self)->Result<()> {
        let (w, h) = (self.grid.width, self.grid.height);
        if let Some((i,v)) = self.bands.iter().enumerate().find( |(_,v)| v.len() != w * h) {
            return Err( misc_error( format!("band {} has {} values for {w}x{h} grid", i+1, v.len())))
        }
        if self.band_info.len() != self.bands.len() {
            return Err( misc_error( format!("{} band infos for {} bands", self.band_info.len(), self.bands.len())))
        }
        Ok(())
    }

    pub(crate) fn to_mem_ds (&self)->Result<Dataset> {
        let mut ds = self.grid.create_mem_ds::<T>( self.bands.len())?;
        self.write_bands( &mut ds)?;
        Ok(ds)
    }

    fn write_bands (&self, ds: &mut Dataset)->Result<()> {
        self.check_size()?;
        let (w, h) = (self.grid.width, self.grid.height);
        for (k,v) in &self.metadata { ds.set_metadata_item( k, v, "")? }
        for (i, (values, info)) in self.bands.iter().zip( self.band_info.iter()).enumerate() {
            let mut band = ds.rasterband( i+1)?;
            write_band_info( &mut band, info)?;
            band.write( (0,0), (w,h), &mut Buffer::new( (w,h), values.clone()))?;
        }
        Ok(())
    }
}

fn write_band_info (band: &mut RasterBand, info: &BandInfo)->Result<()> {
    if info.nodata.is_some() { band.set_no_data_value( info.nodata)? }
    if let Some(d) = &info.description { band.set_description( d)? }
    if let Some(s) = info.scale { band.set_scale( s)? }
    if let Some(o) = info.offset { band.set_offset( o)? }
    for (k,v) in &info.metadata { band.set_metadata_item( k, v, "")? }
    if let Some(palette) = &info.palette {
        let mut ct = ColorTable::new( PaletteInterpretation::Rgba);
        for (i, c) in palette.iter().enumerate() {
            ct.set_color_entry( i as u16, &ColorEntry::rgba( c[0] as i16, c[1] as i16, c[2] as i16, c[3] as i16));
        }
        band.set_color_table( &ct);
    }
    Ok(())
}

fn read_palette (band: &RasterBand)->Option<Vec<[u8;4]>> {
    band.color_table().map( |ct| {
        (0..ct.entry_count()).map( |i| {
            ct.entry_as_rgb( i).map( |c| [c.r as u8, c.g as u8, c.b as u8, c.a as u8]).unwrap_or( [0,0,0,0])
        }).collect()
    })
}

fn read_band_info (band: &RasterBand)->BandInfo {
    BandInfo {
        nodata: band.no_data_value(),
        description: band.description().ok().filter( |d| !d.is_empty()),
        scale: band.scale(),
        offset: band.offset(),
        metadata: band.metadata().filter( |e| e.domain.is_empty()).map( |e| (e.key, e.value)).collect(),
        palette: read_palette( band),
        n_overviews: band.overview_count().unwrap_or(0).max(0) as usize,
        pixel_type: PixelType::from_gdal( band.band_type()),
        block_size: band.block_size(),
    }
}

fn dataset_metadata (ds: &Dataset)->Vec<(String,String)> {
    ds.metadata().filter( |e| e.domain.is_empty()).map( |e| (e.key, e.value)).collect()
}

fn dataset_band_numbers (ds: &Dataset, bands: &[usize])->Result<Vec<usize>> {
    let n = ds.raster_count();
    if bands.is_empty() { return Ok( (1..=n).collect()) }
    if let Some(b) = bands.iter().find( |b| **b == 0 || **b > n) { return Err( misc_error( format!("invalid band number {b} (1..{n})"))) }
    Ok( bands.to_vec())
}

/// read the properties of a raster file without its band data
pub fn read_raster_info (path: impl AsRef<Path>)->Result<RasterInfo> {
    let path = path.as_ref();
    let ds = Dataset::open( path).map_err( |e| misc_error( format!("failed to open raster {path:?}: {e}")))?;
    let grid = GeoGrid::from_dataset( &ds)?;
    let n_bands = ds.raster_count();
    let mut band_info = Vec::with_capacity( n_bands);
    let mut pixel_type = None;
    for i in 1..=n_bands {
        let band = ds.rasterband( i)?;
        if i == 1 { pixel_type = PixelType::from_gdal( band.band_type()) }
        band_info.push( read_band_info( &band));
    }
    let format = ds.driver().short_name();
    Ok( RasterInfo { grid, format, pixel_type, band_info, metadata: dataset_metadata( &ds) })
}

/// read the given bands (1-based band numbers, all bands if empty) of a raster file, converted to `T`
pub fn read_raster<T: Pixel> (path: impl AsRef<Path>, bands: &[usize])->Result<Raster<T>> {
    let path = path.as_ref();
    let ds = Dataset::open( path).map_err( |e| misc_error( format!("failed to open raster {path:?}: {e}")))?;
    let (w, h) = ds.raster_size();
    read_raster_window_from_ds( &ds, bands, 0, 0, w, h)
}

/// read the cell window (`x0`,`y0`,`width`,`height`) of the given bands (1-based, all if empty) of a raster file
pub fn read_raster_window<T: Pixel> (path: impl AsRef<Path>, bands: &[usize], x0: usize, y0: usize, width: usize, height: usize)->Result<Raster<T>> {
    let path = path.as_ref();
    let ds = Dataset::open( path).map_err( |e| misc_error( format!("failed to open raster {path:?}: {e}")))?;
    read_raster_window_from_ds( &ds, bands, x0, y0, width, height)
}

pub(crate) fn read_raster_window_from_ds<T: Pixel> (ds: &Dataset, bands: &[usize], x0: usize, y0: usize, width: usize, height: usize)->Result<Raster<T>> {
    let (w, h) = ds.raster_size();
    if x0 + width > w || y0 + height > h { return Err( misc_error( format!("window {x0},{y0} {width}x{height} outside of {w}x{h} raster"))) }
    let grid = GeoGrid::from_dataset( ds)?.window( x0, y0, width, height);
    let band_nums = dataset_band_numbers( ds, bands)?;
    let mut values = Vec::with_capacity( band_nums.len());
    let mut band_info = Vec::with_capacity( band_nums.len());
    for b in band_nums {
        let band = ds.rasterband( b)?;
        band_info.push( read_band_info( &band));
        let buf = band.read_as::<T>( (x0 as isize, y0 as isize), (width, height), (width, height), None)?;
        values.push( buf.into_shape_and_vec().1);
    }
    Ok( Raster { grid, bands: values, band_info, metadata: dataset_metadata( ds) })
}

/// raster output formats
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum RasterFormat { GTiff, Cog, Png, Jpeg, Webp }

impl RasterFormat {
    fn driver_name (&self)->&'static str {
        match self { RasterFormat::GTiff => "GTiff", RasterFormat::Cog => "COG", RasterFormat::Png => "PNG",
                     RasterFormat::Jpeg => "JPEG", RasterFormat::Webp => "WEBP" }
    }

    /// the format for a file extension (tif, tiff, png, jpg, jpeg, webp). TIFF files are written as plain GeoTIFF
    pub fn from_extension (ext: &str)->Option<Self> {
        match ext.to_lowercase().as_str() {
            "tif" | "tiff" => Some(RasterFormat::GTiff), "png" => Some(RasterFormat::Png),
            "jpg" | "jpeg" => Some(RasterFormat::Jpeg), "webp" => Some(RasterFormat::Webp), _ => None
        }
    }

    pub fn from_path (path: &Path)->Option<Self> { path.extension().and_then( |e| e.to_str()).and_then( Self::from_extension) }

    /// can this format be written incrementally (otherwise the raster is created in memory and copied)
    fn supports_create (&self)->bool { *self == RasterFormat::GTiff }

    /// is this a plain image format (no GeoTIFF)
    pub fn is_image (&self)->bool { matches!( self, RasterFormat::Png | RasterFormat::Jpeg | RasterFormat::Webp) }

    /// does this format store a nodata value per band (TIFF has a single nodata value for all bands)
    pub fn has_band_nodata (&self)->bool { !matches!( self, RasterFormat::GTiff | RasterFormat::Cog) }
}

/// GeoTIFF/COG compression
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Compression { None, Deflate, Lzw, Zstd, Lzma, Webp, Jpeg }

impl Compression {
    /// case insensitive GDAL compression name ("NONE", "DEFLATE", "LZW", "ZSTD", "LZMA", "WEBP", "JPEG")
    pub fn from_name (name: &str)->Option<Self> {
        match name.to_uppercase().as_str() {
            "NONE" => Some(Compression::None), "DEFLATE" => Some(Compression::Deflate), "LZW" => Some(Compression::Lzw),
            "ZSTD" => Some(Compression::Zstd), "LZMA" => Some(Compression::Lzma), "WEBP" => Some(Compression::Webp),
            "JPEG" => Some(Compression::Jpeg), _ => None
        }
    }

    pub fn is_lossy (&self)->bool { !self.is_lossless() }

    fn name (&self)->&'static str {
        match self { Compression::None => "NONE", Compression::Deflate => "DEFLATE", Compression::Lzw => "LZW", Compression::Zstd => "ZSTD",
                     Compression::Lzma => "LZMA", Compression::Webp => "WEBP", Compression::Jpeg => "JPEG" }
    }
    fn is_lossless (&self)->bool { !matches!( self, Compression::Webp | Compression::Jpeg) }
}

/// resampling algorithms. Warping supports all of them, overviews and resampled reads only `Nearest`..`Mode`
/// (and overviews also `Rms`)
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Resampling { Nearest, Bilinear, Cubic, CubicSpline, Lanczos, Average, Mode, Max, Min, Med, Q1, Q3, Sum, Rms }

impl Resampling {
    /// the (gdalwarp -r) name of the algorithm, e.g. "near" or "bilinear"
    pub fn name (&self)->&'static str { self.to_resample_alg().name() }

    /// case insensitive gdalwarp name ("near"|"nearest", "bilinear", "cubic", .. "rms")
    pub fn from_name (name: &str)->Option<Self> { warp::ResampleAlg::from_name( name).map( Self::from) }

    fn overview_name (&self)->Result<&'static str> {
        match self { Resampling::Nearest => Ok("NEAREST"), Resampling::Bilinear => Ok("BILINEAR"), Resampling::Cubic => Ok("CUBIC"),
                     Resampling::CubicSpline => Ok("CUBICSPLINE"), Resampling::Lanczos => Ok("LANCZOS"), Resampling::Average => Ok("AVERAGE"),
                     Resampling::Mode => Ok("MODE"), Resampling::Rms => Ok("RMS"),
                     _ => Err( misc_error( format!("{self:?} resampling not supported for overviews"))) }
    }
}

impl From<warp::ResampleAlg> for Resampling {
    fn from (a: warp::ResampleAlg)->Self {
        use warp::ResampleAlg as RA;
        match a { RA::NearestNeighbour => Resampling::Nearest, RA::Bilinear => Resampling::Bilinear, RA::Cubic => Resampling::Cubic,
                  RA::CubicSpline => Resampling::CubicSpline, RA::Lanczos => Resampling::Lanczos, RA::Average => Resampling::Average,
                  RA::Mode => Resampling::Mode, RA::Max => Resampling::Max, RA::Min => Resampling::Min, RA::Med => Resampling::Med,
                  RA::Q1 => Resampling::Q1, RA::Q3 => Resampling::Q3, RA::Sum => Resampling::Sum, RA::RMS => Resampling::Rms }
    }
}

/// options for writing rasters. Options that don't apply to a format are ignored
#[derive(Debug,Clone)]
pub struct WriteOptions {
    pub format: RasterFormat,
    pub compression: Compression,
    /// quality (1..100) for lossy compression and formats (WEBP, JPEG). Quality 100 means lossless for WEBP images
    pub quality: Option<u8>,
    /// tile size of tiled GeoTIFFs (COGs are always tiled)
    pub tile_size: Option<usize>,
    /// create overviews with the given resampling (COGs always have overviews)
    pub overviews: Option<Resampling>,
    /// explicit overview levels (e.g. `[2,4,8,16]`). Default is 2,4,8.. down to 256 cells
    pub overview_levels: Option<Vec<usize>>,
    /// TIFF predictor for lossless compression (2: horizontal differencing, 3: floating point)
    pub predictor: Option<u8>,
    /// number of threads for compression and overviews (None: all CPUs)
    pub threads: Option<usize>,
    /// write a world file (`.wld`) and a `.prj` file with the CRS WKT for image formats (PNG, JPEG, WEBP)
    pub world_file: bool,
}

impl WriteOptions {
    pub fn new (format: RasterFormat)->Self {
        WriteOptions { format, compression: Compression::None, quality: None, tile_size: None, overviews: None, overview_levels: None, predictor: None, threads: None, world_file: false }
    }
    /// plain GeoTIFF with DEFLATE compression
    pub fn gtiff ()->Self { WriteOptions { compression: Compression::Deflate, ..Self::new( RasterFormat::GTiff) } }
    /// cloud optimized GeoTIFF with DEFLATE compression
    pub fn cog ()->Self { WriteOptions { compression: Compression::Deflate, ..Self::new( RasterFormat::Cog) } }
    /// options derived from the file extension of `path` (DEFLATE compressed GeoTIFF for TIFF files)
    pub fn for_path (path: &Path)->Result<Self> {
        match RasterFormat::from_path( path) {
            Some(RasterFormat::GTiff) => Ok( Self::gtiff()),
            Some(f) => Ok( Self::new( f)),
            None => Err( misc_error( format!("unknown raster format for {path:?}")))
        }
    }

    pub fn with_compression (mut self, c: Compression)->Self { self.compression = c; self }
    pub fn with_quality (mut self, q: u8)->Self { self.quality = Some(q.clamp(1,100)); self }
    pub fn with_tiles (mut self, size: usize)->Self { self.tile_size = Some(size); self }
    pub fn with_overviews (mut self, r: Resampling)->Self { self.overviews = Some(r); self }
    pub fn with_overview_levels (mut self, r: Resampling, levels: &[usize])->Self {
        self.overviews = Some(r); self.overview_levels = Some(levels.to_vec()); self
    }
    /// horizontal differencing predictor (PREDICTOR=2)
    pub fn with_predictor (mut self)->Self { self.predictor = Some(2); self }
    pub fn with_predictor_value (mut self, p: u8)->Self { self.predictor = Some(p); self }
    pub fn with_threads (mut self, n: usize)->Self { self.threads = Some(n); self }
    pub fn with_world_file (mut self)->Self { self.world_file = true; self }

    fn creation_options (&self)->RasterCreationOptions {
        let mut opts: Vec<String> = Vec::new();
        let threads = self.threads.map( |n| n.to_string()).unwrap_or( "ALL_CPUS".into());
        match self.format {
            RasterFormat::GTiff | RasterFormat::Cog => {
                if self.format == RasterFormat::GTiff {
                    if let Some(ts) = self.tile_size { opts.extend( ["TILED=YES".into(), format!("BLOCKXSIZE={ts}"), format!("BLOCKYSIZE={ts}")]) }
                    opts.push( "BIGTIFF=IF_SAFER".into());
                } else {
                    if let Some(ts) = self.tile_size { opts.push( format!("BLOCKSIZE={ts}")) }
                    if let Some(name) = self.overviews.and_then( |r| r.overview_name().ok()) { opts.push( format!("OVERVIEW_RESAMPLING={name}")) }
                    opts.push( "BIGTIFF=IF_SAFER".into());
                }
                opts.push( format!("NUM_THREADS={threads}"));
                if self.compression != Compression::None { opts.push( format!("COMPRESS={}", self.compression.name())) }
                if let Some(p) = self.predictor {
                    if self.compression.is_lossless() && self.compression != Compression::None { opts.push( format!("PREDICTOR={p}")) }
                }
                if let Some(q) = self.quality {
                    match self.compression {
                        Compression::Webp => opts.push( if self.format == RasterFormat::Cog { format!("QUALITY={q}") } else { format!("WEBP_LEVEL={q}") }),
                        Compression::Jpeg => opts.push( if self.format == RasterFormat::Cog { format!("QUALITY={q}") } else { format!("JPEG_QUALITY={q}") }),
                        _ => {}
                    }
                }
            }
            RasterFormat::Jpeg => { if let Some(q) = self.quality { opts.push( format!("QUALITY={q}")) } }
            RasterFormat::Webp => match self.quality {
                Some(q) if q >= 100 => opts.push( "LOSSLESS=YES".into()),
                Some(q) => opts.push( format!("QUALITY={q}")),
                None => {}
            }
            RasterFormat::Png => {}
        }
        if self.world_file && self.format.is_image() { opts.push( "WORLDFILE=YES".into()) }
        RasterCreationOptions::from_iter( opts.iter().map( |s| s.as_str()))
    }
}

/// write `raster` to `path` in the format and with the options of `opts`. The file is written to a temporary path first
/// and then renamed, i.e. readers never see partially written files
pub fn write_raster<T: Pixel> (path: impl AsRef<Path>, raster: &Raster<T>, opts: &WriteOptions)->Result<()> {
    let path = path.as_ref();
    let tmp_path = tmp_write_path( path);
    let res = write_raster_to( &tmp_path, raster, opts);
    match res {
        Ok(()) => {
            rename_written( &tmp_path, path)?;
            if opts.world_file && opts.format.is_image() { write_world_side_files( &tmp_path, path, raster.grid.crs.as_ref())? }
            Ok(())
        }
        Err(e) => {
            let _ = fs::remove_file( &tmp_path); let _ = fs::remove_file( aux_path( &tmp_path)); let _ = fs::remove_file( tmp_path.with_extension("wld"));
            Err(e)
        }
    }
}

/// rename the world file the driver wrote for `tmp_path` and add a `.prj` file with the CRS WKT (if there is a CRS)
fn write_world_side_files (tmp_path: &Path, path: &Path, crs: Option<&Crs>)->Result<()> {
    let tmp_wld = tmp_path.with_extension("wld");
    if tmp_wld.is_file() { fs::rename( &tmp_wld, path.with_extension("wld"))? }
    if let Some(crs) = crs { fs::write( path.with_extension("prj"), crs.to_wkt()?)? }
    Ok(())
}

/// GDAL PAM side car file of `path` (used by formats that can't store all metadata, e.g. the CRS of PNGs)
fn aux_path (path: &Path)->PathBuf {
    let mut p = path.as_os_str().to_os_string();
    p.push( ".aux.xml");
    PathBuf::from(p)
}

fn rename_written (tmp_path: &Path, path: &Path)->Result<()> {
    let tmp_aux = aux_path( tmp_path);
    if tmp_aux.is_file() { fs::rename( &tmp_aux, aux_path( path))? }
    fs::rename( tmp_path, path)?;
    Ok(())
}

fn tmp_write_path (path: &Path)->PathBuf {
    let ext = path.extension().and_then( |e| e.to_str()).unwrap_or( "tmp");
    path.with_extension( format!("tmp.{ext}")) // keep the extension since some drivers check it
}

fn write_raster_to<T: Pixel> (path: &Path, raster: &Raster<T>, opts: &WriteOptions)->Result<()> {
    check_nodata( opts.format, &raster.band_info.iter().map( |b| b.nodata).collect::<Vec<_>>())?;
    let driver = DriverManager::get_driver_by_name( opts.format.driver_name())?;
    let co = opts.creation_options();
    if opts.format.supports_create() {
        let mut ds = driver.create_with_band_type_with_options::<T,_>( path, raster.grid.width, raster.grid.height, raster.bands.len(), &co)?;
        raster.grid.set_on_dataset( &mut ds)?;
        raster.write_bands( &mut ds)?;
        if let Some(r) = opts.overviews { build_overviews( &mut ds, raster.grid.width, raster.grid.height, r, opts.overview_levels.as_deref())? }
    } else {
        let mem_ds = raster.to_mem_ds()?;
        mem_ds.create_copy( &driver, path, &co)?;
    }
    Ok(())
}

/// reject different per-band nodata values for formats that only store one, since that would silently turn valid values
/// of other bands into nodata
fn check_nodata (format: RasterFormat, nodata: &[Option<f64>])->Result<()> {
    if !format.has_band_nodata() {
        if let Some(first) = nodata.first() {
            if nodata.iter().any( |nd| nd != first) {
                return Err( misc_error( format!("{format:?} only supports a single nodata value for all bands: {nodata:?}")))
            }
        }
    }
    Ok(())
}

/// build the given overview levels, or 2,4,8.. down to tiles of 256 cells
fn build_overviews (ds: &mut Dataset, width: usize, height: usize, r: Resampling, levels: Option<&[usize]>)->Result<()> {
    let mut levels: Vec<i32> = levels.unwrap_or(&[]).iter().map( |l| *l as i32).collect();
    if levels.is_empty() {
        let mut f = 2;
        while width.max(height) / f >= 256 { levels.push( f as i32); f *= 2; }
    }
    if !levels.is_empty() { ds.build_overviews( r.overview_name()?, &levels, &[])? }
    Ok(())
}

/// incremental writer for large (GeoTIFF) rasters that are computed in row strips, to avoid having to keep all values
/// in memory. Data is written to a temporary file that is renamed when the writer is finished. Strips should be
/// multiples of the tile size if the output is tiled
pub struct RasterWriter<T: Pixel> {
    ds: Option<Dataset>,
    path: PathBuf,
    tmp_path: PathBuf,
    grid: GeoGrid,
    n_bands: usize,
    opts: WriteOptions,
    _t: std::marker::PhantomData<T>,
}

impl<T: Pixel> RasterWriter<T> {
    /// create a writer for a raster with `n_bands` bands of type `T`. Only GeoTIFF output is supported
    pub fn create (path: impl AsRef<Path>, grid: &GeoGrid, n_bands: usize, nodata: Option<f64>, opts: &WriteOptions)->Result<Self> {
        if !opts.format.supports_create() { return Err( misc_error( format!("incremental writing not supported for {:?}", opts.format))) }
        let path = path.as_ref().to_path_buf();
        let tmp_path = tmp_write_path( &path);
        let driver = DriverManager::get_driver_by_name( opts.format.driver_name())?;
        let mut ds = driver.create_with_band_type_with_options::<T,_>( &tmp_path, grid.width, grid.height, n_bands, &opts.creation_options())?;
        grid.set_on_dataset( &mut ds)?;
        if nodata.is_some() { for b in 1..=n_bands { ds.rasterband(b)?.set_no_data_value( nodata)? } }
        Ok( RasterWriter { ds: Some(ds), path, tmp_path, grid: grid.clone(), n_bands, opts: opts.clone(), _t: std::marker::PhantomData })
    }

    /// set nodata, description, scale/offset, metadata and palette of band number `band` (1-based)
    pub fn set_band_info (&mut self, band: usize, info: &BandInfo)->Result<()> {
        let ds = self.ds.as_ref().ok_or( misc_error( "raster writer already finished".into()))?;
        write_band_info( &mut ds.rasterband( band)?, info)
    }

    /// set the color interpretations of the bands (e.g. for RGBA images, see [`ColorInterp`])
    pub fn set_color_interpretation (&mut self, interps: &[ColorInterp])->Result<()> {
        let ds = self.ds.as_ref().ok_or( misc_error( "raster writer already finished".into()))?;
        for (i, ci) in interps.iter().enumerate().take( self.n_bands) { ds.rasterband( i+1)?.set_color_interpretation( ci.to_gdal())? }
        Ok(())
    }

    /// write `rows` rows starting at row `y0` of band number `band` (1-based) from row-major `values`
    pub fn write_band_rows (&mut self, band: usize, y0: usize, rows: usize, values: &[T])->Result<()> {
        let ds = self.ds.as_ref().ok_or( misc_error( "raster writer already finished".into()))?;
        let w = self.grid.width;
        if values.len() != w * rows { return Err( misc_error( format!("{} values for {w}x{rows} rows", values.len()))) }
        ds.rasterband( band)?.write( (0, y0 as isize), (w, rows), &mut Buffer::new( (w, rows), values.to_vec()))?;
        Ok(())
    }

    /// write `rows` rows starting at row `y0` of all bands from pixel interleaved data (e.g. RGBA). Use this for lossy
    /// pixel interleaved compression (e.g. WEBP)
    pub fn write_interleaved_rows (&mut self, y0: usize, rows: usize, data: &[T])->Result<()> {
        let ds = self.ds.as_ref().ok_or( misc_error( "raster writer already finished".into()))?;
        write_interleaved_rows( ds, y0, self.grid.width, rows, self.n_bands, data)
    }

    /// build overviews (if configured), close and rename the file
    pub fn finish (mut self)->Result<()> {
        let mut ds = self.ds.take().ok_or( misc_error( "raster writer already finished".into()))?;
        if let Some(r) = self.opts.overviews {
            // (internal) overviews don't use the creation options, they are configured with thread local config options
            ds.flush_cache()?;
            let o = &self.opts;
            let mut cfg: Vec<(&str,String)> = vec![ ("GDAL_NUM_THREADS", o.threads.map( |n| n.to_string()).unwrap_or( "ALL_CPUS".into())) ];
            if o.compression != Compression::None { cfg.push( ("COMPRESS_OVERVIEW", o.compression.name().into())) }
            if let Some(p) = o.predictor { if o.compression.is_lossless() && o.compression != Compression::None { cfg.push( ("PREDICTOR_OVERVIEW", p.to_string())) } }
            if let Some(ts) = o.tile_size { cfg.push( ("GDAL_TIFF_OVR_BLOCKSIZE", ts.to_string())) }
            if let Some(q) = o.quality {
                match o.compression {
                    Compression::Webp => cfg.push( ("WEBP_LEVEL_OVERVIEW", q.to_string())),
                    Compression::Jpeg => cfg.push( ("JPEG_QUALITY_OVERVIEW", q.to_string())),
                    _ => {}
                }
            }
            for (k,v) in &cfg { gdal::config::set_thread_local_config_option( k, v)? }
            let res = build_overviews( &mut ds, self.grid.width, self.grid.height, r, o.overview_levels.as_deref());
            for (k,_) in &cfg { let _ = gdal::config::clear_thread_local_config_option( k); }
            res?
        }
        ds.close()?;
        rename_written( &self.tmp_path, &self.path)
    }
}

impl<T: Pixel> Drop for RasterWriter<T> {
    fn drop (&mut self) {
        if self.ds.take().is_some() { let _ = fs::remove_file( &self.tmp_path); } // not finished
    }
}

/// band color interpretations
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum ColorInterp { Gray, Red, Green, Blue, Alpha, Palette, Undefined }

impl ColorInterp {
    fn to_gdal (&self)->gdal::raster::ColorInterpretation {
        use gdal::raster::ColorInterpretation as CI;
        match self { ColorInterp::Gray => CI::GrayIndex, ColorInterp::Red => CI::RedBand, ColorInterp::Green => CI::GreenBand,
                     ColorInterp::Blue => CI::BlueBand, ColorInterp::Alpha => CI::AlphaBand, ColorInterp::Palette => CI::PaletteIndex,
                     ColorInterp::Undefined => CI::Undefined }
    }
}


/// coordinate transformation between two [`Crs`]s, using traditional GIS axis order (x=east/lon, y=north/lat)
pub struct CrsTransform {
    ct: CoordTransform,
}

impl CrsTransform {
    pub fn new (src: &Crs, tgt: &Crs)->Result<Self> {
        let ct = CoordTransform::new( &src.to_spatial_ref()?, &tgt.to_spatial_ref()?)?;
        Ok( CrsTransform { ct })
    }

    /// transform the coordinates of points in place
    pub fn transform_points (&self, xs: &mut [f64], ys: &mut [f64])->Result<()> {
        if xs.len() != ys.len() { return Err( misc_error( format!("different number of x ({}) and y ({}) coordinates", xs.len(), ys.len()))) }
        if xs.is_empty() { return Ok(()) }
        Ok( self.ct.transform_coords( xs, ys, &mut [])? )
    }

    pub fn transform_point (&self, x: f64, y: f64)->Result<(f64,f64)> {
        let (mut xs, mut ys) = ([x], [y]);
        self.transform_points( &mut xs, &mut ys)?;
        Ok( (xs[0], ys[0]) )
    }

    /// transform (west, south, east, north) bounds, i.e. the bounding box of the densified (21 points per edge) and
    /// transformed source bounds
    pub fn transform_bounds (&self, bounds: (f64,f64,f64,f64))->Result<(f64,f64,f64,f64)> {
        let [w,s,e,n] = self.ct.transform_bounds( &[bounds.0, bounds.1, bounds.2, bounds.3], 21)?;
        Ok( (w,s,e,n) )
    }
}

static NC_MEM_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// process wide lock for all GDAL operations that (directly or through the netCDF library) use libhdf5. Native HDF5
/// packages are usually not built thread-safe (e.g. homebrew HDF5 2.3.1 has no `H5_HAVE_THREADSAFE`), and the GDAL
/// netCDF and HDF5 drivers use different internal locks (the HDF5 driver does not lock multidim reads at all), i.e.
/// concurrent reads of netCDF-4 and HDF5 files (e.g. Sentinel-3 OLCI and JPSS VIIRS imports) can crash in libhdf5.
/// All [`NcFile`] and netCDF [`RasterReader`] operations (open, read, close) hold this lock. They are short compared to
/// what clients do with the data, so serializing them costs little throughput
static HDF5_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn hdf5_lock ()->std::sync::MutexGuard<'static,()> {
    HDF5_LOCK.lock().unwrap_or_else( |e| e.into_inner()) // a panic in another holder does not invalidate libhdf5 state
}

/// read access to netCDF (and HDF5) files with groups, variables (multi-dimensional arrays) and attributes, either as
/// files or from memory (e.g. data that was downloaded from S3). Variables in nested groups are referenced by their
/// group path (e.g. `/All_Data/VIIRS-I1-SDR_All/Reflectance`). Variable values are returned as flat (row-major) vectors
pub struct NcFile {
    ds: Option<Dataset>,
    mem_path: Option<String>,
}

impl NcFile {
    /// open a netCDF file
    pub fn open (path: impl AsRef<Path>)->Result<Self> {
        let _lock = hdf5_lock();
        Self::open_locked( path)
    }

    fn open_locked (path: impl AsRef<Path>)->Result<Self> {
        silence_hdf5_current_thread(); // TODO - remove when the GDAL NetCDF driver is fixed (see silence_hdf5_current_thread)
        let opts = DatasetOptions { open_flags: GdalOpenFlags::GDAL_OF_MULTIDIM_RASTER, ..Default::default() };
        let ds = Dataset::open_ex( path.as_ref(), opts)?;
        Ok( NcFile { ds: Some(ds), mem_path: None })
    }

    /// open netCDF data in memory. `name` is only used to make debugging output more readable (e.g. the S3 object name)
    pub fn from_bytes (name: &str, data: Vec<u8>)->Result<Self> {
        let n = NC_MEM_COUNTER.fetch_add( 1, std::sync::atomic::Ordering::Relaxed);
        let name = name.rsplit('/').next().unwrap_or( name);
        let mem_path = format!("/vsimem/odin_nc_{n}_{name}");
        let _lock = hdf5_lock();
        gdal::vsi::create_mem_file( &mem_path, data)?;
        match Self::open_locked( &mem_path) {
            Ok(mut nc) => { nc.mem_path = Some(mem_path); Ok(nc) }
            Err(e) => { let _ = gdal::vsi::unlink_mem_file( &mem_path); Err(e) }
        }
    }

    fn root (&self)->Result<gdal::raster::Group<'_>> {
        Ok( self.ds.as_ref().ok_or( misc_error( "netCDF file closed".into()))?.root_group()? )
    }

    /// variable `var` is either the name of a root group variable or a group path such as
    /// `/All_Data/VIIRS-I1-SDR_All/Reflectance` (HDF5 files often store their arrays in nested groups)
    fn with_var<R> (&self, var: &str, f: impl FnOnce(&gdal::raster::MDArray)->Result<R>)->Result<R> {
        let _lock = hdf5_lock();
        let mut group = self.root()?;
        let mut elems: Vec<&str> = var.split('/').filter( |e| !e.is_empty()).collect();
        let name = elems.pop().ok_or_else( || misc_error( format!("invalid variable name '{var}'")))?;
        for g in elems {
            group = group.open_group( g, CslStringList::new()).map_err( |e| misc_error( format!("no group {g} for variable {var}: {e}")))?;
        }
        let a = group.open_md_array( name, CslStringList::new()).map_err( |e| misc_error( format!("no variable {var}: {e}")))?;
        f( &a)
    }

    /// string value of a global (root group) attribute
    pub fn attribute_string (&self, name: &str)->Result<String> {
        let _lock = hdf5_lock();
        Ok( self.root()?.attribute( name).map_err( |e| misc_error( format!("no attribute {name}: {e}")))?.read_as_string() )
    }

    /// numeric value of a global (root group) attribute
    pub fn attribute_f64 (&self, name: &str)->Result<f64> {
        let _lock = hdf5_lock();
        Ok( self.root()?.attribute( name).map_err( |e| misc_error( format!("no attribute {name}: {e}")))?.read_as_f64() )
    }

    /// dimension sizes of variable `var` (empty for scalars)
    pub fn var_shape (&self, var: &str)->Result<Vec<usize>> {
        self.with_var( var, |a| Ok( a.dimensions()?.iter().map( |d| d.size()).collect()))
    }

    /// total number of values of variable `var`
    pub fn var_len (&self, var: &str)->Result<usize> {
        self.with_var( var, |a| Ok( a.num_elements() as usize))
    }

    /// string value of attribute `attr` of variable `var`
    pub fn var_attribute_string (&self, var: &str, attr: &str)->Result<String> {
        self.with_var( var, |a| Ok( a.attribute( attr).map_err( |e| misc_error( format!("no attribute {var}.{attr}: {e}")))?.read_as_string()))
    }

    /// numeric value of attribute `attr` of variable `var`, `None` if the variable has no such attribute
    pub fn var_attribute_f64 (&self, var: &str, attr: &str)->Result<Option<f64>> {
        self.with_var( var, |a| Ok( a.attribute( attr).ok().map( |a| a.read_as_f64())))
    }

    /// raw (stored) values of variable `var`, converted to `T`. Note that `_Unsigned` is already handled
    pub fn read_var<T: Pixel> (&self, var: &str)->Result<Vec<T>> {
        self.with_var( var, |a| read_all::<T>( a))
    }

    /// physical values of variable `var`, i.e. with CF `scale_factor` and `add_offset` attributes applied
    pub fn read_var_scaled (&self, var: &str)->Result<Vec<f64>> {
        self.with_var( var, |a| {
            let scale = a.attribute("scale_factor").map( |a| a.read_as_f64()).unwrap_or(1.0);
            let offset = a.attribute("add_offset").map( |a| a.read_as_f64()).unwrap_or(0.0);
            let mut v = read_all::<f64>( a)?;
            if scale != 1.0 || offset != 0.0 { for x in v.iter_mut() { *x = *x * scale + offset } }
            Ok(v)
        })
    }

    /// physical value of a scalar (or the first value of a non-scalar) variable `var`
    pub fn read_scalar_scaled (&self, var: &str)->Result<f64> {
        self.read_var_scaled( var)?.first().copied().ok_or_else( || misc_error( format!("no value for {var}")))
    }
}

fn read_all<T: Pixel> (a: &gdal::raster::MDArray)->Result<Vec<T>> {
    let shape: Vec<usize> = a.dimensions()?.iter().map( |d| d.size()).collect();
    if shape.iter().any( |n| *n == 0) { return Ok( Vec::new()) }
    let origin = vec![0u64; shape.len()];
    let count: Vec<usize> = shape;
    Ok( a.read_as::<T>( origin, count)? )
}

impl Drop for NcFile {
    fn drop (&mut self) {
        let _lock = hdf5_lock();
        self.ds.take(); // close before we unlink the memory file
        if let Some(mem_path) = self.mem_path.take() { let _ = gdal::vsi::unlink_mem_file( &mem_path); }
    }
}


/// the target of a warp (reprojection/resampling) operation. Unspecified bounds, size or resolution are computed by
/// GDAL from the source raster
#[derive(Debug,Clone)]
pub struct WarpTarget {
    pub crs: Crs,
    /// (west, south, east, north) bounds in target `crs` units
    pub bounds: Option<(f64,f64,f64,f64)>,
    /// (width, height) in cells. Should be set together with `bounds` if the target has to cover them exactly
    pub size: Option<(usize,usize)>,
    /// (x, y) cell size in target `crs` units (exclusive with `size`)
    pub resolution: Option<(f64,f64)>,
    pub resampling: Resampling,
    /// value of source cells that are excluded from resampling (default is the source band nodata)
    pub src_nodata: Option<f64>,
    /// nodata value of the target bands (cells without source data)
    pub nodata: Option<f64>,
    /// copy band descriptions and metadata from the source (only used by [warp_file], [warp_raster] always copies them)
    pub copy_metadata: bool,
}

impl WarpTarget {
    pub fn new (crs: Crs)->Self {
        WarpTarget { crs, bounds: None, size: None, resolution: None, resampling: Resampling::Nearest, src_nodata: None, nodata: None, copy_metadata: false }
    }
    pub fn with_bounds (mut self, w: f64, s: f64, e: f64, n: f64)->Self { self.bounds = Some((w,s,e,n)); self }
    pub fn with_size (mut self, width: usize, height: usize)->Self { self.size = Some((width,height)); self }
    pub fn with_resolution (mut self, dx: f64, dy: f64)->Self { self.resolution = Some((dx,dy)); self }
    pub fn with_resampling (mut self, r: Resampling)->Self { self.resampling = r; self }
    pub fn with_src_nodata (mut self, nd: f64)->Self { self.src_nodata = Some(nd); self }
    pub fn with_nodata (mut self, nd: f64)->Self { self.nodata = Some(nd); self }
    pub fn with_copy_metadata (mut self)->Self { self.copy_metadata = true; self }
}

impl Resampling {
    pub(crate) fn to_resample_alg (&self)->warp::ResampleAlg {
        use warp::ResampleAlg as RA;
        match self { Resampling::Nearest => RA::NearestNeighbour, Resampling::Bilinear => RA::Bilinear, Resampling::Cubic => RA::Cubic,
                     Resampling::CubicSpline => RA::CubicSpline, Resampling::Lanczos => RA::Lanczos, Resampling::Average => RA::Average,
                     Resampling::Mode => RA::Mode, Resampling::Max => RA::Max, Resampling::Min => RA::Min, Resampling::Med => RA::Med,
                     Resampling::Q1 => RA::Q1, Resampling::Q3 => RA::Q3, Resampling::Sum => RA::Sum, Resampling::Rms => RA::RMS }
    }
}

/// warp (reproject/resample) all bands of `src` into a new in-memory raster
pub fn warp_raster<T: Pixel> (src: &Raster<T>, tgt: &WarpTarget)->Result<Raster<T>> {
    if src.grid.crs.is_none() { return Err( OdinGdalError::NoSpatialReferenceSystem) }
    let src_ds = src.to_mem_ds()?;
    let tgt_srs = tgt.crs.to_spatial_ref()?;
    let n = src.n_bands();

    let mut warper = warp::SimpleWarpBuilder::new( &src_ds, "")?;
    warper.set_tgt_format( "MEM")?;
    warper.set_tgt_srs( &tgt_srs);
    warper.set_resample_alg( tgt.resampling.to_resample_alg());
    if let Some((w,s,e,n)) = tgt.bounds { warper.set_tgt_extent( w, s, e, n); }
    if let Some((w,h)) = tgt.size { warper.set_tgt_size( w as i32, h as i32); }
    if let Some((dx,dy)) = tgt.resolution { warper.set_tgt_resolution( dx, dy); }
    if let Some(nd) = tgt.src_nodata { warper.set_src_nodatas( vec![nd; n]); }
    if let Some(nd) = tgt.nodata { warper.set_tgt_nodatas( vec![nd; n]); }
    let tgt_ds = warper.exec()?;

    let (w, h) = tgt_ds.raster_size();
    let mut raster: Raster<T> = read_raster_window_from_ds( &tgt_ds, &[], 0, 0, w, h)?;
    raster.grid.crs = Some( tgt.crs.clone()); // keep the requested definition (GDAL might return an equivalent WKT)
    for (bi, si) in raster.band_info.iter_mut().zip( src.band_info.iter()) {
        let nodata = if tgt.nodata.is_some() { tgt.nodata } else { bi.nodata };
        *bi = BandInfo { nodata, ..si.clone() };
    }
    raster.metadata = src.metadata.clone();
    Ok( raster )
}


/// warp (reproject/resample) the raster file (or GDAL path, e.g. a VRT) `src` into the file `dst` with the format and
/// creation options of `opts`. The file is written to a temporary path first and then renamed
pub fn warp_file (src: impl AsRef<Path>, dst: impl AsRef<Path>, tgt: &WarpTarget, opts: &WriteOptions)->Result<()> {
    let (src, dst) = (src.as_ref(), dst.as_ref());
    let tmp_path = tmp_write_path( dst);

    let res = (|| -> Result<()> { // the source is closed before we rename, i.e. dst can be the same file as src
        let src_ds = Dataset::open( src).map_err( |e| misc_error( format!("failed to open raster {src:?}: {e}")))?;
        let tgt_srs = tgt.crs.to_spatial_ref()?;
        let n = src_ds.raster_count();
        let co = opts.creation_options();
        let mut warper = warp::SimpleWarpBuilder::new( &src_ds, &tmp_path)?;
        warper.set_tgt_format( opts.format.driver_name())?;
        warper.set_tgt_srs( &tgt_srs);
        warper.set_resample_alg( tgt.resampling.to_resample_alg());
        warper.set_create_options( &co);
        if let Some((w,s,e,n)) = tgt.bounds { warper.set_tgt_extent( w, s, e, n); }
        if let Some((w,h)) = tgt.size { warper.set_tgt_size( w as i32, h as i32); }
        if let Some((dx,dy)) = tgt.resolution { warper.set_tgt_resolution( dx, dy); }
        if let Some(nd) = tgt.src_nodata { warper.set_src_nodatas( vec![nd; n]); }
        if let Some(nd) = tgt.nodata { warper.set_tgt_nodatas( vec![nd; n]); }
        if tgt.copy_metadata { warper.set_copy_meta( true); }
        warper.exec()?;
        Ok(())
    })();
    match res {
        Ok(()) => rename_written( &tmp_path, dst),
        Err(e) => { let _ = fs::remove_file( &tmp_path); let _ = fs::remove_file( aux_path( &tmp_path)); Err(e) }
    }
}

/// an open raster file for repeated, windowed reads of rasters that are too large to be read into memory (e.g. DEM
/// VRTs). Resampled reads use overviews if the file has them. A reader is `Send` but not `Sync`, i.e. concurrent
/// clients need a reader per thread (or a pool of readers)
pub struct RasterReader {
    ds: Option<Dataset>, // only None while dropping
    grid: GeoGrid,
    band_info: Vec<BandInfo>,
    metadata: Vec<(String,String)>,
    is_hdf5: bool, // netCDF variable, operations have to hold the HDF5_LOCK
}

impl RasterReader {
    pub fn open (path: impl AsRef<Path>)->Result<Self> {
        let path = path.as_ref();
        let ds = Dataset::open( path).map_err( |e| misc_error( format!("failed to open raster {path:?}: {e}")))?;
        Self::from_dataset( ds, false)
    }

    /// open variable `var` of a netCDF file as a (2D) raster. This suppresses the GDAL warnings for grids that don't
    /// conform to CF-1 (e.g. GOES-R fixed grid in radians), i.e. clients have to know the grid of such variables
    pub fn open_nc_var (nc_path: impl AsRef<Path>, var: &str)->Result<Self> {
        let path = format!("NETCDF:{:?}:{:?}", nc_path.as_ref(), var);
        let _lock = hdf5_lock();
        silence_hdf5_current_thread();
        let ds = run_quiet( || Dataset::open( &path).map_err( |e| misc_error( format!("failed to open netCDF variable {path}: {e}"))))?;
        Self::from_dataset( ds, true)
    }

    fn from_dataset (ds: Dataset, is_hdf5: bool)->Result<Self> {
        let grid = GeoGrid::from_dataset( &ds)?;
        let band_info = (1..=ds.raster_count()).map( |b| ds.rasterband(b).map( |band| read_band_info( &band))).collect::<std::result::Result<Vec<_>,_>>()?;
        let metadata = dataset_metadata( &ds);
        Ok( RasterReader { ds: Some(ds), grid, band_info, metadata, is_hdf5 })
    }

    pub fn grid (&self)->&GeoGrid { &self.grid }
    pub fn n_bands (&self)->usize { self.band_info.len() }

    /// properties of band number `band` (1-based)
    pub fn band_info (&self, band: usize)->Option<&BandInfo> { self.band_info.get( band.wrapping_sub(1)) }

    /// nodata value of band number `band` (1-based)
    pub fn nodata (&self, band: usize)->Option<f64> { self.band_info( band).and_then( |bi| bi.nodata) }

    /// (key,value) pairs of the default dataset metadata domain
    pub fn metadata (&self)->&[(String,String)] { &self.metadata }

    /// the (stored) value of cell (`x`,`y`) of band number `band` (1-based)
    pub fn read_value<T: Pixel> (&self, band: usize, x: usize, y: usize)->Result<T> {
        Ok( self.read_window::<T>( band, x, y, 1, 1)?[0] )
    }

    /// row-major values of the cell window (`x0`,`y0`,`width`,`height`) of band number `band` (1-based)
    pub fn read_window<T: Pixel> (&self, band: usize, x0: usize, y0: usize, width: usize, height: usize)->Result<Vec<T>> {
        self.read_window_resampled( band, x0, y0, width, height, width, height, Resampling::Nearest)
    }

    /// row-major values of the cell window (`x0`,`y0`,`width`,`height`) of band number `band` (1-based), resampled
    /// to `buf_width` x `buf_height` values
    pub fn read_window_resampled<T: Pixel> (&self, band: usize, x0: usize, y0: usize, width: usize, height: usize,
                                            buf_width: usize, buf_height: usize, resampling: Resampling)->Result<Vec<T>> {
        let (w, h) = (self.grid.width, self.grid.height);
        if x0 + width > w || y0 + height > h { return Err( misc_error( format!("window {x0},{y0} {width}x{height} outside of {w}x{h} raster"))) }
        let _lock = self.is_hdf5.then( hdf5_lock);
        let ds = self.ds.as_ref().ok_or_else( || misc_error( "raster closed".into()))?;
        let band = ds.rasterband( band)?;
        let alg = resampling.to_rio_alg()?;
        let buf = band.read_as::<T>( (x0 as isize, y0 as isize), (width, height), (buf_width, buf_height), Some(alg))?;
        Ok( buf.into_shape_and_vec().1 )
    }
}

impl Drop for RasterReader {
    fn drop (&mut self) {
        let _lock = self.is_hdf5.then( hdf5_lock);
        self.ds.take();
    }
}

impl Resampling {
    fn to_rio_alg (&self)->Result<gdal::raster::ResampleAlg> {
        use gdal::raster::ResampleAlg as RA;
        match self { Resampling::Nearest => Ok(RA::NearestNeighbour), Resampling::Bilinear => Ok(RA::Bilinear), Resampling::Cubic => Ok(RA::Cubic),
                     Resampling::CubicSpline => Ok(RA::CubicSpline), Resampling::Lanczos => Ok(RA::Lanczos), Resampling::Average => Ok(RA::Average),
                     Resampling::Mode => Ok(RA::Mode), _ => Err( misc_error( format!("{self:?} resampling not supported for reads"))) }
    }
}


/// fill nodata cells of all bands by interpolating from valid cells within `max_dist` cells, followed by
/// `smoothing_passes` 3x3 smoothing passes over the filled cells (see GDALFillNodata)
pub fn fill_nodata_raster<T: Pixel> (raster: &mut Raster<T>, max_dist: usize, smoothing_passes: usize, fill_alg: FillNoDataAlg)->Result<()> {
    let mut ds = raster.to_mem_ds()?;
    fill_nodata( &mut ds, max_dist, smoothing_passes, fill_alg)?;
    let (w, h) = (raster.width(), raster.height());
    for (i, values) in raster.bands.iter_mut().enumerate() {
        *values = ds.rasterband( i+1)?.read_as::<T>( (0,0), (w,h), (w,h), None)?.into_shape_and_vec().1;
    }
    Ok(())
}

/* #endregion ODIN GDAL abstractions */

/* #region GDAL version incompatibilities *****************************************************************/

// GDAL NetCDF-HDF5 silencing
//
// this is a workaround for a problem with the GDAL 3.13.4 NetCDF driver and libhdf5.320 shared library used by it,
// observed on macOS 27.2 and the `homebrew` package manager.
// The GDAL NetCDF driver was relying on default behavior to not let HDF5 report errors when checking file availability.
// With above versions this default behavior has changed, causing frequent bogus stderr messages such as
//
// ```
//  HDF5-DIAG: Error detected in HDF5 (2.3.1):
//  #000: src/H5F.c line 490 in H5Fis_accessible(): unable to determine if file is accessible as HDF5
//    major: File accessibility
//    minor: Not an HDF5 file
//  ...
//  #006: src/H5FDsec2.c line 288 in H5FD__sec2_open(): unable to open file: name = 'OR_GLM-L2-LCFA_G19_s20263592057000_e20263592057200_c20263592057220.nc', errno = 2, error message = 'No such file or directory', flags = 0, o_flags = 0
//    major: File accessibility
//    minor: Unable to open file
// ```
//
// The following workaround has to use Rust's `unsafe` blocks to extract (once) the function pointer for the
// libhdf5 `H5Eset_auto2()` function and call it once in every kernel thread that uses NetCDF/hdf5 GDAL functions
// producing such error messages (see https://support.hdfgroup.org/documentation/hdf5/latest/group___h5_e.html).
// As of 12/2026 this happens (for instance) when opening NetCDF files from memory (`/vsmem` or `vsis3`).
//
// While it is safe to assume libhdf5 will be linked when using GDAL to open/process *.nc files we do not want
// to add dependencies (such as the outdated `hdf5-sys` crate) that allow abstract use of the `H5Eset_auto2()` function
// for the sole purpose of this workaround (i.e. calling `H5Eset_auto2()` ourselves). Doing so would have to manually
// ensure the libhdf5 version of such dependencies point to the same version that is used under the hood (i.e.
// in the native package) by the GDAL NetCDF driver.
//
// THIS IS TEMPORARY AND WILL BE DISABLED / REMOVED WHEN GDAL/HDF5 NATIVE PACKAGES HAVE FIXED THIS PROBLEM

// signature of `herr_t H5Eset_auto2(hid_t estack_id, H5E_auto2_t func, void *client_data)` (hid_t is int64_t since
// HDF5 1.10, H5E_DEFAULT is 0) and `herr_t H5open(void)`. Fn pointers are Send+Sync, i.e. we don't need a pointer
// wrapper for the static
type H5EsetAuto2Fn = unsafe extern "C" fn(i64, *const c_void, *mut c_void) -> i32;
type H5openFn = unsafe extern "C" fn() -> i32;

/// the one-time looked up `libhdf5` `H5Eset_auto2()` function, wrapped into a Mutex to serialize our own calls.
/// The lookup also initializes the library (`H5open()`) since HDF5 library initialization is not thread safe - it is
/// forced from the crate initializer (before `main`, i.e. single threaded) so that it can't race with the first
/// HDF5 call of the GDAL netCDF driver in another thread (or with concurrent first silencing calls). Since the functions are resolved from the symbols of already loaded libraries (RTLD_DEFAULT)
/// this is `None` if libhdf5 is not linked or only loaded with RTLD_LOCAL (e.g. GDAL netCDF driver plugins), in which
/// case silencing is a no-op
#[cfg(unix)]
static H5E_SET_AUTO: std::sync::LazyLock<Mutex<Option<H5EsetAuto2Fn>>> = std::sync::LazyLock::new(|| {
    let p_open = unsafe { libc::dlsym( libc::RTLD_DEFAULT, c"H5open".as_ptr()) };
    let p_set_auto = unsafe { libc::dlsym( libc::RTLD_DEFAULT, c"H5Eset_auto2".as_ptr()) };
    if p_open.is_null() || p_set_auto.is_null() { return Mutex::new(None) }

    unsafe {
        let h5open = std::mem::transmute::<*mut c_void, H5openFn>(p_open);
        if h5open() < 0 { return Mutex::new(None) } // HDF5 library initialization failed, don't touch it
        Mutex::new( Some( std::mem::transmute::<*mut c_void, H5EsetAuto2Fn>(p_set_auto)))
    }
});

/// since Windows GDAL packages are usually older (as of 12/2026 vcpkg still uses GDAL 3.12.4) chances are we don't
/// need the workaround there. If we do need the workaround we have to either use the `windows-sys` or the `libloading`
/// crates to provide our own workaround for the missing `libc::dlsym()` function.
/// The version below turns `silence_hdf5_current_thread()` calls into no-op
#[cfg(not(unix))]
static H5E_SET_AUTO: std::sync::LazyLock<Mutex<Option<H5EsetAuto2Fn>>> = std::sync::LazyLock::new(|| Mutex::new(None)); // no dlsym

thread_local! {
    static IS_HDF5_SILENCED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// call the `libhdf5` `H5Eset_auto2()` function to disable HDF5 error messages in the current thread. This is only
/// done once per thread (subsequent calls just check a thread local flag), i.e. it is cheap to call before each
/// GDAL netCDF/HDF5 open of in-memory (/vsimem/) or other virtual files.
/// CALL THIS ONLY WHEN USING HDF5 THROUGH GDAL FUNCTIONS THAT CHECK FOR FAILED OPERATIONS THEMSELVES
/// THIS IS TEMPORARY AND WILL BE DISABLED / REMOVED WHEN GDAL/HDF5 NATIVE PACKAGES HAVE FIXED THIS PROBLEM
pub fn silence_hdf5_current_thread() {
    IS_HDF5_SILENCED.with( |is_silenced| {
        if !is_silenced.get() {
            let lock = H5E_SET_AUTO.lock().unwrap_or_else( |e| e.into_inner());
            if let Some(func) = *lock {
                unsafe { func( 0, null(), null_mut()); } // H5E_DEFAULT, no auto (print) function
            }
            is_silenced.set( true);
        }
    });
}

// GDAL 3.13 and 3.12 compatibility
//
// don't use gdal_sys constants that differ between GDAL versions, such as GDALDataType::GDT_Byte (< 3.13) and its
// 3.13 replacement GDT_UInt8 (the `#define GDT_Byte GDT_UInt8` compatibility macro is not picked up by bindgen).
// Use the version independent `gdal` crate abstractions instead, e.g. `<u8 as GdalType>::gdal_ordinal()`, which
// selects the constant of the installed GDAL version at build time.

/* #endregion GDAL version incompatibilities */
