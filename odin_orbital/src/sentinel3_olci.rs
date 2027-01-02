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

//! true color mosaics of Sentinel-3 OLCI (Ocean and Land Colour Instrument) overpasses at 300m resolution.
//!
//! Tiles are the ~3min granules of the near real time Level-1 full resolution product (`OL_1_EFR___`, timeliness `NR`),
//! which are found in the CDSE catalog (see [`crate::sentinel3`]). We only download the files we need from each
//! product (~85MB instead of ~870MB): the radiances of the red, green and blue bands (`Oa08`, `Oa06`, `Oa04`), the
//! tie point geolocation and illumination/viewing angles, the per detector solar flux and the quality flags.
//!
//! Radiances are converted into TOA reflectances, Rayleigh corrected and log scaled (see [`odin_gdal::truecolor`],
//! which is shared with GOES-R GeoColor), then the swath is resampled onto an EPSG:4326 grid whose cell edges are
//! aligned to the mosaic resolution. Each granule becomes a RGBA WEBP GeoTIFF tile with internal overviews that is
//! combined with the other granules of the overpass by a GDAL raster tile index (see [`crate::mosaic`]).

use uom::si::{f64::Length, length::meter};
use odin_common::geo::GeoRect;
use std::{collections::HashMap, f64::consts::PI, fs, path::Path, sync::Arc, time::Instant};
use async_trait::async_trait;
use reqwest::Client;
use odin_common::fname::FilenameBuilder;
use odin_gdal::{Compression, NcFile, truecolor::{
    RgbaTarget, RgbaWriteOptions, Swath, TrueColorConfig, cos_scatter, enu_from_zenith_azimuth, ozone_optical_depth, rayleigh_optical_depth,
    render_rows, resample_swath, true_color_value, to_u8, write_rgba_image
}};
use crate::{
    Overpass,
    cdse::{CdseClient, CdseProduct},
    errors::{Result, OdinOrbitalError, op_failed},
    mosaic::{MosaicOptions, MosaicTileSource, TileImport},
    mosaic_actor::MosaicSource,
    sentinel3::{OLCI_EFR, Timeliness, get_overpass_granules, platform_for_sat_id},
};

/// nominal OLCI full resolution pixel size at nadir \[m\]
pub const OLCI_RES_M: f64 = 300.0;

/// the OLCI bands we use for red, green and blue (Oa08 665nm, Oa06 560nm, Oa04 490nm)
pub const OLCI_RGB_BANDS: [usize;3] = [8, 6, 4];

/// sensing duration of a NR granule \[s\]
pub const OLCI_GRANULE_SECS: i64 = 180;

/// name of the OLCI [`crate::mosaic_actor::MosaicSource`] (and of its mosaic root dir below `cache/odin_orbital/mosaics/`)
pub const OLCI_MOSAIC_SOURCE: &str = "sentinel3_olci";

/// `quality_flags` bit of invalid pixels
const INVALID_FLAG: u32 = 1 << 25;

/// fill value of radiances
const RADIANCE_FILL: u16 = u16::MAX;

/// fill value of tie point and full resolution coordinates and angles
const COORD_FILL: i32 = i32::MIN;

pub const TIE_GEOMETRIES: &str = "tie_geometries.nc";
pub const TIE_GEO_COORDINATES: &str = "tie_geo_coordinates.nc";
pub const GEO_COORDINATES: &str = "geo_coordinates.nc";
pub const INSTRUMENT_DATA: &str = "instrument_data.nc";
pub const QUALITY_FLAGS: &str = "qualityFlags.nc";

/// name of the radiance file of a band (e.g. "Oa08_radiance.nc")
pub fn radiance_file (band: usize)->String { format!("Oa{band:02}_radiance.nc") }

/// the product files we need for a true color tile. With `full_geo` we use the full resolution coordinates
/// (`geo_coordinates.nc`, 65MB) instead of interpolating the tie point coordinates
pub fn olci_tile_files (full_geo: bool)->Vec<String> {
    let mut files: Vec<String> = OLCI_RGB_BANDS.iter().map( |b| radiance_file( *b)).collect();
    for f in [TIE_GEOMETRIES, INSTRUMENT_DATA, QUALITY_FLAGS] { files.push( f.to_string()) }
    files.push( if full_geo { GEO_COORDINATES } else { TIE_GEO_COORDINATES }.to_string());
    files
}

/* #region granule data **********************************************************************************************/

/// the (downloaded) product files of a granule, keyed by file name
pub struct OlciGranuleFiles {
    pub name: String,
    pub files: HashMap<String,Vec<u8>>,
}

impl OlciGranuleFiles {
    /// read the files of a granule from a (SAFE) product directory
    pub fn from_dir (dir: &Path, full_geo: bool)->Result<Self> {
        let mut files = HashMap::new();
        for f in olci_tile_files( full_geo) {
            files.insert( f.clone(), fs::read( dir.join( &f)).map_err( |e| op_failed!("cannot read {f} in {}: {e}", dir.display()))?);
        }
        let name = dir.file_name().and_then( |n| n.to_str()).unwrap_or("olci").to_string();
        Ok( OlciGranuleFiles { name, files })
    }

    fn open (&mut self, file: &str)->Result<NcFile> {
        let data = self.files.remove( file).ok_or_else( || op_failed!("missing {file} of {}", self.name))?;
        Ok( NcFile::from_bytes( &format!("{}_{file}", self.name), data)?)
    }

    pub fn size_bytes (&self)->usize { self.files.values().map( |d| d.len()).sum() }
}

/// the across track tie point grid of a granule (every `ac` columns, every row)
struct TieGrid {
    rows: usize,
    cols: usize,  // tie columns
    ac: usize,    // across track subsampling factor
}

impl TieGrid {
    /// interpolation index and weight for image column `i`
    #[inline] fn col (&self, i: usize)->(usize,f64) {
        let k = (i / self.ac).min( self.cols - 2);
        (k, (i - k * self.ac) as f64 / self.ac as f64)
    }

    #[inline] fn interp3 (&self, v: &[[f64;3]], j: usize, i: usize)->[f64;3] {
        let (k, t) = self.col( i);
        let (a, b) = (&v[ j*self.cols + k], &v[ j*self.cols + k + 1]);
        let r = [ a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1]), a[2] + t * (b[2] - a[2]) ];
        let len = (r[0]*r[0] + r[1]*r[1] + r[2]*r[2]).sqrt();
        if len > 0.0 { [r[0]/len, r[1]/len, r[2]/len] } else { r }
    }
}

/// read a tie point angle (or coordinate) variable \[deg\] (NaN for fill values)
fn read_tie_deg (nc: &NcFile, var: &str)->Result<Vec<f64>> {
    let scale = nc.var_attribute_f64( var, "scale_factor")?.unwrap_or(1.0);
    let raw = nc.read_var::<f64>( var)?; // signed and unsigned (OZA, SZA) 32 bit values
    Ok( raw.into_iter().map( |v| if v == COORD_FILL as f64 || v == u32::MAX as f64 { f64::NAN } else { v * scale }).collect())
}

/// the sun and view direction (ENU unit vectors) at the tie points
fn read_tie_geometry (nc: &NcFile, n_cols: usize)->Result<(TieGrid, Vec<[f64;3]>, Vec<[f64;3]>)> {
    let shape = nc.var_shape( "SZA")?;
    if shape.len() != 2 || shape[1] < 2 { return Err( op_failed!("unexpected tie point grid shape {shape:?}")) }
    let ac = nc.attribute_f64( "ac_subsampling_factor").map( |v| v as usize).unwrap_or(64);
    let grid = TieGrid { rows: shape[0], cols: shape[1], ac };
    if (grid.cols - 1) * ac + 1 < n_cols { return Err( op_failed!("tie point grid does not cover {n_cols} columns")) }

    let (sza, saa, oza, oaa) = (read_tie_deg( nc, "SZA")?, read_tie_deg( nc, "SAA")?, read_tie_deg( nc, "OZA")?, read_tie_deg( nc, "OAA")?);
    let sun: Vec<[f64;3]> = sza.iter().zip( saa.iter()).map( |(z,a)| enu_from_zenith_azimuth( *z, *a)).collect();
    let view: Vec<[f64;3]> = oza.iter().zip( oaa.iter()).map( |(z,a)| enu_from_zenith_azimuth( *z, *a)).collect();
    Ok( (grid, sun, view) )
}

/// the pixel center coordinates of the swath, either from the full resolution coordinates or interpolated from the
/// tie point coordinates
fn read_swath (nc: &NcFile, full_geo: bool, width: usize, height: usize)->Result<Swath> {
    let (lat, lon) = if full_geo {
        let conv = |var: &str| -> Result<Vec<f32>> {
            let scale = nc.var_attribute_f64( var, "scale_factor")?.unwrap_or(1e-6);
            Ok( nc.read_var::<i32>( var)?.into_iter().map( |v| if v == COORD_FILL { f32::NAN } else { (v as f64 * scale) as f32 }).collect())
        };
        (conv( "latitude")?, conv( "longitude")?)
    } else {
        let shape = nc.var_shape( "latitude")?;
        let ac = nc.attribute_f64( "ac_subsampling_factor").map( |v| v as usize).unwrap_or(64);
        let grid = TieGrid { rows: shape[0], cols: shape[1], ac };
        if grid.rows != height || (grid.cols - 1) * ac + 1 < width { return Err( op_failed!("tie point coordinates do not match image size")) }
        let (tlat, tlon) = (read_tie_deg( nc, "latitude")?, read_tie_deg( nc, "longitude")?);
        let mut lat = vec![ f32::NAN; width * height];
        let mut lon = vec![ f32::NAN; width * height];
        for j in 0..height {
            for i in 0..width {
                let (k, t) = grid.col( i);
                let (a, b) = (j*grid.cols + k, j*grid.cols + k + 1);
                let mut dlon = tlon[b] - tlon[a];
                if dlon > 180.0 { dlon -= 360.0 } else if dlon < -180.0 { dlon += 360.0 }
                let mut x = tlon[a] + t * dlon;
                if x > 180.0 { x -= 360.0 } else if x < -180.0 { x += 360.0 }
                lat[ j*width + i] = (tlat[a] + t * (tlat[b] - tlat[a])) as f32;
                lon[ j*width + i] = x as f32;
            }
        }
        (lat, lon)
    };
    if lat.len() != width * height { return Err( op_failed!("coordinates do not match image size")) }
    Ok( Swath { width, height, lat, lon, rows_per_scan: None })
}

/// raw radiances of a band with their scale and offset
struct Radiance { raw: Vec<u16>, scale: f64, offset: f64 }

fn read_radiance (nc: &NcFile, band: usize)->Result<(Radiance,usize,usize)> {
    let var = format!("Oa{band:02}_radiance");
    let shape = nc.var_shape( &var)?;
    if shape.len() != 2 { return Err( op_failed!("unexpected shape of {var}: {shape:?}")) }
    let scale = nc.var_attribute_f64( &var, "scale_factor")?.unwrap_or(1.0);
    let offset = nc.var_attribute_f64( &var, "add_offset")?.unwrap_or(0.0);
    Ok( (Radiance { raw: nc.read_var::<u16>( &var)?, scale, offset }, shape[1], shape[0]) )
}

/// statistics of a rendered granule
#[derive(Debug,Clone,Default)]
pub struct OlciTileStats {
    pub width: usize,   // swath
    pub height: usize,
    pub n_valid: usize, // rendered swath pixels
    pub target_width: usize,
    pub target_height: usize,
    pub read_secs: f64,
    pub render_secs: f64,
    pub resample_secs: f64,
    pub write_secs: f64,
}

/// the swath RGBA image (4 bytes per pixel, alpha 0 for invalid pixels) and geolocation of a granule
pub fn render_olci_swath (mut files: OlciGranuleFiles, cfg: &TrueColorConfig, full_geo: bool, stats: &mut OlciTileStats)
    ->Result<(Swath,Vec<u8>)>
{
    let t = Instant::now();
    let mut bands = Vec::with_capacity( 3);
    let (mut width, mut height) = (0, 0);
    for b in OLCI_RGB_BANDS {
        let (rad, w, h) = read_radiance( &files.open( &radiance_file( b))?, b)?;
        if !bands.is_empty() && (w, h) != (width, height) { return Err( op_failed!("band sizes differ in {}", files.name)) }
        (width, height) = (w, h);
        bands.push( rad);
    }

    let (tie, sun, view) = read_tie_geometry( &files.open( TIE_GEOMETRIES)?, width)?;
    if tie.rows != height { return Err( op_failed!("tie point rows do not match image rows in {}", files.name)) }

    let (detectors, n_det, solar_flux, taus) = {
        let nc = files.open( INSTRUMENT_DATA)?;
        let detectors = nc.read_var::<i16>( "detector_index")?;
        let n_det = nc.var_shape( "solar_flux")?.get(1).copied().ok_or_else( || op_failed!("no detectors"))?;
        let flux = nc.read_var::<f32>( "solar_flux")?;
        let lambda0 = nc.read_var::<f32>( "lambda0")?;
        let mut solar_flux: Vec<Vec<f32>> = Vec::new();
        let mut taus: Vec<Vec<(f64,f64)>> = Vec::new(); // (rayleigh, ozone) optical depths per detector
        for b in OLCI_RGB_BANDS {
            let r = (b-1)*n_det..b*n_det;
            if r.end > flux.len() || r.end > lambda0.len() { return Err( op_failed!("no solar flux for band {b}")) }
            solar_flux.push( flux[r.clone()].to_vec());
            taus.push( lambda0[r].iter().map( |l| {
                let um = *l as f64 / 1000.0;
                (rayleigh_optical_depth( um), ozone_optical_depth( um, cfg.ozone_du))
            }).collect());
        }
        (detectors, n_det, solar_flux, taus)
    };
    let flags = files.open( QUALITY_FLAGS)?.read_var::<u32>( "quality_flags")?;
    let swath = read_swath( &files.open( if full_geo { GEO_COORDINATES } else { TIE_GEO_COORDINATES })?, full_geo, width, height)?;
    if detectors.len() != width * height || flags.len() != width * height { return Err( op_failed!("inconsistent sizes in {}", files.name)) }
    stats.read_secs = t.elapsed().as_secs_f64();

    let t = Instant::now();
    let min_mu_s = cfg.max_sza_deg.to_radians().cos();
    let mut rgba = vec![ 0u8; width * height * 4];
    render_rows( &mut rgba, width, 0, &|j: usize, row: &mut [u8]| {
        'pixel: for i in 0..width {
            let p = j * width + i;
            let det = detectors[p];
            if flags[p] & INVALID_FLAG != 0 || det < 0 || det as usize >= n_det { continue }
            let det = det as usize;

            let s = tie.interp3( &sun, j, i);
            let v = tie.interp3( &view, j, i);
            let mu_s = s[2];
            if !(mu_s >= min_mu_s) { continue } // also catches NaN
            let cs = cos_scatter( &s, &v);

            let mut c = [0u8;3];
            for (k, band) in bands.iter().enumerate() {
                let raw = band.raw[p];
                if raw == RADIANCE_FILL { continue 'pixel }
                let l = raw as f64 * band.scale + band.offset;
                let rho = PI * l / (solar_flux[k][det] as f64 * mu_s);
                let (tau, tau_oz) = taus[k][det];
                c[k] = to_u8( true_color_value( rho, tau, tau_oz, mu_s, v[2], cs, cfg.rayleigh));
            }
            row[i*4..i*4+4].copy_from_slice( &[c[0], c[1], c[2], 255]);
        }
    });
    stats.render_secs = t.elapsed().as_secs_f64();
    stats.width = width;
    stats.height = height;
    stats.n_valid = rgba.chunks(4).filter( |p| p[3] != 0).count();
    Ok( (swath, rgba) )
}

/// render a granule into a RGBA WEBP GeoTIFF tile (EPSG:4326, cell size `res` (dx,dy) \[deg\], aligned cell edges)
/// with overviews 2..16 (as needed by the mosaic GTI). This is a blocking function
pub fn render_olci_tile (files: OlciGranuleFiles, res: (f64,f64), cfg: &TrueColorConfig, full_geo: bool, quality: u8, path: &Path)
    ->Result<OlciTileStats>
{
    let mut stats = OlciTileStats::default();
    let name = files.name.clone();
    let (mut swath, rgba) = render_olci_swath( files, cfg, full_geo, &mut stats)?;
    swath.clip_antimeridian();

    let t = Instant::now();
    let bounds = swath.bounds( |i| rgba[i*4+3] != 0).ok_or_else( || op_failed!("no valid pixels in {name}"))?;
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

/// the mosaic (and WMS layer) name of an overpass, e.g. "S3B__olci__2026-12-26-1718z"
pub fn olci_mosaic_name (overpass: &Overpass)->String {
    FilenameBuilder::new().push_str( platform_for_sat_id( overpass.sat_id).unwrap_or("S3")).push_str( "olci")
        .push_hmz_dtg( &overpass.start).finish_stem()
}

/// the (stable) tile id of a granule, e.g. "S3B__olci__2026-12-26-171831z". This does not depend on the product
/// creation time so that re-processed versions of a granule are not imported again
pub fn olci_tile_id (product: &CdseProduct)->String {
    FilenameBuilder::new().push_str( product.name.get(0..3).unwrap_or("S3")).push_str( "olci")
        .push_hmsz_dtg( &product.start()).finish_stem()
}

/// the [`MosaicSource`] for Sentinel-3 OLCI true color mosaics (300m)
pub struct Sentinel3OlciMosaicSource {
    cdse: Arc<CdseClient>,
    true_color: TrueColorConfig,
    full_geo: bool,
}

impl Sentinel3OlciMosaicSource {
    pub fn new (cdse: Arc<CdseClient>, true_color: TrueColorConfig)->Self {
        Sentinel3OlciMosaicSource { cdse, true_color, full_geo: true }
    }

    /// use interpolated tie point coordinates (`full_geo: false`) instead of the (terrain corrected) full resolution
    /// coordinates. This saves 65MB of download per granule but displaces pixels in mountainous terrain by up to ~5km
    pub fn with_full_geo (mut self, full_geo: bool)->Self { self.full_geo = full_geo; self }

    /// download the files we need for a tile of the granule with the CDSE product node URL `url`
    pub async fn download_granule (&self, name: &str, url: &str)->Result<OlciGranuleFiles> {
        let mut files = HashMap::new();
        for f in olci_tile_files( self.full_geo) {
            let data = self.cdse.get_node_file( url, &f).await?.ok_or_else( || op_failed!("no {f} in {name}"))?;
            files.insert( f, data);
        }
        Ok( OlciGranuleFiles { name: name.to_string(), files })
    }
}

#[async_trait]
impl MosaicSource for Sentinel3OlciMosaicSource {
    fn name (&self)->&str { OLCI_MOSAIC_SOURCE }

    fn handles (&self, sat_id: u32)->bool { platform_for_sat_id( sat_id).is_some() }

    fn has_data (&self, overpass: &Overpass)->bool { overpass.is_descending() } // OLCI only acquires during daytime

    fn mosaic_name (&self, overpass: &Overpass)->String { olci_mosaic_name( overpass) }

    fn mosaic_title (&self, overpass: &Overpass)->String {
        format!("{} OLCI true color {}", platform_for_sat_id( overpass.sat_id).unwrap_or("S3"), overpass.start.format("%Y-%m-%d %H:%MZ"))
    }

    fn res (&self)->Length { Length::new::<meter>( OLCI_RES_M) }

    /// granules are fixed 3min intervals, i.e. the overpass duration (plus partial granules at both ends)
    fn expected_tiles (&self, overpass: &Overpass, _bbox: Option<&GeoRect>)->Option<usize> {
        let secs = (overpass.end - overpass.start).num_seconds();
        if secs > 0 { Some( (secs as f64 / OLCI_GRANULE_SECS as f64).ceil() as usize + 1) } else { None }
    }

    async fn get_tile_sources (&self, _client: &Client, overpass: &Overpass, bbox: Option<&GeoRect>)->Result<Vec<MosaicTileSource>> {
        let granules = get_overpass_granules( &self.cdse, overpass, OLCI_EFR, Timeliness::NearRealTime, bbox).await?;
        Ok( granules.iter().map( |g| MosaicTileSource {
            id: olci_tile_id( g),
            url: self.cdse.product_node_url( g),
            name: Some( g.name.clone()),
            tone: None
        }).collect())
    }

    async fn import_tile (&self, _client: &Client, src: &MosaicTileSource, dir: &Path, opts: &MosaicOptions, res: (f64,f64))->Result<TileImport> {
        let t0 = Instant::now();
        let path = dir.join( format!("{}.tif", src.id));
        if path.is_file() {
            return Ok( TileImport { id: src.id.clone(), stored: fs::metadata( &path)?.len(), path, downloaded: 0, secs: 0.0 })
        }

        let name = src.name.clone().unwrap_or_else( || src.id.clone());
        let files = self.download_granule( &name, &src.url).await?;
        let downloaded = files.size_bytes() as u64;

        let (cfg, full_geo, quality) = (self.true_color.clone(), self.full_geo, opts.quality);
        let p = path.clone();
        tokio::task::spawn_blocking( move || render_olci_tile( files, res, &cfg, full_geo, quality, &p)).await
            .map_err( |e| op_failed!("OLCI tile rendering task failed: {e}"))??;

        Ok( TileImport { id: src.id.clone(), stored: fs::metadata( &path)?.len(), path, downloaded, secs: t0.elapsed().as_secs_f64() })
    }
}

/* #endregion mosaic source */
