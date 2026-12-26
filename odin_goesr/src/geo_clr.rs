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

//! GeoColor imagery from GOES-R ABI Cloud and Moisture Imagery products (`ABI-L2-CMIP<sector>` single band files or
//! `ABI-L2-MCMIP<sector>` multi band files) of the NOAA AWS S3 buckets.
//!
//! The rendering follows GeoColor V2.0 (Miller et al. 2020, "GeoColor: A Blending Technique for Satellite Imagery",
//! JTECH 37(3), doi:10.1175/JTECH-D-19-0134.1) with the following simplifications:
//!
//! - the missing green band is approximated by a linear combination of the (Rayleigh corrected) blue (C01), red (C02)
//!   and "veggie" (C03, 0.86µm) bands (Bah et al. 2018, doi:10.1029/2018EA000379) instead of CIRA's AHI derived LUT
//!   plus hybrid green adjustment
//! - Rayleigh correction uses an analytic single scattering approximation with two-stream transmittances and spherical
//!   albedo instead of a radiative transfer LUT. As in GeoColor the correction is reduced for cold (high) cloud tops
//!   (based on the C13 brightness temperature)
//! - the nighttime surface layer is a constant "nightscape" color (no static city lights / terrain / land-sea mask)
//!
//! Day and night layers are blended based on the solar zenith angle. Output is an RGBA GeoTIFF either on the native
//! (geostationary) fixed grid of a single scan or on a lat/lon (EPSG:4326) grid, which can also blend scans of two
//! satellites (e.g. GOES-18 PACUS and GOES-19 CONUS) based on their view zenith angles

use std::{collections::{BTreeMap, VecDeque}, path::{Path,PathBuf}, sync::Arc, thread, time::{Duration, Instant}};
use chrono::{DateTime, Datelike, TimeDelta, Timelike, Utc};
use lazy_static::lazy_static;
use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio::task::{AbortHandle, JoinHandle};

use odin_actor::prelude::*;
use odin_actor::{error, warn, info, debug};
use odin_common::{datetime::deserialize_duration, fname::{FilenameBuilder, FilenameParser}, s3::{S3Client, S3Object, create_s3_client, download_s3_object, list_s3_objects}};
use odin_gdal::{GdalType, gdal::{Dataset, DriverManager, raster::{Buffer, RasterCreationOptions}, spatial_ref::SpatialRef}, wms_srv::WmsConfig};

use crate::{Result, misc_error, parse_goesr_dtg, geo::GoesrProjection};

/// the ABI bands we need for GeoColor: blue (0.47µm), red (0.64µm), veggie (0.86µm), shortwave IR (3.9µm), clean IR (10.3µm)
pub const GEOCLR_BANDS: [u8;5] = [1, 2, 3, 7, 13];

/* #region config ****************************************************************************************************/

/// the ABI scan sector of the products. Note that `Conus` is the CONUS sector for GOES-East and the PACUS sector for
/// GOES-West (both are the "C" products)
#[derive(Serialize,Deserialize,Debug,Clone,Copy,PartialEq,Eq)]
pub enum GeoClrSector { Conus, Meso1, Meso2, FullDisk }

impl GeoClrSector {
    /// product name suffix ("C", "M1", "M2", "F")
    pub fn product_suffix (&self)->&'static str {
        match self { Self::Conus => "C", Self::Meso1 => "M1", Self::Meso2 => "M2", Self::FullDisk => "F" }
    }

    /// S3 directory suffix (both mesoscale sectors are in the same directory)
    pub fn dir_suffix (&self)->&'static str {
        match self { Self::Conus => "C", Self::Meso1 | Self::Meso2 => "M", Self::FullDisk => "F" }
    }

    pub fn from_suffix (s: &str)->Option<Self> {
        match s { "C" => Some(Self::Conus), "M1" => Some(Self::Meso1), "M2" => Some(Self::Meso2), "F" => Some(Self::FullDisk), _ => None }
    }
}

/// single band CMIP files (native band resolution) or the multi band MCMIP file (all bands at 2km)
#[derive(Serialize,Deserialize,Debug,Clone,Copy,PartialEq,Eq)]
pub enum GeoClrSource { Cmip, Mcmip }

impl GeoClrSource {
    pub fn name (&self)->&'static str { match self { Self::Cmip => "CMIP", Self::Mcmip => "MCMIP" } }
}

/// configuration for GeoColor import of a satellite
#[derive(Serialize,Deserialize,Debug,Clone)]
pub struct GeoClrConfig {
    pub sat_id: u32,        // SATCAT number (e.g. 60133 for GOES-19)
    pub s3_region: String,  // e.g. "us-east-1"
    pub bucket: String,     // e.g. "noaa-goes19"
    pub sector: GeoClrSector,
    pub source: GeoClrSource,
    pub init_scans: usize,  // number of most recent scans to retrieve on initialization
    pub keep_files: bool,   // keep the downloaded product files after rendering

    #[serde(default)]
    pub render: GeoClrRenderConfig,
}

impl GeoClrConfig {
    /// S3 directory of the products, e.g. "ABI-L2-CMIPC" or "ABI-L2-MCMIPM"
    pub fn product_dir (&self)->String {
        format!("ABI-L2-{}{}", self.source.name(), self.sector.dir_suffix())
    }

    /// S3 key name prefix of the product files (all bands and modes), e.g. "OR_ABI-L2-CMIPM1-M"
    pub fn key_name_prefix (&self)->String {
        format!("OR_ABI-L2-{}{}-M", self.source.name(), self.sector.product_suffix())
    }

    /// the bands we need from separate files (empty for MCMIP)
    pub fn file_bands (&self)->Vec<u8> {
        match self.source { GeoClrSource::Cmip => GEOCLR_BANDS.to_vec(), GeoClrSource::Mcmip => Vec::new() }
    }
}

/// rendering parameters (see module doc)
#[derive(Serialize,Deserialize,Debug,Clone)]
#[serde(default)]
pub struct GeoClrRenderConfig {
    /// output cell size at the sub-satellite point \[m\]: 500 (C02 grid, 1km bands are ratio sharpened with C02),
    /// 1000 (C01/C03 grid) or 2000 (IR grid). MCMIP sources are always 2000m. For lat/lon output this determines the
    /// cell size in degrees. With WEBP compression a CONUS image is ~20MB at 500m and ~5MB at 1000m
    pub resolution_m: f64,

    /// fractions of blue, red and veggie reflectance for the synthetic green band
    pub green: [f32;3],

    /// apply Rayleigh correction to the visible bands
    pub rayleigh: bool,

    /// sharpen 1km bands with the 0.5km red band if `resolution_m` < 1000
    pub sharpen: bool,

    /// cosine of solar zenith angle range over which we blend from night to day layers
    pub day_night_cos_sza: [f64;2],

    /// C13-C07 brightness temperature difference \[K\] range for low clouds at night
    pub low_cloud_btd: [f32;2],

    /// RGB color of the nighttime surface ("nightscape")
    pub night_surface: [f32;3],

    /// width of the view zenith angle difference zone \[deg\] in which two satellites are blended (lat/lon mosaics)
    pub blend_vza_deg: f64,

    /// GeoTIFF compression ("WEBP", "DEFLATE", "ZSTD", "LZW", "LZMA" or "NONE")
    pub compress: String,

    /// quality of lossy compression (WEBP_LEVEL 1-100)
    pub quality: u8,
}

impl Default for GeoClrRenderConfig {
    fn default()->Self {
        GeoClrRenderConfig {
            resolution_m: 500.0,
            green: [0.45, 0.45, 0.10], // Bah et al. (CIMSS). Satpy default is [0.465, 0.465, 0.07]
            rayleigh: true,
            sharpen: true,
            day_night_cos_sza: [0.1, 0.3], // GeoColor V2.0 (solar zenith 84.3° .. 72.5°)
            low_cloud_btd: [1.0, 4.5],     // GeoColor V2.0 land values (water would be [0.0, 4.0])
            night_surface: [0.06, 0.03, 0.13],
            blend_vza_deg: 10.0,
            compress: "WEBP".into(),
            quality: 85,
        }
    }
}

/* #endregion config */

/* #region S3 retrieval **********************************************************************************************/

lazy_static! {
    // e.g. OR_ABI-L2-CMIPC-M6C01_G19_s20263241856182_e20263241858555_c20263241859004.nc or OR_ABI-L2-MCMIPM1-M6_G19_s...
    static ref GEOCLR_FILE_RE: Regex = Regex::new( r"^OR_ABI-L2-(M?CMIP)(C|F|M1|M2)-M(\d+)(?:C(\d\d))?_G(\d+)_s(\d{14})_e\d{14}_c(\d{14})\.nc$").unwrap();
}

/// what we know about a product file from its name
#[derive(Debug,Clone,PartialEq)]
pub struct GeoClrFileInfo {
    pub source: GeoClrSource,
    pub sector: GeoClrSector,
    pub band: Option<u8>,     // None for MCMIP
    pub sat: u32,             // e.g. 19 for GOES-19
    pub start: DateTime<Utc>, // scan start
    pub created: DateTime<Utc>,
}

pub fn parse_geoclr_file_name (name: &str)->Option<GeoClrFileInfo> {
    let cap = GEOCLR_FILE_RE.captures( name)?;
    let source = if &cap[1] == "MCMIP" { GeoClrSource::Mcmip } else { GeoClrSource::Cmip };
    let sector = GeoClrSector::from_suffix( &cap[2])?;
    let band = cap.get(4).and_then( |m| m.as_str().parse::<u8>().ok());
    let sat = cap[5].parse().ok()?;
    let start = parse_goesr_dtg( &cap[6])?;
    let created = parse_goesr_dtg( &cap[7])?;
    Some( GeoClrFileInfo { source, sector, band, sat, start, created } )
}

/// the S3 objects of a complete scan (all required bands, or the MCMIP file)
#[derive(Debug,Clone)]
pub struct GeoClrScanObjects {
    pub start: DateTime<Utc>,
    pub available: DateTime<Utc>,            // when the last object of the scan became available (S3 last modified)
    pub objects: Vec<(Option<u8>,S3Object)>, // ordered by band
}

impl GeoClrScanObjects {
    pub fn size_bytes (&self)->u64 { self.objects.iter().map( |(_,o)| o.size_bytes()).sum() }
}

/// the hourly S3 directory prefix for products of a given time
fn hour_prefix (product_dir: &str, dt: DateTime<Utc>)->String {
    format!("{}/{}/{:03}/{:02}/", product_dir, dt.year(), dt.ordinal(), dt.hour())
}

/// list the complete scans of the configured sector and source that started within [since, now] (oldest first)
pub async fn list_geoclr_scans (client: &S3Client, config: &GeoClrConfig, since: DateTime<Utc>, now: DateTime<Utc>)->Result<Vec<GeoClrScanObjects>> {
    let product_dir = config.product_dir();
    let key_prefix = config.key_name_prefix();
    let bands = config.file_bands();
    let mut scans: BTreeMap<DateTime<Utc>,Vec<(Option<u8>,S3Object)>> = BTreeMap::new();

    let mut dt = since - TimeDelta::minutes( since.minute() as i64) - TimeDelta::seconds( since.second() as i64);
    while dt <= now {
        let prefix = format!("{}{}", hour_prefix( &product_dir, dt), key_prefix);
        for obj in list_s3_objects( client, &config.bucket, &prefix, None).await? {
            if let Some(fi) = parse_geoclr_file_name( obj.key_name()) {
                let is_needed = fi.sector == config.sector && match fi.band { Some(b) => bands.contains(&b), None => bands.is_empty() };
                if is_needed && fi.start >= since && fi.start <= now {
                    scans.entry( fi.start).or_default().push( (fi.band, obj));
                }
            }
        }
        dt = dt + TimeDelta::hours(1);
    }

    let n_files = bands.len().max(1);
    Ok( scans.into_iter().filter_map( |(start, mut objects)| {
        objects.sort_by_key( |(b,_)| *b);
        objects.dedup_by_key( |(b,_)| *b); // in case of re-processed files
        let available = objects.iter().filter_map( |(_,o)| o.last_modified_utc()).max().unwrap_or( start);
        (objects.len() == n_files).then_some( GeoClrScanObjects { start, available, objects })
    }).collect())
}

/// the local product files of a scan
#[derive(Debug,Clone)]
pub struct GeoClrScan {
    pub sat_id: u32,
    pub sector: GeoClrSector,
    pub source: GeoClrSource,
    pub start: DateTime<Utc>,
    pub files: Vec<(Option<u8>,PathBuf)>, // ordered by band (single None entry for MCMIP)
}

impl GeoClrScan {
    /// group local product files into scans (oldest first). Incomplete scans are ignored
    pub fn from_files (sat_id: u32, paths: &[PathBuf])->Vec<GeoClrScan> {
        let mut scans: BTreeMap<(DateTime<Utc>,u8,u8),GeoClrScan> = BTreeMap::new();
        for p in paths {
            let Some(fi) = p.file_name().and_then( |f| f.to_str()).and_then( parse_geoclr_file_name) else { continue };
            let key = (fi.start, fi.sector as u8, fi.source as u8);
            let scan = scans.entry( key).or_insert_with( || GeoClrScan { sat_id, sector: fi.sector, source: fi.source, start: fi.start, files: Vec::new() });
            scan.files.push( (fi.band, p.clone()));
        }
        scans.into_values().filter_map( |mut s| {
            s.files.sort_by_key( |(b,_)| *b);
            s.files.dedup_by_key( |(b,_)| *b);
            let is_complete = match s.source {
                GeoClrSource::Mcmip => s.files.len() == 1,
                GeoClrSource::Cmip => GEOCLR_BANDS.iter().all( |b| s.files.iter().any( |(fb,_)| *fb == Some(*b)))
            };
            is_complete.then_some(s)
        }).collect()
    }

    pub fn file (&self, band: Option<u8>)->Option<&Path> {
        self.files.iter().find( |(b,_)| *b == band).map( |(_,p)| p.as_path())
    }

    pub fn size_bytes (&self)->u64 {
        self.files.iter().filter_map( |(_,p)| std::fs::metadata(p).ok()).map( |m| m.len()).sum()
    }
}

/// download the files of a scan into `dir` (files that already exist with the same size are not downloaded again).
/// Files are downloaded into a `tmp` sub-directory first so that we never leave partial product files in `dir`
pub async fn download_geoclr_scan (client: &S3Client, config: &GeoClrConfig, scan: &GeoClrScanObjects, dir: &Path)->Result<GeoClrScan> {
    let tmp_dir = dir.join("tmp");
    std::fs::create_dir_all( &tmp_dir)?;

    let mut files = Vec::with_capacity( scan.objects.len());
    for (band, obj) in &scan.objects {
        let path = dir.join( obj.key_name());
        let is_current = std::fs::metadata( &path).map( |m| m.len() == obj.size_bytes()).unwrap_or(false);
        if !is_current {
            let tmp_path = download_s3_object( client, &config.bucket, obj, &tmp_dir).await?;
            std::fs::rename( &tmp_path, &path)?;
        }
        files.push( (*band, path));
    }
    Ok( GeoClrScan { sat_id: config.sat_id, sector: config.sector, source: config.source, start: scan.start, files })
}

/* #endregion S3 retrieval */

/* #region band data *************************************************************************************************/

/// a band of a scan on the ABI fixed grid. Coordinates are instrument scan angles \[rad\] of pixel centers, values
/// are stored as raw u16 and converted with scale/offset (reflectance factor for C01-C06, brightness temperature \[K\]
/// for C07-C16)
pub struct BandGrid {
    pub band: u8,
    pub x0: f64, pub dx: f64, // pixel center x of column 0 and increment
    pub y0: f64, pub dy: f64, // pixel center y of row 0 and increment (negative)
    pub width: usize,
    pub height: usize,
    pub scale: f32,
    pub offset: f32,
    pub nodata: u16,
    pub data: Vec<u16>,
}

impl BandGrid {
    /// nominal cell size at the sub-satellite point \[m\] (500, 1000 or 2000)
    pub fn resolution_m (&self, proj: &GoesrProjection)->f64 {
        let m = self.dx.abs() * (proj.sat_distance() - EQ_RADIUS);
        (m / 500.0).round() * 500.0
    }

    #[inline]
    fn value (&self, i: usize, j: usize)->f32 {
        let v = self.data[ j*self.width + i];
        if v == self.nodata { f32::NAN } else { v as f32 * self.scale + self.offset }
    }

    /// bilinear interpolation at instrument angles (NaN outside of the grid or if all neighbors are nodata). Missing
    /// neighbors are ignored (renormalized weights)
    pub fn sample (&self, x: f64, y: f64)->f32 {
        let fx = (x - self.x0) / self.dx;
        let fy = (y - self.y0) / self.dy;
        if fx < -0.5 || fy < -0.5 || fx > self.width as f64 - 0.5 || fy > self.height as f64 - 0.5 { return f32::NAN }

        let fx = fx.clamp( 0.0, (self.width - 1) as f64);
        let fy = fy.clamp( 0.0, (self.height - 1) as f64);
        let i0 = (fx.floor() as usize).min( self.width - 2);
        let j0 = (fy.floor() as usize).min( self.height - 2);
        let tx = (fx - i0 as f64) as f32;
        let ty = (fy - j0 as f64) as f32;

        let mut sum = 0.0f32;
        let mut wsum = 0.0f32;
        for (di, dj, w) in [(0,0,(1.0-tx)*(1.0-ty)), (1,0,tx*(1.0-ty)), (0,1,(1.0-tx)*ty), (1,1,tx*ty)] {
            if w > 0.0 {
                let v = self.value( i0+di, j0+dj);
                if !v.is_nan() { sum += w * v; wsum += w; }
            }
        }
        if wsum > 0.0 { sum / wsum } else { f32::NAN }
    }

    /// box mean reduction by an integer factor (used as low resolution reference for ratio sharpening)
    pub fn reduce (&self, k: usize)->BandGrid {
        let (w, h) = (self.width / k, self.height / k);
        let mut data = vec![ self.nodata; w*h];
        for j in 0..h {
            for i in 0..w {
                let mut sum = 0.0f32; let mut n = 0;
                for jj in 0..k { for ii in 0..k {
                    let v = self.data[ (j*k + jj)*self.width + i*k + ii];
                    if v != self.nodata { sum += v as f32; n += 1; }
                }}
                if n > 0 { data[ j*w + i] = (sum / n as f32).round() as u16 }
            }
        }
        let kf = k as f64;
        BandGrid {
            band: self.band, width: w, height: h, scale: self.scale, offset: self.offset, nodata: self.nodata, data,
            dx: self.dx * kf, dy: self.dy * kf,
            x0: self.x0 + self.dx * (kf - 1.0) / 2.0, y0: self.y0 + self.dy * (kf - 1.0) / 2.0,
        }
    }
}

const EQ_RADIUS: f64 = 6378137.0;
const POL_RADIUS: f64 = 6356752.31414;

/// open a netCDF variable as GDAL dataset (without GDAL warnings about the fixed grid axis units)
fn open_nc_var (path: &Path, var: &str)->Result<Dataset> {
    Ok( odin_gdal::quiet_nc_dataset( path, var)? )
}

/// read a CMI variable of a CMIP or MCMIP file
fn read_band (path: &Path, var: &str, band: u8)->Result<(BandGrid,GoesrProjection,String)> {
    let ds = open_nc_var( path, var)?;
    let proj = GoesrProjection::from_dataset( &ds)?;
    let srs = ds.spatial_ref()?.to_wkt()?;
    let gt = ds.geo_transform()?;
    let pph = proj.sat_distance() - EQ_RADIUS; // GDAL fixed grid coordinates are scan angles * perspective point height

    let rb = ds.rasterband(1)?;
    let (width, height) = rb.size();
    let scale = rb.scale().unwrap_or(1.0) as f32;
    let offset = rb.offset().unwrap_or(0.0) as f32;
    let nodata = rb.no_data_value().map( |v| v as u16).unwrap_or( u16::MAX);
    let buf: Buffer<u16> = rb.read_as( (0,0), (width, height), (width, height), None)?;
    let (_, data) = buf.into_shape_and_vec();

    let grid = BandGrid {
        band, width, height, scale, offset, nodata, data,
        x0: (gt[0] + 0.5 * gt[1]) / pph, dx: gt[1] / pph,
        y0: (gt[3] + 0.5 * gt[5]) / pph, dy: gt[5] / pph,
    };
    Ok( (grid, proj, srs) )
}

/// the bands of a scan that are needed for GeoColor
pub struct GeoClrScene {
    pub sat_id: u32,
    pub start: DateTime<Utc>,
    pub proj: GoesrProjection,
    pub srs_wkt: String, // fixed grid SRS (SpatialRef is not Sync)
    pub blue: BandGrid,
    pub red: BandGrid,
    pub nir: BandGrid,
    pub swir: BandGrid, // C07 3.9µm
    pub ir: BandGrid,   // C13 10.3µm
    pub red_lo: Option<BandGrid>, // C02 reduced to the 1km grid (for ratio sharpening)
}

impl GeoClrScene {
    pub fn read (scan: &GeoClrScan)->Result<Self> {
        let (mut bands, mut proj_srs) = (Vec::new(), None);
        for b in GEOCLR_BANDS {
            let (path, var) = match scan.source {
                GeoClrSource::Cmip => (scan.file( Some(b)), "CMI".to_string()),
                GeoClrSource::Mcmip => (scan.file( None), format!("CMI_C{b:02}")),
            };
            let path = path.ok_or_else( || misc_error( format!("missing band {b} of scan {}", scan.start)))?;
            let (grid, proj, srs) = read_band( path, &var, b)?;
            if proj_srs.is_none() { proj_srs = Some( (proj, srs)) }
            bands.push( grid);
        }
        let (proj, srs) = proj_srs.unwrap();
        let mut it = bands.into_iter();
        let (blue, red, nir, swir, ir) = (it.next().unwrap(), it.next().unwrap(), it.next().unwrap(), it.next().unwrap(), it.next().unwrap());
        let red_lo = (red.width > blue.width).then( || red.reduce( red.width / blue.width));
        Ok( GeoClrScene { sat_id: scan.sat_id, start: scan.start, proj, srs_wkt: srs, blue, red, nir, swir, ir, red_lo })
    }

    /// the band whose grid has the closest nominal resolution to `resolution_m` (used as native output grid)
    pub fn grid_for_resolution (&self, resolution_m: f64)->&BandGrid {
        [&self.red, &self.blue, &self.ir].into_iter()
            .min_by_key( |g| (g.resolution_m( &self.proj) - resolution_m).abs() as i64).unwrap()
    }

    /// lat/lon bounds \[deg\] (west, south, east, north) of the visible (earth) part of the scene, from sampling the
    /// grid with a step of `step` pixels
    pub fn lat_lon_bounds (&self, step: usize)->Option<(f64,f64,f64,f64)> {
        let g = &self.ir;
        let (mut w, mut s, mut e, mut n) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for j in (0..g.height).step_by( step.max(1)) {
            for i in (0..g.width).step_by( step.max(1)) {
                if let Some((lat, lon)) = self.proj.lat_lon_from_instrument_angles( g.x0 + i as f64 * g.dx, g.y0 + j as f64 * g.dy) {
                    w = w.min(lon); e = e.max(lon); s = s.min(lat); n = n.max(lat);
                }
            }
        }
        (w <= e).then_some( (w, s, e, n))
    }

    /// approximate memory of the band data \[bytes\]
    pub fn data_bytes (&self)->usize {
        [&self.blue, &self.red, &self.nir, &self.swir, &self.ir].iter().map( |g| g.data.len() * 2).sum::<usize>()
            + self.red_lo.as_ref().map( |g| g.data.len() * 2).unwrap_or(0)
    }
}

/* #endregion band data */

/* #region geometry **************************************************************************************************/

/// solar declination and equation of time for a given time (NOAA general solar position, Spencer 1971 series),
/// accurate to about 0.01°, which is more than enough for illumination purposes
#[derive(Debug,Clone,Copy)]
pub struct SunPosition {
    sin_decl: f64,
    cos_decl: f64,
    utc_minutes: f64, // UTC time of day plus equation of time [min]
}

impl SunPosition {
    pub fn new (dt: DateTime<Utc>)->Self {
        let hour = dt.hour() as f64 + dt.minute() as f64 / 60.0 + dt.second() as f64 / 3600.0;
        let g = 2.0 * std::f64::consts::PI / 365.0 * (dt.ordinal() as f64 - 1.0 + (hour - 12.0) / 24.0);
        let eqtime = 229.18 * (0.000075 + 0.001868*g.cos() - 0.032077*g.sin() - 0.014615*(2.0*g).cos() - 0.040849*(2.0*g).sin());
        let decl = 0.006918 - 0.399912*g.cos() + 0.070257*g.sin() - 0.006758*(2.0*g).cos() + 0.000907*(2.0*g).sin()
                   - 0.002697*(3.0*g).cos() + 0.00148*(3.0*g).sin();
        SunPosition { sin_decl: decl.sin(), cos_decl: decl.cos(), utc_minutes: hour * 60.0 + eqtime }
    }

    /// unit vector towards the sun in local (east, north, up) coordinates of a geodetic position \[deg\]
    pub fn enu (&self, lat_deg: f64, lon_deg: f64)->[f64;3] {
        let ha = ((self.utc_minutes + 4.0 * lon_deg) / 4.0 - 180.0).to_radians(); // hour angle
        let (sin_lat, cos_lat) = lat_deg.to_radians().sin_cos();
        let (sin_ha, cos_ha) = ha.sin_cos();
        [ -self.cos_decl * sin_ha,
          cos_lat * self.sin_decl - sin_lat * self.cos_decl * cos_ha,
          sin_lat * self.sin_decl + cos_lat * self.cos_decl * cos_ha ]
    }
}

/// unit vector towards the satellite in local (east, north, up) coordinates of a geodetic position \[deg\] on the
/// ellipsoid surface
pub fn sat_enu (sat_ecef: &[f64;3], lat_deg: f64, lon_deg: f64)->[f64;3] {
    let e2 = 1.0 - (POL_RADIUS*POL_RADIUS)/(EQ_RADIUS*EQ_RADIUS);
    let (sin_lat, cos_lat) = lat_deg.to_radians().sin_cos();
    let (sin_lon, cos_lon) = lon_deg.to_radians().sin_cos();
    let n = EQ_RADIUS / (1.0 - e2 * sin_lat*sin_lat).sqrt();
    let p = [ n * cos_lat * cos_lon, n * cos_lat * sin_lon, n * (1.0 - e2) * sin_lat ];

    let d = [ sat_ecef[0] - p[0], sat_ecef[1] - p[1], sat_ecef[2] - p[2] ];
    let len = (d[0]*d[0] + d[1]*d[1] + d[2]*d[2]).sqrt();
    let d = [ d[0]/len, d[1]/len, d[2]/len ];

    let east = [ -sin_lon, cos_lon, 0.0 ];
    let north = [ -sin_lat * cos_lon, -sin_lat * sin_lon, cos_lat ];
    let up = [ cos_lat * cos_lon, cos_lat * sin_lon, sin_lat ];
    let dot = |a: &[f64;3], b: &[f64;3]| a[0]*b[0] + a[1]*b[1] + a[2]*b[2];
    [ dot( &d, &east), dot( &d, &north), dot( &d, &up) ]
}

/* #endregion geometry */

/* #region GeoColor pixel computation ********************************************************************************/

/// Rayleigh optical depth at sea level for a wavelength \[µm\] (Hansen & Travis 1974)
pub fn rayleigh_optical_depth (lambda_um: f64)->f64 {
    let l2 = 1.0 / (lambda_um * lambda_um);
    0.008569 * l2 * l2 * (1.0 + 0.0113 * l2 + 0.00013 * l2 * l2)
}

lazy_static! {
    static ref TAU_BLUE: f64 = rayleigh_optical_depth( 0.47);
    static ref TAU_RED: f64 = rayleigh_optical_depth( 0.64);
    static ref TAU_NIR: f64 = rayleigh_optical_depth( 0.865);
}

/// Rayleigh corrected surface (or cloud top) reflectance from a TOA reflectance (already divided by mu_s). `f` scales
/// the Rayleigh path reflectance (1.0 for a clear line of sight to the surface)
pub fn rayleigh_correct (rho_toa: f64, tau: f64, mu_s: f64, mu_v: f64, cos_scatter: f64, f: f64)->f64 {
    let phase = 0.75 * (1.0 + cos_scatter * cos_scatter);
    let rho_r = phase / (4.0 * (mu_s + mu_v)) * (1.0 - (-tau * (1.0/mu_s + 1.0/mu_v)).exp()); // single scattering
    let trans = |mu: f64| ((2.0/3.0 + mu) + (2.0/3.0 - mu) * (-tau/mu).exp()) / (4.0/3.0 + tau);  // two-stream total transmittance
    let s_alb = tau / (4.0/3.0 + tau);                                                           // two-stream spherical albedo

    let x = (rho_toa - f * rho_r) / (trans( mu_s) * trans( mu_v));
    x / (1.0 + s_alb * x)
}

#[inline] fn norm (v: f32, lo: f32, hi: f32)->f32 { ((v - lo) / (hi - lo)).clamp( 0.0, 1.0) }

/// GeoColor log scaling of reflectance (Miller et al. 2020): truncated to \[0.025, 1.2\], log10, normalized over \[-1.6, 0.176\]
#[inline] fn log_scale (rho: f32)->f32 { norm( rho.clamp( 0.025, 1.2).log10(), -1.6, 0.176) }

/// the input values of a pixel
#[derive(Debug,Clone,Copy)]
pub struct GeoClrPixel {
    pub lat: f64,
    pub blue: f32, pub red: f32, pub nir: f32, // reflectance factors (not divided by mu_s)
    pub bt07: f32, pub bt13: f32,              // brightness temperatures [K]
    pub sun: [f64;3],                          // ENU unit vector to sun
    pub sat: [f64;3],                          // ENU unit vector to satellite
}

/// compute the GeoColor RGBA of a pixel (components in \[0,1\], alpha 0 for missing data)
pub fn geoclr_rgba (p: &GeoClrPixel, cfg: &GeoClrRenderConfig)->[f32;4] {
    let mu_s = p.sun[2];
    let [lo, hi] = cfg.day_night_cos_sza;
    let w_day = ((mu_s - lo) / (hi - lo)).clamp( 0.0, 1.0).powf( 1.5) as f32;

    //--- day layer (true color)
    let mut day = [0.0f32;3];
    if w_day > 0.0 {
        if p.blue.is_nan() || p.red.is_nan() || p.nir.is_nan() { return [0.0;4] }
        let mu_s = mu_s.max( 0.02);
        let mu_v = p.sat[2].max( 0.02);
        let (mut b, mut r, mut n) = (p.blue as f64 / mu_s, p.red as f64 / mu_s, p.nir as f64 / mu_s);
        if cfg.rayleigh {
            let cos_scatter = -(p.sun[0]*p.sat[0] + p.sun[1]*p.sat[1] + p.sun[2]*p.sat[2]);
            // reduce path reflectance above cold (high) cloud tops: 0% at 283K .. 70% at 233K
            let f = if p.bt13.is_nan() { 1.0 } else { 1.0 - 0.7 * (1.0 - norm( p.bt13, 233.0, 283.0)) as f64 };
            b = rayleigh_correct( b, *TAU_BLUE, mu_s, mu_v, cos_scatter, f);
            r = rayleigh_correct( r, *TAU_RED, mu_s, mu_v, cos_scatter, f);
            n = rayleigh_correct( n, *TAU_NIR, mu_s, mu_v, cos_scatter, f);
        }
        let (b, r, n) = (b as f32, r as f32, n as f32);
        let g = cfg.green[0] * b + cfg.green[1] * r + cfg.green[2] * n;
        day = [ log_scale(r), log_scale(g), log_scale(b) ];
    }

    //--- night layer (IR clouds over low clouds over surface)
    let mut night = [0.0f32;3];
    if w_day < 1.0 {
        if p.bt13.is_nan() { return [0.0;4] }
        let ir_min = if p.lat < 30.0 { 200.0 } else if p.lat > 60.0 { 220.0 } else { 200.0 + 20.0 * (p.lat as f32 - 30.0) / 30.0 };
        let n_ir = 1.0 - norm( p.bt13, ir_min, 280.0);
        let lc = if p.bt13 < 230.0 || p.bt07.is_nan() { 0.0 } else { norm( p.bt13 - p.bt07, cfg.low_cloud_btd[0], cfg.low_cloud_btd[1]) };
        const A: [f32;3] = [0.55, 0.75, 0.98];
        for i in 0..3 {
            night[i] = n_ir + (1.0 - n_ir) * (A[i] * lc + (1.0 - lc) * cfg.night_surface[i]);
        }
    }

    let c = |i: usize| w_day * day[i] + (1.0 - w_day) * night[i];
    [ c(0), c(1), c(2), 1.0 ]
}

/* #endregion GeoColor pixel computation */

/* #region rendering *************************************************************************************************/

/// size and georeference of an output image
#[derive(Debug,Clone)]
pub struct GeoClrTarget {
    pub width: usize,
    pub height: usize,
    pub geo_transform: [f64;6],
    pub srs_wkt: String,
}

/// time spent in rendering (pixel computation) and writing (compression, overviews) of an image
#[derive(Debug,Default,Clone,Copy)]
pub struct GeoClrTiming {
    pub render_secs: f64,
    pub write_secs: f64,
}

/// number of rows we render and write at a time. This is the GeoTIFF block height, i.e. each strip completes a row of
/// tiles (which is required for lossy compression, see `write_rgba_strip`) and memory for the image is bounded by
/// width * STRIP_ROWS * 4 bytes
pub const STRIP_ROWS: usize = 512;

/// render the rows of a strip buffer in parallel (`f` gets the image row index and the RGBA row slice)
fn render_rows<F> (rgba: &mut [u8], width: usize, y0: usize, f: &F) where F: Fn(usize, &mut [u8]) + Sync {
    rgba.fill(0);
    let height = rgba.len() / (width * 4);
    let n_threads = thread::available_parallelism().map( |n| n.get()).unwrap_or(4);
    let rows_per_chunk = height.div_ceil( n_threads * 4).max(1);
    let chunks: Vec<(usize, &mut [u8])> = rgba.chunks_mut( rows_per_chunk * width * 4).enumerate().collect();
    let chunks = std::sync::Mutex::new( chunks.into_iter());
    thread::scope( |s| {
        for _ in 0..n_threads {
            s.spawn( || {
                loop {
                    let item = chunks.lock().unwrap().next();
                    let Some((ci, chunk)) = item else { break };
                    for (k, row) in chunk.chunks_mut( width * 4).enumerate() { f( y0 + ci * rows_per_chunk + k, row) }
                }
            });
        }
    });
}

#[inline] fn to_u8 (v: f32)->u8 { (v * 255.0).round().clamp( 0.0, 255.0) as u8 }

/// pixel inputs of a scene at instrument angles (x,y) and geodetic position (lat,lon)
fn scene_pixel (scene: &GeoClrScene, sun: &SunPosition, sat_ecef: &[f64;3], x: f64, y: f64, lat: f64, lon: f64, sharpen: bool)->GeoClrPixel {
    let mut blue = scene.blue.sample( x, y);
    let red = scene.red.sample( x, y);
    let mut nir = scene.nir.sample( x, y);
    if sharpen {
        if let Some(red_lo) = &scene.red_lo {
            let r_lo = red_lo.sample( x, y);
            if r_lo > 0.001 && !red.is_nan() {
                let ratio = (red / r_lo).clamp( 0.0, 1.5);
                blue *= ratio;
                nir *= ratio;
            }
        }
    }
    GeoClrPixel {
        lat, blue, red, nir,
        bt07: scene.swir.sample( x, y), bt13: scene.ir.sample( x, y),
        sun: sun.enu( lat, lon), sat: sat_enu( sat_ecef, lat, lon)
    }
}

/// scan mid time (sun position reference)
fn scene_time (scene: &GeoClrScene)->DateTime<Utc> { scene.start + TimeDelta::seconds( 75) }

/// the native fixed grid output image of a scene (the band grid closest to `cfg.resolution_m`)
pub fn native_target (scene: &GeoClrScene, cfg: &GeoClrRenderConfig)->GeoClrTarget {
    let grid = scene.grid_for_resolution( cfg.resolution_m);
    let pph = scene.proj.sat_distance() - EQ_RADIUS;
    let geo_transform = [ (grid.x0 - grid.dx/2.0) * pph, grid.dx * pph, 0.0, (grid.y0 - grid.dy/2.0) * pph, 0.0, grid.dy * pph ];
    GeoClrTarget { width: grid.width, height: grid.height, geo_transform, srs_wkt: scene.srs_wkt.clone() }
}

/// render a scene on its native fixed grid into a GeoTIFF
pub fn render_native (scene: &GeoClrScene, cfg: &GeoClrRenderConfig, path: &Path)->Result<GeoClrTiming> {
    let grid = scene.grid_for_resolution( cfg.resolution_m);
    let target = native_target( scene, cfg);
    let sun = SunPosition::new( scene_time( scene));
    let sat_ecef = scene.proj.sat_ecef();
    let sharpen = cfg.sharpen && grid.band == scene.red.band && scene.red_lo.is_some();

    write_geotiff_strips( path, &target, &cfg.compress, cfg.quality, |j, row| {
        let y = grid.y0 + j as f64 * grid.dy;
        for i in 0..target.width {
            let x = grid.x0 + i as f64 * grid.dx;
            if let Some((lat, lon)) = scene.proj.lat_lon_from_instrument_angles( x, y) {
                let p = scene_pixel( scene, &sun, &sat_ecef, x, y, lat, lon, sharpen);
                let c = geoclr_rgba( &p, cfg);
                row[i*4..i*4+4].copy_from_slice( &[ to_u8(c[0]), to_u8(c[1]), to_u8(c[2]), to_u8(c[3]) ]);
            }
        }
    })
}

/// a lat/lon (EPSG:4326) output grid. Coordinates are cell edges
#[derive(Debug,Clone,Copy,Serialize,Deserialize)]
pub struct LatLonGrid { pub west: f64, pub south: f64, pub east: f64, pub north: f64, pub res_deg: f64 }

impl LatLonGrid {
    pub fn width (&self)->usize { ((self.east - self.west) / self.res_deg).round() as usize }
    pub fn height (&self)->usize { ((self.north - self.south) / self.res_deg).round() as usize }

    pub fn target (&self)->Result<GeoClrTarget> {
        let geo_transform = [ self.west, self.res_deg, 0.0, self.north, 0.0, -self.res_deg ];
        Ok( GeoClrTarget { width: self.width(), height: self.height(), geo_transform, srs_wkt: SpatialRef::from_epsg( 4326)?.to_wkt()? } )
    }
}

/// render one or more scenes onto a lat/lon grid into a GeoTIFF. Where scenes overlap we blend them by view zenith
/// angle difference (the scene with the smaller view zenith angle is preferred, with a linear transition over
/// `cfg.blend_vza_deg`)
pub fn render_lat_lon (scenes: &[&GeoClrScene], grid: &LatLonGrid, cfg: &GeoClrRenderConfig, path: &Path)->Result<GeoClrTiming> {
    let target = grid.target()?;
    let suns: Vec<SunPosition> = scenes.iter().map( |s| SunPosition::new( scene_time( s))).collect();
    let sats: Vec<[f64;3]> = scenes.iter().map( |s| s.proj.sat_ecef()).collect();
    let blend = cfg.blend_vza_deg.max( 1e-3);

    write_geotiff_strips( path, &target, &cfg.compress, cfg.quality, |j, row| {
        let lat = grid.north - (j as f64 + 0.5) * grid.res_deg;
        let mut cs: Vec<([f32;4],f64)> = Vec::with_capacity( scenes.len());
        for i in 0..target.width {
            let lon = grid.west + (i as f64 + 0.5) * grid.res_deg;
            cs.clear();
            for (k, scene) in scenes.iter().enumerate() {
                if let Some((x, y)) = scene.proj.instrument_angles_from_lat_lon( lat, lon) {
                    let p = scene_pixel( scene, &suns[k], &sats[k], x, y, lat, lon, cfg.sharpen);
                    let c = geoclr_rgba( &p, cfg);
                    if c[3] > 0.0 { cs.push( (c, p.sat[2].clamp(-1.0, 1.0).acos().to_degrees())) }
                }
            }
            let c = match cs.len() {
                0 => continue,
                1 => cs[0].0,
                _ => { // weights decrease linearly with the vza difference to the best scene
                    let vza_min = cs.iter().map( |(_,v)| *v).fold( f64::MAX, f64::min);
                    let mut acc = [0.0f32;4]; let mut wsum = 0.0f32;
                    for (c, vza) in &cs {
                        let w = (1.0 - (vza - vza_min) / blend).max( 0.0) as f32;
                        for n in 0..4 { acc[n] += w * c[n] }
                        wsum += w;
                    }
                    [ acc[0]/wsum, acc[1]/wsum, acc[2]/wsum, 1.0 ]
                }
            };
            row[i*4..i*4+4].copy_from_slice( &[ to_u8(c[0]), to_u8(c[1]), to_u8(c[2]), to_u8(c[3]) ]);
        }
    })
}

/// render and write a tiled RGBA GeoTIFF with overviews in strips of STRIP_ROWS rows (`render_row` gets the image row
/// index and the RGBA row slice, it is called in parallel). The file is written to a temporary path first and then
/// renamed. `quality` is used for lossy compression (WEBP_LEVEL). Compression and overview generation use all CPUs
pub fn write_geotiff_strips<F> (path: &Path, target: &GeoClrTarget, compress: &str, quality: u8, render_row: F)->Result<GeoClrTiming>
    where F: Fn(usize, &mut [u8]) + Sync
{
    use odin_gdal::gdal::raster::ColorInterpretation::*;
    let mut timing = GeoClrTiming::default();
    let tmp_path = path.with_extension( "tmp.tif");
    {
        let driver = DriverManager::get_driver_by_name( "GTiff")?;
        let mut opts = vec![ "TILED=YES".to_string(), format!("BLOCKXSIZE={STRIP_ROWS}"), format!("BLOCKYSIZE={STRIP_ROWS}"),
                             "BIGTIFF=IF_SAFER".into(), "NUM_THREADS=ALL_CPUS".into() ];
        let c = compress.to_uppercase();
        if c != "NONE" { opts.push( format!("COMPRESS={c}")) }
        match c.as_str() {
            "DEFLATE" | "ZSTD" | "LZW" | "LZMA" => opts.push( "PREDICTOR=2".into()),
            "WEBP" => opts.push( format!("WEBP_LEVEL={}", quality.clamp(1, 100))),
            _ => {}
        }
        let opts = RasterCreationOptions::from_iter( opts.iter().map( |s| s.as_str()));

        let mut ds = driver.create_with_band_type_with_options::<u8,_>( &tmp_path, target.width, target.height, 4, &opts)?;
        ds.set_geo_transform( &target.geo_transform)?;
        ds.set_spatial_ref( &SpatialRef::from_wkt( &target.srs_wkt)?)?;
        for (b, ci) in [RedBand, GreenBand, BlueBand, AlphaBand].into_iter().enumerate() {
            ds.rasterband( b + 1)?.set_color_interpretation( ci)?;
        }

        let mut strip = vec![ 0u8; target.width * STRIP_ROWS.min( target.height) * 4];
        for y0 in (0..target.height).step_by( STRIP_ROWS) {
            let rows = STRIP_ROWS.min( target.height - y0);
            let buf = &mut strip[ ..target.width * rows * 4];

            let t = Instant::now();
            render_rows( buf, target.width, y0, &render_row);
            timing.render_secs += t.elapsed().as_secs_f64();

            let t = Instant::now();
            write_rgba_strip( &ds, target.width, y0, rows, buf)?;
            timing.write_secs += t.elapsed().as_secs_f64();
        }
        drop( strip);

        // overviews inherit the compression settings, GDAL_NUM_THREADS parallelizes their compression
        let t = Instant::now();
        odin_gdal::gdal::config::set_config_option( "GDAL_NUM_THREADS", "ALL_CPUS")?;
        if c == "WEBP" { odin_gdal::gdal::config::set_config_option( "WEBP_LEVEL_OVERVIEW", &quality.clamp(1, 100).to_string())?; }
        ds.build_overviews( "AVERAGE", &[2, 4, 8, 16, 32, 64], &[])?; // zoomed out WMS requests use the coarse levels
        timing.write_secs += t.elapsed().as_secs_f64();
    }
    std::fs::rename( &tmp_path, path)?;
    Ok(timing)
}

/// write interleaved RGBA rows with a single dataset level RasterIO call. Writing band by band would be wrong for
/// lossy pixel interleaved compression (WEBP): if tiles get flushed from the block cache before all bands are written
/// they are re-read and re-compressed, i.e. they accumulate compression losses (or partially written bands)
fn write_rgba_strip (ds: &Dataset, width: usize, y0: usize, rows: usize, rgba: &[u8])->Result<()> {
    let mut band_map: [i32;4] = [1, 2, 3, 4];

    let res = unsafe {
        gdal_sys::GDALDatasetRasterIO(
            ds.c_dataset(), gdal_sys::GDALRWFlag::GF_Write,
            0, y0 as i32, width as i32, rows as i32,
            rgba.as_ptr() as *mut std::ffi::c_void, width as i32, rows as i32,
            <u8 as GdalType>::gdal_ordinal(), 4, band_map.as_mut_ptr(), // GDT_Byte (<3.13) or GDT_UInt8 (>=3.13)
            4, (width * 4) as i32, 1) // pixel, line, band spacing of the interleaved buffer
    };
    if res != gdal_sys::CPLErr::CE_None { return Err( misc_error( format!("writing RGBA rows failed: {res}"))) }
    Ok(())
}

/// timing and size statistics of a conversion
#[derive(Debug,Default,Clone)]
pub struct GeoClrStats {
    pub read_secs: f64,
    pub render_secs: f64,
    pub write_secs: f64,
    pub input_bytes: u64,
    pub band_data_bytes: usize,
    pub output_bytes: u64,
}

/// read, render (native grid) and write a scan
pub fn convert_scan (scan: &GeoClrScan, cfg: &GeoClrRenderConfig, out_path: &Path)->Result<GeoClrStats> {
    let mut stats = GeoClrStats { input_bytes: scan.size_bytes(), ..Default::default() };
    let t = Instant::now();
    let scene = GeoClrScene::read( scan)?;
    stats.read_secs = t.elapsed().as_secs_f64();
    stats.band_data_bytes = scene.data_bytes();

    let timing = render_native( &scene, cfg, out_path)?;
    stats.render_secs = timing.render_secs;
    stats.write_secs = timing.write_secs;
    stats.output_bytes = std::fs::metadata( out_path)?.len();
    Ok(stats)
}

/// output file name of a rendered scan, e.g. `G19__geoclr__C__2026-11-20-185618z.tif` or (with variant)
/// `G19__geoclr__C__2026-11-20-185618z__mosaic.tif` (see [ODIN filename convention](https://odin-fire.org/book/conventions.html))
pub fn geoclr_file_name (sat: u32, sector: GeoClrSector, start: &DateTime<Utc>, variant: Option<&str>)->String {
    let fb = FilenameBuilder::new().push_str( &format!("G{sat}")).push_str( "geoclr").push_str( sector.product_suffix()).push_hmsz_dtg( start);
    match variant {
        Some(v) => fb.push_str( v),
        None => fb
    }.finish( "tif")
}

/* #endregion rendering */

/* #region time step store *******************************************************************************************/

/// a rendered GeoColor time step (one WMS layer). `product` is the satellite (e.g. "G19") for native fixed grid images
/// or "mosaic" for lat/lon images of all satellites
#[derive(Debug,Clone,PartialEq)]
pub struct GeoClrEntry {
    pub product: String,
    pub date: DateTime<Utc>, // scan start
    pub path: PathBuf,
}

impl GeoClrEntry {
    pub fn new (product: &str, date: DateTime<Utc>, dir: &Path)->Self {
        GeoClrEntry { product: product.to_string(), date, path: dir.join( geoclr_entry_file_name( product, &date)) }
    }

    /// the WMS layer name (file stem), e.g. "geoclr__G19__2026-11-20-193118z"
    pub fn layer_name (&self)->String {
        self.path.file_stem().and_then( |s| s.to_str()).unwrap_or("").to_string()
    }

    pub fn json_value (&self)->serde_json::Value {
        serde_json::json!({ "product": self.product, "date": self.date.timestamp_millis(), "layer": self.layer_name() })
    }
}

/// file name of a rendered time step, e.g. `geoclr__mosaic__2026-11-20-193118z.tif`
/// (see [ODIN filename convention](https://odin-fire.org/book/conventions.html))
pub fn geoclr_entry_file_name (product: &str, date: &DateTime<Utc>)->String {
    FilenameBuilder::new().push_str( "geoclr").push_str( product).push_hmsz_dtg( date).finish( "tif")
}

/// the (product, date) of a [`geoclr_entry_file_name`]
pub fn parse_geoclr_entry_file_name (name: &str)->Option<(String,DateTime<Utc>)> {
    let p = FilenameParser::try_new_with_ext( name, "tif").ok()?;
    if p.len() != 3 || p.str(0).ok()? != "geoclr" { return None }
    Some( (p.str(1).ok()?.to_string(), p.hmsz_dtg(2).ok()?) )
}

/// a new time step and the ones of the same product that were dropped because of it (a re-rendered time step with the
/// same product and date replaces the previous one and is not reported as removed)
#[derive(Debug,Clone)]
pub struct GeoClrUpdate {
    pub added: GeoClrEntry,
    pub removed: Vec<GeoClrEntry>,
}

impl GeoClrUpdate {
    pub fn json_value (&self)->serde_json::Value {
        let removed: Vec<String> = self.removed.iter().map( |e| e.layer_name()).collect();
        serde_json::json!({ "added": self.added.json_value(), "removed": removed })
    }
}

/// the available time steps of all products (oldest first)
#[derive(Debug,Default)]
pub struct GeoClrStore {
    pub max_steps: usize,
    pub entries: Vec<GeoClrEntry>,
}

impl GeoClrStore {
    pub fn new (max_steps: usize)->Self { GeoClrStore { max_steps: max_steps.max(1), entries: Vec::new() } }

    pub fn contains (&self, product: &str, date: &DateTime<Utc>)->bool {
        self.entries.iter().any( |e| e.product == product && e.date == *date)
    }

    /// add a time step (in date order per product), dropping the oldest ones of the same product above max_steps
    pub fn add (&mut self, entry: GeoClrEntry)->GeoClrUpdate {
        self.entries.retain( |e| !(e.product == entry.product && e.date == entry.date));
        let idx = self.entries.iter().position( |e| e.date > entry.date).unwrap_or( self.entries.len());
        self.entries.insert( idx, entry.clone());

        let n = self.entries.iter().filter( |e| e.product == entry.product).count();
        let mut n_drop = n.saturating_sub( self.max_steps);
        let mut removed = Vec::new();
        self.entries.retain( |e| {
            if n_drop > 0 && e.product == entry.product { n_drop -= 1; removed.push( e.clone()); false } else { true }
        });
        GeoClrUpdate { added: entry, removed }
    }

    pub fn json_value (&self)->serde_json::Value {
        let entries: Vec<serde_json::Value> = self.entries.iter().rev().map( |e| e.json_value()).collect(); // newest first
        serde_json::json!({ "entries": entries })
    }
}

/// restore the store from rendered time steps in `dir` (e.g. after restart). Files that are not needed anymore (older
/// than the max_steps newest ones of a product, temporary or unknown files) are removed
pub fn load_cached_geoclr_store (dir: &Path, max_steps: usize)->GeoClrStore {
    let mut store = GeoClrStore::new( max_steps);
    let Ok(rd) = std::fs::read_dir( dir) else { return store };
    let mut paths: Vec<PathBuf> = rd.flatten().map( |de| de.path()).filter( |p| p.is_file()).collect();
    paths.sort();

    for path in paths {
        match path.file_name().and_then( |f| f.to_str()).and_then( parse_geoclr_entry_file_name) {
            Some((product, date)) => {
                let update = store.add( GeoClrEntry { product, date, path });
                remove_entry_files( &update.removed);
            }
            None => { let _ = std::fs::remove_file( &path); }
        }
    }
    store
}

pub fn remove_entry_files (entries: &[GeoClrEntry]) {
    for e in entries {
        if let Err(err) = std::fs::remove_file( &e.path) {
            if err.kind() != std::io::ErrorKind::NotFound { eprintln!("failed to remove {:?}: {err}", e.path) }
        }
    }
}

/* #endregion time step store */

/* #region GeoColor actor ********************************************************************************************/

/// what the actor renders from the scans of its satellites
#[derive(Deserialize,Debug,Clone)]
pub enum GeoClrOutput {
    /// one native fixed grid image per satellite and scan (product is the satellite, e.g. "G19")
    Native,
    /// one lat/lon image (west, south, east, north) per time slot, blending the time matched scans of all satellites
    /// (product "mosaic"). The cell size is `resolution_m` of the first satellite config converted to degrees
    Mosaic { bounds: (f64,f64,f64,f64) },
}

/// configuration of the GoesrGeoClrActor
#[derive(Deserialize,Debug,Clone)]
pub struct GoesrGeoClrActorConfig {
    /// GeoClrConfig file names of the satellites (sector, source and render parameters)
    pub satellites: Vec<String>,

    pub output: GeoClrOutput,

    /// number of time steps we keep per product
    pub max_steps: usize,

    /// added to the expected availability time of the next scan (last scan start + scan interval + median latency)
    #[serde(deserialize_with="deserialize_duration")]
    pub check_delay: Duration,

    /// retry interval if the next scan is not complete yet
    #[serde(deserialize_with="deserialize_duration")]
    pub retry_delay: Duration,

    /// max time we wait for the scans of other satellites of a mosaic time slot after the first one is available
    #[serde(deserialize_with="deserialize_duration")]
    pub max_wait: Duration,

    /// the WMS for the rendered time steps
    pub wms: WmsConfig,
}

impl GoesrGeoClrActorConfig {
    pub fn load_satellites (&self)->Result<Vec<GeoClrConfig>> {
        self.satellites.iter().map( |name| crate::load_config::<GeoClrConfig>( name).map_err( |e| e.into())).collect()
    }
}

//--- external messages
#[derive(Debug)] pub struct ExecGeoClrSnapshotAction( pub DynDataRefAction<GeoClrStore> );

//--- internal messages (from satellite tasks and render tasks)
#[derive(Debug)] pub struct ScanAvailable { pub(crate) sat: usize, pub(crate) scan: GeoClrScan }
#[derive(Debug)] pub struct GeoClrRendered { pub(crate) result: std::result::Result<GeoClrEntry,String>, pub(crate) inputs: Vec<(usize,GeoClrScan)> }

define_actor_msg_set! { pub GoesrGeoClrActorMsg = ExecGeoClrSnapshotAction | ScanAvailable | GeoClrRendered }

/// timer id for checking mosaic slots that waited long enough
const SLOT_TIMER: i64 = 1;

/// scans of a mosaic time slot
struct PendingSlot {
    date: DateTime<Utc>,             // start of the first scan
    scans: Vec<Option<GeoClrScan>>,  // by satellite index
    since: Instant,                  // when the first scan became available
}

/// actor that periodically retrieves the ABI products of its satellites, renders GeoColor images from them (one at a
/// time in a blocking task) and keeps the store of available time steps. Each satellite has its own download task that
/// schedules checks based on the last scan start, the scan interval and the observed availability latency.
/// Product files are removed after rendering (unless `keep_files` is set), rendered files when their time step is dropped
pub struct GoesrGeoClrActor<I,U> where I: DataRefAction<GeoClrStore>, U: DataRefAction<GeoClrUpdate> {
    config: GoesrGeoClrActorConfig,
    sats: Arc<Vec<GeoClrConfig>>,
    data_dir: PathBuf,   // downloaded product files
    image_dir: PathBuf,  // rendered time steps
    store: Option<GeoClrStore>,
    tasks: Vec<JoinHandle<()>>,
    timer: Option<AbortHandle>,
    pending: Vec<PendingSlot>,
    queue: VecDeque<Vec<(usize,GeoClrScan)>>, // ready to render (oldest first)
    is_rendering: bool,
    init_action: I,   // executed once the store is restored from the cache (before any import)
    update_action: U, // executed for each new time step
}

impl<I,U> GoesrGeoClrActor<I,U> where I: DataRefAction<GeoClrStore>, U: DataRefAction<GeoClrUpdate> {
    pub fn new (config: GoesrGeoClrActorConfig, sats: Vec<GeoClrConfig>, init_action: I, update_action: U)->Self {
        Self::with_cache_dir( config, sats, odin_build::pkg_cache_dir!().join("geoclr"), init_action, update_action)
    }

    pub fn with_cache_dir (config: GoesrGeoClrActorConfig, sats: Vec<GeoClrConfig>, cache_dir: PathBuf, init_action: I, update_action: U)->Self {
        GoesrGeoClrActor {
            config, sats: Arc::new(sats), data_dir: cache_dir.join("data"), image_dir: cache_dir.join("images"),
            store: None, tasks: Vec::new(), timer: None, pending: Vec::new(), queue: VecDeque::new(), is_rendering: false,
            init_action, update_action
        }
    }

    fn is_mosaic (&self)->bool { matches!( self.config.output, GeoClrOutput::Mosaic{..}) }

    async fn start (&mut self, hself: ActorHandle<GoesrGeoClrActorMsg>)->Result<()> {
        std::fs::create_dir_all( &self.data_dir)?;
        std::fs::create_dir_all( &self.image_dir)?;
        let _ = std::fs::remove_dir_all( self.data_dir.join("tmp")); // partial downloads

        let store = load_cached_geoclr_store( &self.image_dir, self.config.max_steps);
        info!("initialized GOES-R GeoColor store with {} cached time steps", store.entries.len());
        self.init_action.execute( &store).await;
        self.store = Some(store);

        let region = self.sats.first().map( |s| s.s3_region.clone()).ok_or_else( || misc_error("no GeoColor satellites"))?;
        let client = create_s3_client( &region).await?;
        for (idx, sat) in self.sats.iter().enumerate() {
            let task = spawn( &format!("geoclr-{}", sat.bucket), run_sat( hself.clone(), idx, sat.clone(), client.clone(), self.data_dir.clone(),
                                                                         self.config.check_delay, self.config.retry_delay))?;
            self.tasks.push( task);
        }

        if self.is_mosaic() {
            self.timer = Some( hself.start_repeat_timer( SLOT_TIMER, Duration::from_secs(5), false)?);
        }
        Ok(())
    }

    fn product_of (&self, sat: usize)->String {
        if self.is_mosaic() { "mosaic".to_string() } else { format!("G{}", sat_number( &self.sats[sat])) }
    }

    fn scan_available (&mut self, sat: usize, scan: GeoClrScan) {
        let product = self.product_of( sat);
        let date = scan.start;

        if !self.is_mosaic() {
            if self.store.as_ref().map( |s| s.contains( &product, &date)).unwrap_or(false) { self.remove_inputs( &[(sat,scan)]); return } // already have it
            self.queue.push_back( vec![ (sat, scan) ]);
            return
        }

        // time match scans of all satellites (scan starts are within a few seconds)
        let n_sats = self.sats.len();
        let idx = self.pending.iter().position( |p| (p.date - date).num_seconds().abs() < 30);
        let idx = match idx {
            Some(i) => i,
            None => {
                if self.store.as_ref().map( |s| s.entries.iter().any( |e| e.product == product && (e.date - date).num_seconds().abs() < 30)).unwrap_or(false) {
                    self.remove_inputs( &[(sat,scan)]); return // already rendered (e.g. after restart)
                }
                self.pending.push( PendingSlot { date, scans: vec![ None; n_sats], since: Instant::now() });
                self.pending.len() - 1
            }
        };
        self.pending[idx].scans[sat] = Some(scan);
        if self.pending[idx].scans.iter().all( |s| s.is_some()) {
            let slot = self.pending.remove( idx);
            self.enqueue_slot( slot);
        }
    }

    fn enqueue_slot (&mut self, slot: PendingSlot) {
        let scans: Vec<(usize,GeoClrScan)> = slot.scans.into_iter().enumerate().filter_map( |(i,s)| s.map( |s| (i,s))).collect();
        if !scans.is_empty() { self.queue.push_back( scans) }
    }

    /// render mosaic slots that waited long enough with the scans we have
    fn check_pending (&mut self) {
        let max_wait = self.config.max_wait;
        let (expired, waiting): (Vec<PendingSlot>, Vec<PendingSlot>) = std::mem::take( &mut self.pending).into_iter().partition( |p| p.since.elapsed() >= max_wait);
        self.pending = waiting;
        for slot in expired {
            let missing: Vec<String> = slot.scans.iter().enumerate().filter( |(_,s)| s.is_none()).map( |(i,_)| self.sats[i].bucket.clone()).collect();
            warn!("rendering GeoColor mosaic {} without {:?}", slot.date, missing);
            self.enqueue_slot( slot);
        }
    }

    /// start rendering the oldest queued time step if we are not already rendering
    fn try_render (&mut self, hself: &ActorHandle<GoesrGeoClrActorMsg>) {
        if self.is_rendering { return }
        let Some(inputs) = self.queue.pop_front() else { return };
        self.is_rendering = true;

        let (sats, output, image_dir, hself) = (self.sats.clone(), self.config.output.clone(), self.image_dir.clone(), hself.clone());
        let product = self.product_of( inputs[0].0);
        let res = spawn( "geoclr-render", async move {
            let task_inputs = inputs.clone();
            let result = tokio::task::spawn_blocking( move || {
                render_entry( &sats, &output, &product, &task_inputs, &image_dir).map_err( |e| e.to_string())
            }).await.unwrap_or_else( |e| Err( format!("render task failed: {e}")));
            let _ = hself.send_msg( GeoClrRendered { result, inputs }).await;
        });
        if let Err(e) = res { warn!("failed to spawn GeoColor render task: {e}"); self.is_rendering = false; }
    }

    async fn rendered (&mut self, result: std::result::Result<GeoClrEntry,String>, inputs: Vec<(usize,GeoClrScan)>) {
        self.is_rendering = false;
        match result {
            Ok(entry) => if let Some(store) = &mut self.store {
                info!("new GeoColor time step {}", entry.layer_name());
                let update = store.add( entry);
                self.update_action.execute( &update).await;
                remove_entry_files( &update.removed); // not referenced anymore
            }
            Err(e) => warn!("failed to render GeoColor time step: {e}")
        }
        self.remove_inputs( &inputs);
    }

    fn remove_inputs (&self, inputs: &[(usize,GeoClrScan)]) {
        for (sat, scan) in inputs {
            if !self.sats[*sat].keep_files {
                for (_,p) in &scan.files { let _ = std::fs::remove_file( p); }
            }
        }
    }
}

impl_actor! { match msg for Actor<GoesrGeoClrActor<I,U>, GoesrGeoClrActorMsg>
    where I: DataRefAction<GeoClrStore> + Send + Sync, U: DataRefAction<GeoClrUpdate> + Send + Sync
    as

    ExecGeoClrSnapshotAction => cont! {
        if let Some(store) = &self.store { msg.0.execute( store).await; }
    }

    ScanAvailable => cont! {
        self.scan_available( msg.sat, msg.scan);
        let hself = self.hself.clone();
        self.try_render( &hself);
    }

    GeoClrRendered => cont! {
        self.rendered( msg.result, msg.inputs).await;
        let hself = self.hself.clone();
        self.try_render( &hself);
    }

    _Timer_ => cont! {
        if msg.id == SLOT_TIMER {
            self.check_pending();
            let hself = self.hself.clone();
            self.try_render( &hself);
        }
    }

    _Start_ => cont! {
        let hself = self.hself.clone();
        if let Err(e) = self.start( hself).await {
            error!("failed to start GOES-R GeoColor import: {e}");
            odin_common::report_config_error( format!("failed to start GOES-R GeoColor import: {e}"));
        }
    }

    _Terminate_ => stop! {
        for task in &self.tasks { task.abort() }
        if let Some(timer) = &self.timer { timer.abort() }
    }
}

/// satellite number from the bucket name (e.g. 19 for "noaa-goes19")
fn sat_number (sat: &GeoClrConfig)->u32 {
    sat.bucket.trim_start_matches( |c: char| !c.is_ascii_digit()).parse().unwrap_or(0)
}

/// render a time step from the given scans (blocking)
fn render_entry (sats: &[GeoClrConfig], output: &GeoClrOutput, product: &str, inputs: &[(usize,GeoClrScan)], image_dir: &Path)->Result<GeoClrEntry> {
    let t = Instant::now();
    let cfg = &sats[ inputs[0].0].render;
    let scenes = inputs.iter().map( |(_,scan)| GeoClrScene::read( scan)).collect::<Result<Vec<_>>>()?;
    let date = inputs.iter().map( |(_,s)| s.start).min().unwrap();

    let entry = GeoClrEntry::new( product, date, image_dir);
    match output {
        GeoClrOutput::Native => { render_native( &scenes[0], cfg, &entry.path)?; }
        GeoClrOutput::Mosaic{ bounds: (west, south, east, north) } => {
            let grid = LatLonGrid { west: *west, south: *south, east: *east, north: *north, res_deg: cfg.resolution_m / 111_320.0 };
            let refs: Vec<&GeoClrScene> = scenes.iter().collect();
            render_lat_lon( &refs, &grid, cfg, &entry.path)?;
        }
    }
    debug!("rendered {} in {:?}", entry.layer_name(), t.elapsed());
    Ok(entry)
}

/* #endregion GeoColor actor */

/* #region satellite tasks *******************************************************************************************/

/// nominal scan interval of a sector
fn default_interval (sector: GeoClrSector)->TimeDelta {
    match sector { GeoClrSector::Conus => TimeDelta::seconds(300), GeoClrSector::Meso1 | GeoClrSector::Meso2 => TimeDelta::seconds(60), GeoClrSector::FullDisk => TimeDelta::seconds(600) }
}

/// default latency between scan start and availability of all files (measured ~190s for CONUS)
const DEFAULT_LATENCY_SECS: i64 = 200;

/// number of recent scans we use for latency statistics
const LATENCY_WINDOW: usize = 12;

/// the download task of a satellite: retrieve the `init_scans` most recent complete scans, then check for new scans at
/// last scan start + scan interval + median latency + check_delay, retrying every retry_delay until there is a new one.
/// If we fall behind (e.g. after a network outage) only the `init_scans` newest scans are retrieved
async fn run_sat (hself: ActorHandle<GoesrGeoClrActorMsg>, sat: usize, config: GeoClrConfig, client: S3Client, data_dir: PathBuf,
                  check_delay: Duration, retry_delay: Duration) {
    let interval = default_interval( config.sector);
    let mut last: Option<DateTime<Utc>> = None;
    let mut latencies: Vec<i64> = Vec::new();

    loop {
        let now = Utc::now();
        let since = last.map( |t| t + TimeDelta::seconds(1)).unwrap_or( now - TimeDelta::hours(1));
        match list_geoclr_scans( &client, &config, since, now).await {
            Ok(scans) if !scans.is_empty() => {
                let n = scans.len();
                for so in &scans[n.saturating_sub( config.init_scans.max(1))..] {
                    latencies.push( (so.available - so.start).num_seconds());
                    match download_geoclr_scan( &client, &config, so, &data_dir).await {
                        Ok(scan) => if hself.send_msg( ScanAvailable { sat, scan }).await.is_err() { return }, // actor gone
                        Err(e) => warn!("failed to download {} scan {}: {e}", config.bucket, so.start)
                    }
                }
                if latencies.len() > LATENCY_WINDOW { latencies.drain( ..latencies.len() - LATENCY_WINDOW); }
                last = scans.last().map( |s| s.start);

                // wait for the next scan
                let latency = median( &latencies).unwrap_or( DEFAULT_LATENCY_SECS);
                let next = last.unwrap() + interval + TimeDelta::seconds( latency) + TimeDelta::from_std( check_delay).unwrap_or_default();
                if let Ok(d) = (next - Utc::now()).to_std() { tokio::time::sleep( d).await; }
                continue
            }
            Ok(_) => debug!("no new {} scan yet", config.bucket),
            Err(e) => warn!("failed to list {} scans: {e}", config.bucket)
        }
        tokio::time::sleep( retry_delay).await;
    }
}

fn median (vs: &[i64])->Option<i64> {
    if vs.is_empty() { return None }
    let mut vs = vs.to_vec();
    vs.sort();
    Some( vs[ vs.len() / 2])
}

/* #endregion satellite tasks */
