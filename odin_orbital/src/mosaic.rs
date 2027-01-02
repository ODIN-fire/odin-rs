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
 * either express or implied. See the License for the specific language governing permissions
 * and limitations under the License.
 */

//! sensor independent functions to build true color mosaics of satellite overpasses from (UTM projected) RGB tiles
//! such as Sentinel-2 TCI images or Landsat 8/9 band composites.
//!
//! A mosaic is a directory that contains
//!  - the imported tiles as lossy WEBP compressed RGBA COGs (`<tile-id>.tif`). The alpha band is computed from the
//!    nodata value (0) of the source tiles. We need an alpha band (instead of a GDAL mask band, which would be the
//!    standard for JPEG compression) since the GTI driver ignores mask bands of tiles it has to reproject, i.e.
//!    tile areas outside of the valid data would hide overlapping neighbor tiles
//!  - a GDAL Raster Tile Index (`mosaic_<version>.gti.gpkg`) in EPSG:4326 that combines all tiles regardless of their
//!    UTM zone (tiles are reprojected on the fly). The GTI exposes the tile overviews (factor 2,4,8,16) as its own overviews
//!  - a low resolution overview mosaic (`overview_<version>.tif`, factor 32 and its internal overviews) that is used for
//!    coarser overview levels so that requests for large areas don't have to open all tiles
//!
//! Mosaics are rebuilt with increasing versions when new tiles become available, i.e. the files of a previous version
//! can still be used by ongoing requests until they are removed with [`remove_old_versions`].
//!
//! The GTI can be used as the dataset of a WMS layer with [`odin_gdal::wms_srv::WmsStyleConfig::Rgba`] style

use uom::si::{f64::Length, length::meter};
use odin_common::angle::Latitude;
use std::{fs, path::{Path, PathBuf}, sync::Arc, time::Instant};
use reqwest::Client;
use tokio::{sync::Semaphore, task::JoinSet};
use odin_gdal::{GeoGrid, read_raster_info, apps::{tile_index_file, translate_file, warp_files}};
use crate::{errors::{Result, OdinOrbitalError, op_failed}, mosaic_actor::MosaicSource, download_with_retry};

/// file name of the GDAL Raster Tile Index of a mosaic version
pub fn gti_name (version: u32)->String { format!("mosaic_{version}.gti.gpkg") }

/// file name of the low resolution overview mosaic of a mosaic version
pub fn overview_name (version: u32)->String { format!("overview_{version}.tif") }

fn parse_version (fname: &str)->Option<u32> {
    fname.strip_prefix("mosaic_").and_then( |s| s.strip_suffix(".gti.gpkg"))
        .or_else( || fname.strip_prefix("overview_").and_then( |s| s.strip_suffix(".tif")))
        .and_then( |s| s.parse::<u32>().ok())
}

fn is_mosaic_file (fname: &str)->bool { parse_version( fname).is_some() }

/// the latest mosaic version (and its GTI path) in `dir`, if any
pub fn find_latest_mosaic (dir: &Path)->Option<(u32,PathBuf)> {
    let rd = fs::read_dir( dir).ok()?;
    rd.filter_map( |e| e.ok())
        .filter_map( |e| e.file_name().to_str().and_then( |n| if n.ends_with(".gti.gpkg") { parse_version( n) } else { None }))
        .max()
        .map( |v| (v, dir.join( gti_name( v))))
}

/// remove all mosaic files (GTI and overview) in `dir` that have a version < `version`
pub fn remove_old_versions (dir: &Path, version: u32) {
    if let Ok(rd) = fs::read_dir( dir) {
        for e in rd.filter_map( |e| e.ok()) {
            if let Some(v) = e.file_name().to_str().and_then( parse_version) {
                if v < version { let _ = fs::remove_file( e.path()); }
            }
        }
    }
}

/// number of overview levels of the GTI that are computed from tile overviews (factor 2^(i+1))
const N_TILE_OVERVIEWS: usize = 4;

/// downsampling factor of the overview mosaic
const OVERVIEW_FACTOR: usize = 32;

const M_PER_DEG_LAT: f64 = 111_320.0;

/// source tile of a mosaic
#[derive(Debug, Clone)]
pub struct MosaicTileSource {
    pub id: String, // unique tile id - used as the file name of the imported tile
    pub url: String, // URL of the (RGB, 8 bit, nodata=0) source raster (e.g. GeoTIFF or JPEG2000) or of the source product
    pub name: Option<String>, // optional product name (if different from id)
    pub tone: Option<ToneCorrection>, // optional color correction applied during import
}

/// per channel color correction of 8 bit RGB images that are not atmospherically corrected (e.g. Sentinel-2 L1C TCI):
/// subtract the haze (`dark` values, usually estimated from the darkest pixels of all tiles of an overpass so that
/// tiles are consistent), then apply a soft knee curve `(1-exp(-k·x))/(1-exp(-k))` that brightens mid-tones and
/// compresses highlights instead of clipping them, followed by a `toe` exponent that keeps dark areas (water) dark.
/// Nodata (0) is preserved, valid pixels are mapped to [1..255]
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ToneCorrection {
    pub dark: [u8;3],
    pub knee: f32,
    pub toe: f32,
}

impl ToneCorrection {
    pub fn new (dark: [u8;3])->Self { ToneCorrection { dark, knee: 2.0, toe: 1.2 } }

    /// lookup table for channel `c` (0: red, 1: green, 2: blue)
    pub fn lut (&self, c: usize)->[u8;256] {
        let d = self.dark[c].min(200) as f32;
        let norm = 1.0 - (-self.knee).exp();
        let mut lut = [0u8;256];
        for v in 1..256 {
            let x = ((v as f32 - d) / (255.0 - d)).clamp( 0.0, 1.0);
            let y = ((1.0 - (-self.knee * x).exp()) / norm).powf( self.toe);
            lut[v] = (255.0 * y).round().clamp( 1.0, 255.0) as u8;
        }
        lut
    }

    /// a VRT for the RGB raster with grid `src_grid` at `src_path` that applies this correction
    pub fn vrt_xml (&self, src_grid: &GeoGrid, src_path: &Path)->Result<String> {
        let (w, h) = (src_grid.width, src_grid.height);
        let gt = src_grid.geo_transform;
        let srs = match &src_grid.crs { Some(crs) => crs.to_wkt()?, None => String::new() };
        let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
        let src = esc( &src_path.display().to_string());
        let mut xml = format!("<VRTDataset rasterXSize=\"{w}\" rasterYSize=\"{h}\">\n  <SRS>{}</SRS>\n  <GeoTransform>{}, {}, {}, {}, {}, {}</GeoTransform>\n",
                              esc( &srs), gt[0], gt[1], gt[2], gt[3], gt[4], gt[5]);
        for (c, ci) in ["Red", "Green", "Blue"].iter().enumerate() {
            let lut: Vec<String> = self.lut(c).iter().enumerate().map( |(i,v)| format!("{i}:{v}")).collect();
            xml.push_str( &format!("  <VRTRasterBand dataType=\"Byte\" band=\"{}\">\n    <NoDataValue>0</NoDataValue>\n    <ColorInterp>{ci}</ColorInterp>\n    <ComplexSource>\n      <SourceFilename relativeToVRT=\"0\">{src}</SourceFilename>\n      <SourceBand>{}</SourceBand>\n      <NODATA>0</NODATA>\n      <LUT>{}</LUT>\n    </ComplexSource>\n  </VRTRasterBand>\n",
                                   c+1, c+1, lut.join(",")));
        }
        xml.push_str( "</VRTDataset>\n");
        Ok(xml)
    }
}

#[derive(Debug, Clone)]
pub struct MosaicOptions {
    pub quality: u8, // lossy WEBP quality [1-100]
    pub max_jobs: usize, // max number of concurrent tile imports
    pub gdal_threads: usize, // number of threads per tile conversion
}

impl Default for MosaicOptions {
    fn default()->Self { MosaicOptions { quality: 85, max_jobs: 4, gdal_threads: 2 } }
}

/// result of a single tile import
#[derive(Debug, Clone)]
pub struct TileImport {
    pub id: String,
    pub path: PathBuf,
    pub downloaded: u64, // bytes (0 if the tile already existed)
    pub stored: u64, // bytes of the imported tile
    pub secs: f64,
}

/// the EPSG:4326 cell size in degrees (x,y) that corresponds to `res` at latitude `lat`
pub fn res_deg (res: Length, lat: Latitude)->(f64,f64) {
    let dy = res.get::<meter>() / M_PER_DEG_LAT;
    (dy / lat.cos(), dy)
}

/// import all `sources` into `dir` (concurrently) with the [`MosaicSource::import_tile`] function of `source`, skipping
/// tiles that already exist. `res` is the (dx,dy) cell size \[deg\] of the mosaic (see [`res_deg`]). Each result is
/// either a successful [`TileImport`] or the error for the respective source (failing tiles do not abort the import).
/// `on_done` is called whenever a tile import has completed (e.g. to report progress)
pub async fn import_tiles<S,F> (source: &Arc<S>, client: &Client, sources: &[MosaicTileSource], dir: &Path, opts: &MosaicOptions,
                              res: (f64,f64), on_done: F)->Vec<(MosaicTileSource,Result<TileImport>)>
    where S: MosaicSource + ?Sized, F: Fn(&MosaicTileSource,&Result<TileImport>)
{
    let semaphore = Arc::new( Semaphore::new( opts.max_jobs.max(1)));
    let mut join_set = JoinSet::new();

    for (i,src) in sources.iter().enumerate() {
        let semaphore = semaphore.clone();
        let client = client.clone();
        let src = src.clone();
        let dir = dir.to_path_buf();
        let opts = opts.clone();
        let source = source.clone();

        join_set.spawn( async move {
            let _permit = semaphore.acquire_owned().await;
            let result = source.import_tile( &client, &src, &dir, &opts, res).await;
            (i, src, result)
        });
    }

    let mut results: Vec<(usize,MosaicTileSource,Result<TileImport>)> = Vec::with_capacity( sources.len());
    while let Some(jr) = join_set.join_next().await {
        match jr {
            Ok(r) => { on_done( &r.1, &r.2); results.push( r) }
            Err(e) => eprintln!("tile import task failed: {e}") // only on panic - we don't know the source
        }
    }
    results.sort_by_key( |r| r.0);
    results.into_iter().map( |(_,src,res)| (src,res)).collect()
}

/// download the (RGB, 8 bit, nodata=0) source tile and convert it into a RGBA WEBP COG. The source is downloaded
/// completely before conversion (instead of GDAL /vsicurl/ range requests) so that we can retry (see
/// [`download_with_retry`]) and report separately.
/// This is the default [`MosaicSource::import_tile`] implementation
pub async fn import_tile (client: &Client, src: &MosaicTileSource, dir: &Path, opts: &MosaicOptions)->Result<TileImport> {
    let t0 = Instant::now();
    let path = dir.join( format!("{}.tif", src.id));
    if path.is_file() {
        return Ok( TileImport { id: src.id.clone(), stored: fs::metadata( &path)?.len(), path, downloaded: 0, secs: 0.0 })
    }

    let src_path = dir.join( format!("{}.src.tif", src.id));
    let downloaded = download_with_retry( client, &src.url, &src_path).await?;

    let tmp_path = dir.join( format!("{}.tif.tmp", src.id));
    let (quality, threads) = (opts.quality, opts.gdal_threads);
    let res = {
        let (src_path, tmp_path) = (src_path.clone(), tmp_path.clone());
        let tone = src.tone;
        tokio::task::spawn_blocking( move || convert_rgb_tile( &src_path, &tmp_path, quality, threads, tone.as_ref())).await
    };
    let _ = fs::remove_file( &src_path);

    match res {
        Ok(Ok(())) => {
            fs::rename( &tmp_path, &path)?;
            Ok( TileImport { id: src.id.clone(), stored: fs::metadata( &path)?.len(), path, downloaded, secs: t0.elapsed().as_secs_f64() })
        }
        Ok(Err(e)) => { let _ = fs::remove_file( &tmp_path); Err(e) }
        Err(e) => { let _ = fs::remove_file( &tmp_path); Err( op_failed!("tile conversion task failed: {e}")) }
    }
}

/// convert a RGB (8 bit, nodata=0) raster into a lossy WEBP compressed RGBA COG with internal overviews, applying the
/// optional tone correction. The alpha band is derived from the nodata value, which is then removed. This is a
/// blocking function
pub fn convert_rgb_tile (src: &Path, dst: &Path, quality: u8, threads: usize, tone: Option<&ToneCorrection>)->Result<()> {
    let src_str = src.to_str().ok_or_else( || op_failed!("invalid tile path {}", src.display()))?;
    let vrt_path = src.with_extension("vrt");
    let res = if let Some(tone) = tone {
        let info = read_raster_info( src)?;
        fs::write( &vrt_path, tone.vrt_xml( &info.grid, src)?)?;
        let vrt_str = vrt_path.to_str().ok_or_else( || op_failed!("invalid VRT path {}", vrt_path.display()))?;
        translate_rgba( vrt_str, dst, quality, threads)
    } else {
        translate_rgba( src_str, dst, quality, threads)
    };
    if tone.is_some() { let _ = fs::remove_file( &vrt_path); }
    res
}

fn translate_rgba (src: &str, dst: &Path, quality: u8, threads: usize)->Result<()> {
    let quality = format!("QUALITY={}", quality.clamp(1,100));
    let threads = format!("NUM_THREADS={}", threads.max(1));

    translate_file( src, dst, &[
        "-of", "COG", "-co", "COMPRESS=WEBP", "-co", &quality, "-co", &threads, "-co", "OVERVIEW_RESAMPLING=AVERAGE",
        "-b", "1", "-b", "2", "-b", "3", "-b", "mask", "-colorinterp", "red,green,blue,alpha", "-a_nodata", "none"
    ])?;
    Ok(())
}

/// build version `version` of the GTI (and the overview mosaic it uses) for the given imported `tiles` in `dir`. The
/// resolution of the mosaic is given in degrees (see [`res_deg`]). Returns the path of the GTI. Files of previous
/// versions are not touched. This is a blocking function
pub fn build_mosaic (dir: &Path, tiles: &[PathBuf], res: (f64,f64), quality: u8, version: u32)->Result<PathBuf> {
    if tiles.is_empty() { return Err( op_failed!("no tiles for mosaic in {}", dir.display())) }

    let gti_path = dir.join( gti_name( version));
    let ovr_path = dir.join( overview_name( version));

    let mut tile_names: Vec<String> = Vec::with_capacity( tiles.len());
    for p in tiles {
        let p = fs::canonicalize( p)?; // GTI locations should not depend on the current dir
        tile_names.push( p.to_str().ok_or_else( || op_failed!("invalid tile path {}", p.display()))?.to_string());
    }
    let tile_names: Vec<&str> = tile_names.iter().map( |s| s.as_str()).collect();

    // (1) GTI with tile overview levels
    let mut meta: Vec<String> = (0..N_TILE_OVERVIEWS).map( |i| format!("OVERVIEW_{i}_FACTOR={}", 1 << (i+1))).collect();
    create_gti( &gti_path, &tile_names, res, &meta)?;

    // (2) overview mosaic computed from GTI tile overviews
    let _ = fs::remove_file( &ovr_path);
    let n_ovr = {
        let gti_info = read_raster_info( &gti_path)?;
        let (w, h) = (gti_info.grid.width, gti_info.grid.height);
        let (w, h) = (w.div_ceil( OVERVIEW_FACTOR).to_string(), h.div_ceil( OVERVIEW_FACTOR).to_string());
        let quality = format!("QUALITY={}", quality.clamp(1,100));
        let gti_str = gti_path.to_str().ok_or_else( || op_failed!("invalid GTI path {}", gti_path.display()))?;
        warp_files( &[gti_str], &ovr_path, &[
            "-of", "COG", "-ts", &w, &h, "-r", "average", "-ovr", "AUTO", "-multi", "-wo", "NUM_THREADS=ALL_CPUS",
            "-co", "COMPRESS=WEBP", "-co", &quality, "-co", "NUM_THREADS=ALL_CPUS", "-co", "OVERVIEW_RESAMPLING=AVERAGE"
        ])?;
        read_raster_info( &ovr_path)?.band_info[0].n_overviews
    };

    // (3) GTI with tile overviews and overview mosaic levels
    let ovr_name = fs::canonicalize( &ovr_path)?.to_str().ok_or_else( || op_failed!("invalid overview path"))?.to_string();
    let mut idx = N_TILE_OVERVIEWS;
    meta.push( format!("OVERVIEW_{idx}_DATASET={ovr_name}"));
    for level in 0..n_ovr {
        idx += 1;
        meta.push( format!("OVERVIEW_{idx}_DATASET={ovr_name}"));
        meta.push( format!("OVERVIEW_{idx}_OPEN_OPTIONS=OVERVIEW_LEVEL={level}"));
    }
    create_gti( &gti_path, &tile_names, res, &meta)?;

    Ok( gti_path)
}

fn create_gti (gti_path: &Path, tile_names: &[&str], res: (f64,f64), meta: &[String])->Result<()> {
    let _ = fs::remove_file( gti_path);
    let (rx, ry) = (res.0.to_string(), res.1.to_string());

    let mut args: Vec<&str> = vec![
        "-f", "GPKG", "-t_srs", "EPSG:4326", "-lyr_name", "tiles", "-tr", &rx, &ry,
        "-ot", "Byte", "-bandcount", "4", "-colorinterp", "red,green,blue,alpha"
    ];
    for m in meta { args.push( "-mo"); args.push( m.as_str()); }

    tile_index_file( gti_path, tile_names, &args)?;
    Ok(())
}

/// is `fname` a temporary file of a tile import (download, conversion or atomic write)
fn is_temp_file (fname: &str)->bool {
    fname.ends_with(".src.tif") || fname.ends_with(".tmp.tif") || fname.ends_with(".tif.tmp") || fname.ends_with(".vrt")
}

/// the sorted paths of all imported tiles in `dir`
pub fn get_tile_paths (dir: &Path)->Result<Vec<PathBuf>> {
    let mut tiles: Vec<PathBuf> = fs::read_dir( dir)?
        .filter_map( |e| e.ok().map( |e| e.path()))
        .filter( |p| p.is_file() && p.file_name().and_then( |n| n.to_str())
                     .map( |n| n.ends_with(".tif") && !is_temp_file( n) && !is_mosaic_file( n)).unwrap_or(false))
        .collect();
    tiles.sort();
    Ok(tiles)
}

/// remove temporary files of aborted tile imports from mosaic dir `dir`. Only call this if no import into `dir` is
/// running. Returns the number of removed files
pub fn remove_temp_files (dir: &Path)->usize {
    let mut n = 0;
    if let Ok(rd) = fs::read_dir( dir) {
        for e in rd.filter_map( |e| e.ok()) {
            let is_temp = e.file_name().to_str().map( is_temp_file).unwrap_or(false);
            if is_temp && e.path().is_file() && fs::remove_file( e.path()).is_ok() { n += 1 }
        }
    }
    n
}
