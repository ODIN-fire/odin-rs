/*
 * Copyright 2026 Peter Mehlitz
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *    http://apache.org
 *
 * Unless required by applicable law or agreed to in writing, software distributed under
 * the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND,
 * either express or implied. See the License for the specific language governing permissions and
 * limitations under the License.
 */

//! true color mosaics of JPSS (NOAA-20, NOAA-21, Suomi-NPP) VIIRS overpasses at 400m resolution.
//!
//! Tiles are the ~85s granules of the operational VIIRS SDR products that NOAA publishes in public AWS buckets
//! (`noaa-nesdis-<sat>-pds`, anonymous access, ~30min after acquisition). Per granule we download ~90MB:
//! the I1 (640nm, 375m) and M3/M4/M5 (488/555/672nm, 750m) reflectances and the 750m terrain corrected geolocation
//! and angles (`GMTCO`). Pixel positions on the 375m grid are interpolated within each scan from the 750m positions
//! (mean error ~4m compared to the 375m geolocation product, which would add ~100MB per granule).
//!
//! SDR reflectances are TOA reflectances (already divided by cos(sza)). They are ozone and Rayleigh corrected (see
//! [`odin_gdal::truecolor`]), then green (M4) and blue (M3) are ratio sharpened to 375m with I1/M5 (VIIRS has no
//! green or blue imagery band) and the image is log scaled. The swath is resampled onto an EPSG:4326 grid whose cell
//! edges are aligned to the mosaic resolution, without interpolation between rows of different scans (bow tie
//! effect). Each granule becomes a RGBA WEBP GeoTIFF tile with internal overviews (see [`crate::mosaic`])

use uom::si::{f64::Length, length::meter};
use odin_common::geo::GeoRect;
use std::{collections::HashMap, fs, path::Path, sync::Mutex, time::Instant};
use async_trait::async_trait;
use chrono::{DateTime, NaiveDateTime, TimeDelta, Utc, Timelike};
use lazy_static::lazy_static;
use regex::Regex;
use reqwest::Client;
use odin_common::fname::FilenameBuilder;
use odin_gdal::{Compression, NcFile, truecolor::{
    RgbaTarget, RgbaWriteOptions, Swath, TrueColorConfig, corrected_reflectance, cos_scatter, enu_from_zenith_azimuth,
    log_scale, ozone_optical_depth, rayleigh_optical_depth, render_rows, resample_swath, sharpen_ratio, to_u8, write_rgba_image
}};
use crate::{
    Overpass, get_with_retry,
    errors::{Result, OdinOrbitalError, op_failed},
    mosaic::{MosaicOptions, MosaicTileSource, TileImport},
    mosaic_actor::MosaicSource,
};

/// mosaic cell size \[m\] (the I-band pixel size is 375m at nadir, growing to ~800m at the swath edges)
pub const VIIRS_RES_M: f64 = 400.0;

/// sensing duration of a SDR granule \[s\]
pub const VIIRS_GRANULE_SECS: f64 = 85.35;

/// name of the VIIRS [`MosaicSource`] (and of its mosaic root dir below `cache/odin_orbital/mosaics/`)
pub const VIIRS_MOSAIC_SOURCE: &str = "jpss_viirs";

/// detector rows per scan of the imagery (I) and moderate resolution (M) bands
const I_ROWS_PER_SCAN: usize = 32;
const M_ROWS_PER_SCAN: usize = 16;

/// SDR reflectance values >= this are fill values (e.g. bow tie deletion)
const REFL_FILL_MIN: u16 = 65528;

/// geolocation and angle values below this are fill values (-999.x)
const GEO_FILL_MAX: f32 = -900.0;

/// center wavelengths \[µm\] of the bands we use
const I1_UM: f64 = 0.640;
const M3_UM: f64 = 0.488;
const M4_UM: f64 = 0.555;
const M5_UM: f64 = 0.672;

/* #region platforms and products ************************************************************************************/

/// a JPSS satellite with VIIRS SDR data in a public NOAA AWS bucket
#[derive(Debug,Clone,Copy)]
pub struct JpssPlatform {
    pub sat_id: u32,
    /// short name used in mosaic and tile names (e.g. "N20")
    pub name: &'static str,
    /// platform id in SDR file names (e.g. "j01")
    pub file_id: &'static str,
    pub bucket: &'static str,
}

pub const JPSS_PLATFORMS: [JpssPlatform;3] = [
    JpssPlatform { sat_id: 43013, name: "N20", file_id: "j01", bucket: "noaa-nesdis-n20-pds" },
    JpssPlatform { sat_id: 54234, name: "N21", file_id: "j02", bucket: "noaa-nesdis-n21-pds" },
    JpssPlatform { sat_id: 37849, name: "NPP", file_id: "npp", bucket: "noaa-nesdis-snpp-pds" }, // no SDRs on AWS after 2026-11-02
];

pub fn platform_for_sat_id (sat_id: u32)->Option<&'static JpssPlatform> { JPSS_PLATFORMS.iter().find( |p| p.sat_id == sat_id) }

/// do we have VIIRS true color mosaics (and snapshots) for `sat_id`. Suomi-NPP SDRs are not on AWS anymore
pub fn is_viirs_mosaic_sat (sat_id: u32)->bool { platform_for_sat_id( sat_id).is_some_and( |p| p.name != "NPP") }

/// the SDR products of a true color tile: (bucket prefix, file name prefix)
pub const VIIRS_PRODUCTS: [(&str,&str);5] = [
    ("VIIRS-I1-SDR", "SVI01"),
    ("VIIRS-M3-SDR", "SVM03"),
    ("VIIRS-M4-SDR", "SVM04"),
    ("VIIRS-M5-SDR", "SVM05"),
    ("VIIRS-MOD-GEO-TC", "GMTCO"),
];

lazy_static! {
    // e.g. "SVI01_j01_d20261226_t2033528_e2035173_b47181_c20261226205738072000_oebc_ops.h5"
    static ref SDR_FILE_RE: Regex = Regex::new( r"([A-Z0-9]+)_([a-z0-9]+)_(d(\d{8})_t(\d{6})(\d)_e\d{7}_b\d+)_c\d+_[a-z]+_[a-z]+\.h5$").unwrap();
    static ref S3_KEY_RE: Regex = Regex::new( r"<Key>([^<]+)</Key>").unwrap();
    static ref S3_NEXT_RE: Regex = Regex::new( r"<NextContinuationToken>([^<]+)</NextContinuationToken>").unwrap();
}

/// a parsed SDR file name
#[derive(Debug,Clone,PartialEq)]
pub struct SdrFileName {
    /// file name prefix of the product (e.g. "SVI01")
    pub product: String,
    /// platform id (e.g. "j01")
    pub platform: String,
    /// the granule id that is shared by all products of a granule (e.g. "d20261226_t2033528_e2035173_b47181")
    pub granule: String,
    pub start: DateTime<Utc>,
}

/// parse a SDR file name (or a S3 key that ends with one)
pub fn parse_sdr_file_name (key: &str)->Option<SdrFileName> {
    let c = SDR_FILE_RE.captures( key)?;
    let dt = NaiveDateTime::parse_from_str( &format!("{}{}", &c[4], &c[5]), "%Y%m%d%H%M%S").ok()?.and_utc();
    let start = dt + TimeDelta::milliseconds( c[6].parse::<i64>().ok()? * 100);
    Some( SdrFileName { product: c[1].to_string(), platform: c[2].to_string(), granule: c[3].to_string(), start })
}

/// the S3 key prefix of all granules of `product` (bucket prefix, file prefix) that started in the hour of `t`
pub fn sdr_hour_prefix (product: (&str,&str), platform: &JpssPlatform, t: &DateTime<Utc>)->String {
    format!("{}/{}/{}_{}_d{}_t{:02}", product.0, t.format("%Y/%m/%d"), product.1, platform.file_id, t.format("%Y%m%d"), t.hour())
}

/// the granules (granule id -> S3 keys of all [`VIIRS_PRODUCTS`], in that order) that started between `t0` and `t1`.
/// Granules for which not all products are available (yet) are not included
pub async fn list_viirs_granules (client: &Client, platform: &JpssPlatform, t0: DateTime<Utc>, t1: DateTime<Utc>)->Result<Vec<(SdrFileName,Vec<String>)>> {
    let mut granules: HashMap<String,(SdrFileName,Vec<Option<String>>)> = HashMap::new();
    let mut hour = t0.with_minute(0).and_then( |t| t.with_second(0)).and_then( |t| t.with_nanosecond(0)).unwrap_or(t0);
    while hour <= t1 {
        for (k, product) in VIIRS_PRODUCTS.iter().enumerate() {
            for key in list_s3_keys( client, platform.bucket, &sdr_hour_prefix( *product, platform, &hour)).await? {
                let Some(sfn) = parse_sdr_file_name( &key) else { continue };
                if sfn.start < t0 || sfn.start > t1 { continue }
                let e = granules.entry( sfn.granule.clone()).or_insert_with( || (sfn, vec![None; VIIRS_PRODUCTS.len()]));
                e.1[k] = Some(key); // the latest (re-processed) version wins
            }
        }
        hour += TimeDelta::hours(1);
    }
    let mut list: Vec<(SdrFileName,Vec<String>)> = granules.into_values()
        .filter_map( |(sfn, keys)| keys.into_iter().collect::<Option<Vec<String>>>().map( |keys| (sfn, keys)))
        .collect();
    list.sort_by_key( |(sfn,_)| sfn.start);
    Ok(list)
}

/// all keys of a public S3 bucket with `prefix` (anonymous HTTPS ListObjectsV2 requests), sorted
async fn list_s3_keys (client: &Client, bucket: &str, prefix: &str)->Result<Vec<String>> {
    let mut keys = Vec::new();
    let mut token: Option<String> = None;
    loop {
        let mut url = format!("https://{bucket}.s3.amazonaws.com/?list-type=2&prefix={prefix}");
        if let Some(t) = &token { url.push_str( &format!("&continuation-token={}", urlencode( t))) }
        let body = String::from_utf8_lossy( &get_with_retry( client, &url).await?).into_owned();
        keys.extend( S3_KEY_RE.captures_iter( &body).map( |c| c[1].to_string()));
        match S3_NEXT_RE.captures( &body) { Some(c) => token = Some( c[1].to_string()), None => break }
    }
    keys.sort();
    Ok(keys)
}

fn urlencode (s: &str)->String {
    s.bytes().map( |b| match b {
        b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
        _ => format!("%{b:02X}")
    }).collect()
}

/* #endregion platforms and products */

/* #region granule data **********************************************************************************************/

/// the (downloaded) SDR files of a granule, keyed by product file prefix (e.g. "SVI01")
pub struct ViirsGranuleFiles {
    pub name: String,
    pub files: HashMap<String,Vec<u8>>,
}

impl ViirsGranuleFiles {
    /// read the files of a granule from a directory that contains its `<product>_*.h5` files
    pub fn from_dir (dir: &Path)->Result<Self> {
        let mut files = HashMap::new();
        let mut name = None;
        for e in fs::read_dir( dir)?.filter_map( |e| e.ok()) {
            let fname = e.file_name().to_string_lossy().to_string();
            let Some(sfn) = parse_sdr_file_name( &fname) else { continue };
            if VIIRS_PRODUCTS.iter().any( |(_,p)| *p == sfn.product) {
                if name.is_none() { name = Some( sfn.granule.clone()) }
                files.insert( sfn.product, fs::read( e.path())?);
            }
        }
        for (_,p) in VIIRS_PRODUCTS { if !files.contains_key( p) { return Err( op_failed!("no {p} file in {}", dir.display())) } }
        Ok( ViirsGranuleFiles { name: name.unwrap_or_else( || "viirs".to_string()), files })
    }

    fn open (&mut self, product: &str)->Result<NcFile> {
        let data = self.files.remove( product).ok_or_else( || op_failed!("missing {product} of {}", self.name))?;
        Ok( NcFile::from_bytes( &format!("{}_{product}.h5", self.name), data)?)
    }

    pub fn size_bytes (&self)->usize { self.files.values().map( |d| d.len()).sum() }
}

/// SDR reflectances of a band with their scale and offset
struct Reflectance { raw: Vec<u16>, scale: f64, offset: f64, width: usize, height: usize }

impl Reflectance {
    #[inline] fn get (&self, p: usize)->Option<f64> {
        let v = self.raw[p];
        if v >= REFL_FILL_MIN { None } else { Some( v as f64 * self.scale + self.offset) }
    }
}

fn read_reflectance (nc: &NcFile, product: &str)->Result<Reflectance> {
    let band = match product { "SVI01" => "I1", "SVM03" => "M3", "SVM04" => "M4", "SVM05" => "M5", _ => return Err( op_failed!("unknown product {product}")) };
    let var = format!("/All_Data/VIIRS-{band}-SDR_All/Reflectance");
    let shape = nc.var_shape( &var)?;
    if shape.len() != 2 { return Err( op_failed!("unexpected shape of {var}: {shape:?}")) }
    let factors = nc.read_var::<f64>( &format!("/All_Data/VIIRS-{band}-SDR_All/ReflectanceFactors"))?;
    if factors.len() < 2 { return Err( op_failed!("no reflectance factors for {band}")) }
    Ok( Reflectance { raw: nc.read_var::<u16>( &var)?, scale: factors[0], offset: factors[1], width: shape[1], height: shape[0] })
}

/// the 750m (M band) geolocation and illumination/viewing geometry of a granule
struct ModGeometry {
    width: usize,
    height: usize,
    lat: Vec<f32>,
    lon: Vec<f32>,
    sun: Vec<[f64;3]>,  // ENU unit vectors (NaN if unknown)
    view: Vec<[f64;3]>,
}

fn read_mod_geometry (nc: &NcFile)->Result<ModGeometry> {
    let var = |v: &str| format!("/All_Data/VIIRS-MOD-GEO-TC_All/{v}");
    let shape = nc.var_shape( &var("Latitude"))?;
    if shape.len() != 2 { return Err( op_failed!("unexpected geolocation shape {shape:?}")) }
    let read = |v: &str| -> Result<Vec<f32>> {
        let a = nc.read_var::<f32>( &var(v))?;
        if a.len() != shape[0] * shape[1] { return Err( op_failed!("unexpected size of {v}")) }
        Ok( a.into_iter().map( |x| if x <= GEO_FILL_MAX { f32::NAN } else { x }).collect())
    };
    let (lat, lon) = (read( "Latitude")?, read( "Longitude")?);
    let dirs = |z: Vec<f32>, a: Vec<f32>| -> Vec<[f64;3]> {
        z.iter().zip( a.iter()).map( |(z,a)| if z.is_nan() || a.is_nan() { [f64::NAN;3] } else { enu_from_zenith_azimuth( *z as f64, *a as f64) }).collect()
    };
    let sun = dirs( read( "SolarZenithAngle")?, read( "SolarAzimuthAngle")?);
    let view = dirs( read( "SatelliteZenithAngle")?, read( "SatelliteAzimuthAngle")?);
    Ok( ModGeometry { width: shape[1], height: shape[0], lat, lon, sun, view })
}

/// interpolate pixel center coordinates of a `width` x `height` scanner grid with `rows_per_scan` rows per scan to the
/// grid with twice the resolution (e.g. VIIRS M band 750m to I band 375m). Each low resolution pixel covers 2x2 high
/// resolution pixels, i.e. high resolution centers are at ±1/4 low resolution pixels. Interpolation is bilinear in
/// ECEF coordinates within each scan (extrapolated at scan edges), never across scans. Returns (lat,lon) in degrees
/// (NaN where a required low resolution position is unknown)
pub fn interpolate_scan_geo_2x (lat: &[f32], lon: &[f32], width: usize, height: usize, rows_per_scan: usize)->(Vec<f32>,Vec<f32>) {
    let ecef: Vec<[f64;3]> = lat.iter().zip( lon.iter()).map( |(la,lo)| {
        let (la, lo) = ((*la as f64).to_radians(), (*lo as f64).to_radians());
        [la.cos() * lo.cos(), la.cos() * lo.sin(), la.sin()] // NaN propagates
    }).collect();

    let (w2, h2) = (width * 2, height * 2);
    let mut lat2 = vec![ f32::NAN; w2 * h2];
    let mut lon2 = vec![ f32::NAN; w2 * h2];
    // fractional low resolution index of high resolution index k: k/2 - 1/4
    let idx = |k: usize, n: usize| -> (usize,f64) {
        let f = k as f64 / 2.0 - 0.25;
        let i0 = (f.floor().max( 0.0) as usize).min( n.saturating_sub(2));
        (i0, f - i0 as f64)
    };

    for j2 in 0..h2 {
        let (scan, r2) = (j2 / (2*rows_per_scan), j2 % (2*rows_per_scan));
        let scan_rows = rows_per_scan.min( height - scan * rows_per_scan);
        if scan_rows < 2 { continue }
        let (r0, tr) = idx( r2, scan_rows);
        let (ja, jb) = (scan * rows_per_scan + r0, scan * rows_per_scan + r0 + 1);
        for i2 in 0..w2 {
            let (i0, ti) = idx( i2, width);
            let (a, b, c, d) = (&ecef[ja*width + i0], &ecef[ja*width + i0+1], &ecef[jb*width + i0], &ecef[jb*width + i0+1]);
            let mut p = [0.0;3];
            for k in 0..3 {
                let top = a[k] + ti * (b[k] - a[k]);
                let bottom = c[k] + ti * (d[k] - c[k]);
                p[k] = top + tr * (bottom - top);
            }
            let len = (p[0]*p[0] + p[1]*p[1] + p[2]*p[2]).sqrt();
            if !(len > 0.0) { continue } // NaN
            let q = j2 * w2 + i2;
            lat2[q] = (p[2] / len).asin().to_degrees() as f32;
            lon2[q] = p[1].atan2( p[0]).to_degrees() as f32;
        }
    }
    (lat2, lon2)
}

/// statistics of a rendered granule
#[derive(Debug,Clone,Default)]
pub struct ViirsTileStats {
    pub width: usize,   // swath (I band)
    pub height: usize,
    pub n_valid: usize, // rendered swath pixels
    pub target_width: usize,
    pub target_height: usize,
    pub read_secs: f64,
    pub render_secs: f64,
    pub resample_secs: f64,
    pub write_secs: f64,
}

/// the 375m swath RGBA image (4 bytes per pixel, alpha 0 for invalid pixels) and geolocation of a granule
pub fn render_viirs_swath (mut files: ViirsGranuleFiles, cfg: &TrueColorConfig, stats: &mut ViirsTileStats)->Result<(Swath,Vec<u8>)> {
    let t = Instant::now();
    let i1 = read_reflectance( &files.open( "SVI01")?, "SVI01")?;
    let m3 = read_reflectance( &files.open( "SVM03")?, "SVM03")?;
    let m4 = read_reflectance( &files.open( "SVM04")?, "SVM04")?;
    let m5 = read_reflectance( &files.open( "SVM05")?, "SVM05")?;
    let geo = read_mod_geometry( &files.open( "GMTCO")?)?;
    let (mw, mh) = (geo.width, geo.height);
    for m in [&m3, &m4, &m5] {
        if (m.width, m.height) != (mw, mh) { return Err( op_failed!("M band size does not match geolocation in {}", files.name)) }
    }
    if (i1.width, i1.height) != (2*mw, 2*mh) { return Err( op_failed!("I1 size does not match M bands in {}", files.name)) }
    stats.read_secs = t.elapsed().as_secs_f64();

    let t = Instant::now();
    let (iw, ih) = (i1.width, i1.height);
    let (lat, lon) = interpolate_scan_geo_2x( &geo.lat, &geo.lon, mw, mh, M_ROWS_PER_SCAN);

    // corrected M band reflectances (NaN for invalid pixels)
    let min_mu_s = cfg.max_sza_deg.to_radians().cos();
    let tau = |um: f64| (rayleigh_optical_depth( um), ozone_optical_depth( um, cfg.ozone_du));
    let (tau_i1, tau_m3, tau_m4, tau_m5) = (tau( I1_UM), tau( M3_UM), tau( M4_UM), tau( M5_UM));
    let geometry = |p: usize| -> Option<(f64,f64,f64)> { // (mu_s, mu_v, cos_scatter) of M pixel p
        let (s, v) = (&geo.sun[p], &geo.view[p]);
        if !(s[2] >= min_mu_s) || v[2].is_nan() { return None } // also catches NaN
        Some( (s[2], v[2], cos_scatter( s, v)))
    };
    let correct = |band: &Reflectance, (t, t_oz): (f64,f64)| -> Vec<f32> {
        (0..mw*mh).map( |p| match (band.get( p), geometry( p)) {
            (Some(rho), Some((mu_s, mu_v, cs))) => corrected_reflectance( rho, t, t_oz, mu_s, mu_v, cs, cfg.rayleigh) as f32,
            _ => f32::NAN
        }).collect()
    };
    let (c3, c4, c5) = (correct( &m3, tau_m3), correct( &m4, tau_m4), correct( &m5, tau_m5));

    let mut rgba = vec![ 0u8; iw * ih * 4];
    render_rows( &mut rgba, iw, 0, &|j: usize, row: &mut [u8]| {
        for i in 0..iw {
            let p = j * iw + i;
            let mp = (j/2) * mw + i/2;
            let (Some(rho), Some((mu_s, mu_v, cs))) = (i1.get( p), geometry( mp)) else { continue };
            let (g, b, r_lo) = (c4[mp], c3[mp], c5[mp]);
            if g.is_nan() || b.is_nan() { continue }
            let r = corrected_reflectance( rho, tau_i1.0, tau_i1.1, mu_s, mu_v, cs, cfg.rayleigh);
            let ratio = if r_lo.is_nan() { 1.0 } else { sharpen_ratio( r, r_lo as f64) };
            let c = [ r as f32, (g as f64 * ratio) as f32, (b as f64 * ratio) as f32 ];
            row[i*4..i*4+4].copy_from_slice( &[ to_u8( log_scale( c[0])), to_u8( log_scale( c[1])), to_u8( log_scale( c[2])), 255 ]);
        }
    });
    stats.render_secs = t.elapsed().as_secs_f64();
    stats.width = iw;
    stats.height = ih;
    stats.n_valid = rgba.chunks(4).filter( |p| p[3] != 0).count();
    Ok( (Swath { width: iw, height: ih, lat, lon, rows_per_scan: Some( I_ROWS_PER_SCAN) }, rgba) )
}

/// render a granule into a RGBA WEBP GeoTIFF tile (EPSG:4326, cell size `res` (dx,dy) \[deg\], aligned cell edges)
/// with overviews 2..16 (as needed by the mosaic GTI). This is a blocking function
pub fn render_viirs_tile (files: ViirsGranuleFiles, res: (f64,f64), cfg: &TrueColorConfig, quality: u8, path: &Path)->Result<ViirsTileStats> {
    let mut stats = ViirsTileStats::default();
    let name = files.name.clone();
    let (mut swath, rgba) = render_viirs_swath( files, cfg, &mut stats)?;
    swath.clip_antimeridian();

    let t = Instant::now();
    let bounds = swath.bounds( |i| rgba[i*4+3] != 0).ok_or_else( || op_failed!("no valid (daylight) pixels in {name}"))?;
    let target = RgbaTarget::aligned_lat_lon( bounds, res);
    let out = resample_swath( &swath, &rgba, &target)?;
    drop( rgba); drop( swath);
    stats.resample_secs = t.elapsed().as_secs_f64();
    stats.target_width = target.width;
    stats.target_height = target.height;

    let opts = RgbaWriteOptions::new( Compression::Webp, quality).with_overview_levels( &[2, 4, 8, 16]);
    let timing = write_rgba_image( path, &target, &out, &opts)?;
    stats.write_secs = timing.write_secs;
    Ok(stats)
}

/* #endregion granule data */

/* #region mosaic source *********************************************************************************************/

/// the mosaic (and WMS layer) name of an overpass, e.g. "N20__viirs__2026-12-26-2033z"
pub fn viirs_mosaic_name (overpass: &Overpass)->String {
    FilenameBuilder::new().push_str( platform_for_sat_id( overpass.sat_id).map( |p| p.name).unwrap_or("JPSS")).push_str( "viirs")
        .push_hmz_dtg( &overpass.start).finish_stem()
}

/// the (stable) tile id of a granule, e.g. "N20__viirs__2026-12-26-203352z". This does not depend on the file
/// creation time so that re-processed versions of a granule are not imported again
pub fn viirs_tile_id (platform: &JpssPlatform, granule: &SdrFileName)->String {
    FilenameBuilder::new().push_str( platform.name).push_str( "viirs").push_hmsz_dtg( &granule.start).finish_stem()
}

/// the [`MosaicSource`] for JPSS VIIRS true color mosaics (400m)
pub struct JpssViirsMosaicSource {
    true_color: TrueColorConfig,
    keys: Mutex<HashMap<String,(&'static str,Vec<String>)>>, // tile id -> (bucket, S3 keys of all products) of listed granules
}

impl JpssViirsMosaicSource {
    pub fn new (true_color: TrueColorConfig)->Self {
        JpssViirsMosaicSource { true_color, keys: Mutex::new( HashMap::new()) }
    }

    /// download the SDR files of a granule
    pub async fn download_granule (client: &Client, name: &str, bucket: &str, keys: &[String])->Result<ViirsGranuleFiles> {
        let mut files = HashMap::new();
        for key in keys {
            let sfn = parse_sdr_file_name( key).ok_or_else( || op_failed!("invalid SDR key {key}"))?;
            let data = get_with_retry( client, &format!("https://{bucket}.s3.amazonaws.com/{key}")).await?;
            files.insert( sfn.product, data);
        }
        Ok( ViirsGranuleFiles { name: name.to_string(), files })
    }
}

#[async_trait]
impl MosaicSource for JpssViirsMosaicSource {
    fn name (&self)->&str { VIIRS_MOSAIC_SOURCE }

    fn handles (&self, sat_id: u32)->bool { platform_for_sat_id( sat_id).is_some() }

    fn has_data (&self, overpass: &Overpass)->bool { !overpass.is_descending() } // JPSS daytime overpasses are ascending (13:30)

    fn mosaic_name (&self, overpass: &Overpass)->String { viirs_mosaic_name( overpass) }

    fn mosaic_title (&self, overpass: &Overpass)->String {
        format!("{} VIIRS true color {}", platform_for_sat_id( overpass.sat_id).map( |p| p.name).unwrap_or("JPSS"), overpass.start.format("%Y-%m-%d %H:%MZ"))
    }

    fn res (&self)->Length { Length::new::<meter>( VIIRS_RES_M) }

    /// granules are fixed ~85s intervals, i.e. an overpass overlaps floor(d/85s)+1 or ceil(d/85s)+1 granules depending
    /// on the phase of its start. We return the lower bound so that `complete_tile_fraction` can be reached
    fn expected_tiles (&self, overpass: &Overpass, _bbox: Option<&GeoRect>)->Option<usize> {
        let secs = (overpass.end - overpass.start).num_milliseconds() as f64 / 1000.0;
        if secs > 0.0 { Some( (secs / VIIRS_GRANULE_SECS).floor() as usize + 1) } else { None }
    }

    /// the granules that were acquired during the overpass. Note that we can't filter by `bbox` without geolocation,
    /// i.e. the overpass has to be computed for the area of interest
    async fn get_tile_sources (&self, client: &Client, overpass: &Overpass, _bbox: Option<&GeoRect>)->Result<Vec<MosaicTileSource>> {
        let platform = platform_for_sat_id( overpass.sat_id).ok_or_else( || op_failed!("no JPSS satellite {}", overpass.sat_id))?;
        let t0 = overpass.start - TimeDelta::milliseconds( (VIIRS_GRANULE_SECS * 1000.0) as i64);
        let granules = list_viirs_granules( client, platform, t0, overpass.end).await?;

        let mut map = self.keys.lock().unwrap();
        Ok( granules.into_iter().map( |(sfn, keys)| {
            let id = viirs_tile_id( platform, &sfn);
            let src = MosaicTileSource {
                id: id.clone(),
                url: format!("https://{}.s3.amazonaws.com/{}", platform.bucket, keys[0]),
                name: Some( sfn.granule.clone()),
                tone: None
            };
            map.insert( id, (platform.bucket, keys));
            src
        }).collect())
    }

    async fn import_tile (&self, client: &Client, src: &MosaicTileSource, dir: &Path, opts: &MosaicOptions, res: (f64,f64))->Result<TileImport> {
        let t0 = Instant::now();
        let path = dir.join( format!("{}.tif", src.id));
        if path.is_file() {
            return Ok( TileImport { id: src.id.clone(), stored: fs::metadata( &path)?.len(), path, downloaded: 0, secs: 0.0 })
        }

        let (bucket, keys) = self.keys.lock().unwrap().get( &src.id).cloned().ok_or_else( || op_failed!("unknown granule {}", src.id))?;
        let name = src.name.clone().unwrap_or_else( || src.id.clone());
        let files = Self::download_granule( client, &name, bucket, &keys).await?;
        let downloaded = files.size_bytes() as u64;

        let (cfg, quality) = (self.true_color.clone(), opts.quality);
        let p = path.clone();
        let res = tokio::task::spawn_blocking( move || render_viirs_tile( files, res, &cfg, quality, &p)).await
            .map_err( |e| op_failed!("VIIRS tile rendering task failed: {e}"))?;
        self.keys.lock().unwrap().remove( &src.id);
        res?;

        Ok( TileImport { id: src.id.clone(), stored: fs::metadata( &path)?.len(), path, downloaded, secs: t0.elapsed().as_secs_f64() })
    }
}

/* #endregion mosaic source */
