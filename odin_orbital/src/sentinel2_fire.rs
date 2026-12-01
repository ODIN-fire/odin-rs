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

//! active fire (hotspot) detection for Sentinel-2 Level-1C tiles (TOA reflectance of B4, B8A, B11 and B12 at 20m).
//!
//! We use two algorithms, selected per pixel by the RESOLVE biome ([`crate::biome`]):
//!
//! - **AFD-S2** (Hu, Ban & Nascetti 2021, <https://doi.org/10.1016/j.jag.2021.102347>) for the biomes it was
//!   calibrated for (tropical moist/dry broadleaf forests, tropical grasslands, Mediterranean, temperate conifer and
//!   boreal forests). Criterion C1 `ρ0.66 <= a·ρ2.20 + b` with biome specific coefficients, plus C2/C3 for some biomes
//! - **Schroeder et al. 2016** (Landsat-8 OLI, <https://doi.org/10.1016/j.rse.2016.08.032>) with OLI bands mapped to
//!   B8A (ρ5), B11 (ρ6) and B12 (ρ7) for all other biomes: unambiguous fires (test 1), and candidates (test 3) that
//!   pass the contextual tests (4-6) in a 61x61 pixel background window
//!
//! Adaptations:
//! - AFD-S2 applies `ρ2.20 >= 1.4·ρ1.61` (a stricter version of the paper's C2 for tropical moist forests) to all
//!   biomes. Without it bright bare soil and sand, and urban/industrial surfaces (roofs, concrete) produce large
//!   numbers of false alarms (thousands of pixels around Houston for biome 7). Background surfaces have ρ2.20/ρ1.61
//!   ratios of ~0.5-1.3, fires at 20m resolution mostly > 2 (see [`MIN_AFD_SWIR_RATIO`])
//! - candidates with lost or degraded data in B04, B8A or B11 (filled with radiometric zero) are rejected
//!   (see [`MIN_VALID_REFLECTANCE`])
//! - the OLI DN folding test (2) is not used since MSI saturates instead of folding (saturated B12 pixels pass test 1)
//! - the water mask (tests 7-9) only uses the `ρ4 > ρ5 > ρ6 > ρ7` part of test 7 since we don't read the blue/coastal
//!   bands - it is only used to exclude background pixels from contextual statistics
//! - the multi-temporal tests are not (yet) implemented
//! - Schroeder unambiguous fires (test 1) are reported in all biomes (as high confidence)
//!
//! To minimize download volume we use a three stage approach, each stage only applying necessary conditions of the
//! respective algorithm (i.e. it does not lose sensitivity):
//! 1. the full B12 band is screened with a biome specific threshold
//! 2. B11 and B8A based tests (Schroeder 1, 3 and 6, AFD-S2 C2/C3 and ρ2.20 >= 1.4·ρ1.61) for the remaining candidates
//! 3. B04 based tests (AFD-S2 C1, Schroeder contextual tests with water mask) for the remaining candidates
//!
//! Stages 2 and 3 only read the (JPEG2000 aligned) blocks with candidate pixels plus neighbor blocks for contextual
//! tests. If too many blocks are needed the whole band files are downloaded instead (which is much faster than reading
//! most of a file through range requests). Since B04 (10m) is the largest file this mostly avoids reading it.

use std::{collections::{BTreeSet, HashMap, HashSet}, fs, path::{Path, PathBuf}, sync::{Arc, Mutex}};
use chrono::NaiveDate;
use reqwest::Client;
use serde::{Serialize, Deserialize};
use odin_gdal::gdal::spatial_ref::{AxisMappingStrategy, CoordTransform, SpatialRef};
use odin_common::{angle::{Angle180, Latitude, Longitude}, cartesian3::Cartesian3, cartographic::Cartographic};
use uom::si::{f64::Length, length::meter};
use crate::{
    Hotspot, HotspotConfidence, Overpass,
    biome::{biome, BiomeMap},
    errors::{Result, OdinOrbitalError, op_failed},
    sentinel2_l1c::{band, read_band, read_blocks, BandData, L1cSource, L1cTile, MemBand, NODATA_DN},
};

/// resolution (m) of the detection grid (the native resolution of B8A, B11 and B12)
pub const FIRE_RES_M: f64 = 20.0;

/// block size in 20m pixels (the JPEG2000 block size of the 20m bands, 10m bands have 1024 blocks)
pub const BLOCK_SIZE: usize = 512;

/// half size of the Schroeder contextual window (61x61)
pub const CONTEXT_RADIUS: usize = 30;

/// min number of valid background pixels for contextual tests
const MIN_BACKGROUND_PIXELS: usize = 10;

/// B12 screening threshold for Schroeder biomes (test 3 requires ρ7 - ρ5 > 0.17, i.e. ρ7 > 0.17)
pub const SCHROEDER_SCREEN_FLOOR: f32 = 0.17;

/// step (pixels) of the coarse grid we use to look up biomes for tile pixels (640m)
const BIOME_STEP: usize = 32;

#[derive(Debug,Clone,Copy,PartialEq,Eq,Serialize,Deserialize)]
pub enum FireAlgorithm { AfdS2, Schroeder }

/// minimum ρ12/ρ11 ratio for AFD-S2 detections in all biomes. Measured on CONUS/Canada overpasses (Nov 2026): known
/// rooftop/urban/industrial false alarms (SoCal, Mojave, Houston) have ratios of 1.0-1.4 (65-77%), whereas confirmed
/// fires/flares (Sierra Nevada, Alberta) are mostly > 2. Schroeder's candidate test (6) uses 1.6
pub const MIN_AFD_SWIR_RATIO: f32 = 1.4;

/// AFD-S2 criteria for a biome (Hu et al. 2021, Table 3)
#[derive(Debug,Clone,Copy)]
pub struct AfdS2Criteria {
    pub a: f32,               // C1: ρ4 <= a·ρ12 + b
    pub b: f32,
    pub c2_min_b12: Option<f32>,              // C2: ρ12 >= x
    pub c3_min_b11_or_b12: Option<(f32,f32)>, // C3: ρ11 >= x OR ρ12 >= y
}

impl AfdS2Criteria {
    const fn c1 (a: f32, b: f32)->Self { AfdS2Criteria { a, b, c2_min_b12: None, c3_min_b11_or_b12: None } }

    /// the B12 threshold below which no pixel can pass (C1 with ρ4 >= 0, plus C2 if it has a B12 threshold)
    pub fn screen_floor (&self)->f32 {
        let f = -self.b / self.a;
        match self.c2_min_b12 { Some(m) => f.max(m), None => f }
    }

    pub fn test (&self, r4: f32, r11: f32, r12: f32)->bool {
        if !(r12 >= MIN_AFD_SWIR_RATIO * r11) { return false } // see module doc (stricter version of the paper's C2 for tropical moist forests)
        if !(r4 <= self.a * r12 + self.b) { return false }
        if let Some(m) = self.c2_min_b12 { if !(r12 >= m) { return false } }
        if let Some((m11,m12)) = self.c3_min_b11_or_b12 { if !(r11 >= m11 || r12 >= m12) { return false } }
        true
    }
}

/// the AFD-S2 criteria for a RESOLVE biome, None if AFD-S2 was not calibrated for it
pub fn afd_s2_criteria (b: u8)->Option<AfdS2Criteria> {
    match b {
        biome::TROPICAL_MOIST_BROADLEAF_FORESTS => Some( AfdS2Criteria::c1( 1.045, -0.071)),
        biome::TROPICAL_DRY_BROADLEAF_FORESTS => Some( AfdS2Criteria::c1( 0.681, -0.052)),
        biome::TROPICAL_GRASSLANDS_SAVANNAS_SHRUBLANDS => Some( AfdS2Criteria::c1( 0.677, -0.052)),
        biome::MEDITERRANEAN_FORESTS_WOODLANDS_SCRUB => Some( AfdS2Criteria { c2_min_b12: Some(0.355), c3_min_b11_or_b12: Some((0.475, 1.0)), ..AfdS2Criteria::c1( 0.743, -0.068) }),
        biome::TEMPERATE_CONIFER_FORESTS => Some( AfdS2Criteria::c1( 0.504, -0.198)),
        biome::BOREAL_FORESTS_TAIGA => Some( AfdS2Criteria::c1( 0.727, -0.11)),
        _ => None
    }
}

/// B12 screening threshold for a biome
pub fn screen_floor (b: u8)->f32 {
    afd_s2_criteria( b).map( |c| c.screen_floor()).unwrap_or( SCHROEDER_SCREEN_FLOOR)
}

/// Schroeder test (1) - unambiguous fire
#[inline] pub fn schroeder_unambiguous (r5: f32, r7: f32)->bool {
    r7 / r5.max(1e-4) > 2.5 && r7 - r5 > 0.3 && r7 > 0.5
}

/// Schroeder test (3) - candidate fire
#[inline] pub fn schroeder_candidate (r5: f32, r7: f32)->bool {
    r7 / r5.max(1e-4) > 1.8 && r7 - r5 > 0.17
}

/// minimum TOA reflectance of valid B04, B8A and B11 values of candidate pixels (ρ12 above the screening floor, i.e.
/// land or clouds). L1C fills lost or degraded instrument packets with radiometric zero (DN ~1000 for baselines >= 04.00,
/// i.e. not with the nodata value 0), which would pass the AFD-S2 C1 test (low ρ4) or the Schroeder ratio tests (low ρ8A,
/// ρ11) for any bright cloud. Measured fill values are DN 950-1100 (ρ ≤ 0.011) with JPEG2000 ringing up to ρ ~0.03 at
/// block boundaries, whereas atmospheric path radiance alone keeps real red TOA reflectances above ~0.02
pub const MIN_VALID_REFLECTANCE: f32 = 0.02;

/// is this a missing (NaN), lost or degraded (radiometric zero) B04, B8A or B11 reflectance value
#[inline] pub fn is_lost (r: f32)->bool { !(r >= MIN_VALID_REFLECTANCE) }

/// is there lost data (but not nodata/unread NaN) in the 3x3 neighborhood of (x,y). Since bands are acquired at different
/// times, lost packet areas of different bands do not align and the boundary pixels of one band are often corrupted
fn near_lost (r: &SparseRefl, x: usize, y: usize)->bool {
    for yy in y.saturating_sub(1)..=(y+1).min( r.h-1) {
        for xx in x.saturating_sub(1)..=(x+1).min( r.w-1) {
            if r.at( xx, yy) < MIN_VALID_REFLECTANCE { return true } // NaN compares false
        }
    }
    false
}

/// reduced Schroeder water test (7) without the coastal band term
#[inline] pub fn is_water (r4: f32, r5: f32, r6: f32, r7: f32)->bool {
    r4 > r5 && r5 > r6 && r6 > r7
}

/// a detected fire pixel of a tile
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct FirePixel {
    pub x: usize, pub y: usize,   // 20m pixel coordinates within the tile
    pub lon: f64, pub lat: f64,   // pixel center
    pub corners: [(f64,f64);4],   // lon,lat of pixel corners (ul,ur,lr,ll)
    pub conf: HotspotConfidence,
    pub algorithm: FireAlgorithm,
    pub biome: u8,
    pub r4: f32, pub r8a: f32, pub r11: f32, pub r12: f32,
    #[serde(default)]
    pub persistent: bool,         // detected at the same location on a previous date (see FireHistory)
}

/// screening and download statistics of a tile
#[derive(Debug,Clone,Default,Serialize,Deserialize)]
pub struct ScreenStats {
    pub n_valid: usize,             // valid (data) 20m pixels
    pub n_candidates: usize,        // pixels passing B12 screening
    pub n_cloud_rejected: usize,    // pixels passing B12 screening that are in opaque clouds (if cloud mask is used)
    pub n_lost_rejected: usize,     // candidates with lost/degraded (radiometric zero) B04, B8A or B11 data
    pub n_blocks: usize,            // number of blocks with valid data
    pub n_needed_blocks: usize,     // blocks we need from the other bands (candidates plus context neighbors)
    pub n_b4_blocks: usize,         // blocks we need from B04 (remaining candidates after B11/B8A tests)
    pub full_read: bool,            // did we download the whole B11 and B8A band files
    pub full_read_b4: bool,         // did we download the whole B04 band file
    pub downloaded: usize,          // bytes of whole band file downloads (block reads are not included)
    pub biomes: Vec<(u8,usize)>,    // biome histogram of valid pixels (coarse grid)
}

pub struct TileFires {
    pub fires: Vec<FirePixel>,
    pub stats: ScreenStats,
}

#[derive(Debug,Clone)]
pub struct DetectionOptions {
    /// if more than this fraction of data blocks is needed we download whole band files
    pub full_read_fraction: f64,
    /// don't consider pixels that are classified as opaque clouds by the ESA L1C cloud mask (`qi/CLASSI_B00`, 60m).
    /// This avoids reading B11/B8A for cloudy tiles but can miss fires below smoke that is classified as cloud
    pub use_cloud_mask: bool,
}

impl Default for DetectionOptions {
    fn default ()->Self { DetectionOptions { full_read_fraction: 0.25, use_cloud_mask: false } }
}

/// result of the B12 screening stage
struct Screen {
    b12: BandData,
    srs_wkt: String,
    ncx: usize,
    cell_biome: Vec<u8>,
    candidates: Vec<(usize,usize)>,
    needed: BTreeSet<(usize,usize)>,
    stats: ScreenStats,
}

impl Screen {
    fn biome_of (&self, x: usize, y: usize)->u8 { self.cell_biome[ (y / BIOME_STEP) * self.ncx + x / BIOME_STEP] }
}

/// sparse reflectance data of a band on the 20m grid, consisting of BLOCK_SIZE blocks
struct SparseRefl {
    blocks: HashMap<(usize,usize),Vec<f32>>,
    w: usize, h: usize,
}

impl SparseRefl {
    fn new (tile: &L1cTile, raw: HashMap<(usize,usize),Vec<u16>>, w: usize, h: usize)->Self {
        let refl = tile.reflectance_fn();
        let blocks = raw.into_iter().map( |(k,v)| (k, v.into_iter().map( |dn| refl( dn).unwrap_or( f32::NAN)).collect())).collect();
        SparseRefl { blocks, w, h }
    }

    fn from_band (tile: &L1cTile, bd: &BandData)->Self {
        let mut raw: HashMap<(usize,usize),Vec<u16>> = HashMap::new();
        for by in 0..bd.height.div_ceil( BLOCK_SIZE) {
            for bx in 0..bd.width.div_ceil( BLOCK_SIZE) {
                let (x0, y0) = (bx * BLOCK_SIZE, by * BLOCK_SIZE);
                let (bw, bh) = (BLOCK_SIZE.min( bd.width - x0), BLOCK_SIZE.min( bd.height - y0));
                let mut v = Vec::with_capacity( bw * bh);
                for y in y0..y0+bh { v.extend_from_slice( &bd.data[ y * bd.width + x0 .. y * bd.width + x0 + bw]) }
                raw.insert( (bx,by), v);
            }
        }
        Self::new( tile, raw, bd.width, bd.height)
    }

    /// reflectance at 20m pixel (x,y), NaN if nodata or block not loaded
    #[inline] fn at (&self, x: usize, y: usize)->f32 {
        let (bx, by) = (x / BLOCK_SIZE, y / BLOCK_SIZE);
        match self.blocks.get( &(bx,by)) {
            Some(v) => {
                let bw = BLOCK_SIZE.min( self.w - bx * BLOCK_SIZE);
                v[ (y - by * BLOCK_SIZE) * bw + (x - bx * BLOCK_SIZE)]
            }
            None => f32::NAN
        }
    }
}

/// detect fires in a L1C tile
pub async fn detect_tile_fires (client: &Client, source: &Arc<dyn L1cSource>, tile: &L1cTile, biomes: &BiomeMap, opts: &DetectionOptions)->Result<TileFires> {
    let mut downloaded = 0usize;

    //--- stage 1: download and screen B12
    let b12_data = source.download_band( client, tile, band::B12).await?;
    downloaded += b12_data.len();
    let cloud_data = if opts.use_cloud_mask {
        match source.download_band( client, tile, band::CLOUD_MASK).await {
            Ok(data) => { downloaded += data.len(); Some(data) }
            Err(_) => None // older processing baselines don't have it
        }
    } else { None };
    let screen = {
        let (tile, biomes) = (tile.clone(), biomes.clone());
        tokio::task::spawn_blocking( move || screen_b12( &tile, b12_data, cloud_data, &biomes)).await.map_err( |e| op_failed!("{e}"))??
    };
    if screen.candidates.is_empty() {
        let mut stats = screen.stats;
        stats.downloaded = downloaded;
        return Ok( TileFires { fires: Vec::new(), stats })
    }

    //--- stage 2: B11 and B8A based tests (no B04 required)
    let n_blocks = screen.stats.n_blocks;
    let (paths, mems, full_read) = get_band_paths( client, source, tile, &[band::B11, band::B8A], screen.needed.len(), n_blocks, opts, &mut downloaded).await?;
    let stage2 = {
        let tile = tile.clone();
        tokio::task::spawn_blocking( move || prefilter( &tile, screen, &paths[0], &paths[1])).await.map_err( |e| op_failed!("{e}"))??
    };
    drop( mems);

    //--- stage 3: B04 based tests for the remaining candidates
    let (p4, mem4, full_read_b4) = if stage2.pending.is_empty() {
        (None, Vec::new(), false)
    } else {
        let (paths, mems, full) = get_band_paths( client, source, tile, &[band::B04], stage2.needed4.len(), n_blocks, opts, &mut downloaded).await?;
        (paths.into_iter().next(), mems, full)
    };
    let mut tf = {
        let tile = tile.clone();
        tokio::task::spawn_blocking( move || finish( &tile, stage2, p4.as_deref())).await.map_err( |e| op_failed!("{e}"))??
    };
    drop( mem4);

    tf.stats.full_read = full_read;
    tf.stats.full_read_b4 = full_read_b4;
    tf.stats.downloaded = downloaded;
    Ok(tf)
}

/// the GDAL paths of `bands`. If more than `full_read_fraction` of the data blocks are needed the whole band files
/// are downloaded into /vsimem/ (returned MemBands have to be kept alive until the paths are not used anymore)
async fn get_band_paths (client: &Client, source: &Arc<dyn L1cSource>, tile: &L1cTile, bands: &[&str], n_needed: usize, n_blocks: usize,
                         opts: &DetectionOptions, downloaded: &mut usize)->Result<(Vec<String>,Vec<MemBand>,bool)> {
    if n_needed as f64 > opts.full_read_fraction * n_blocks as f64 {
        let data = futures::future::try_join_all( bands.iter().map( |b| source.download_band( client, tile, b))).await?;
        let mut mems = Vec::with_capacity( bands.len());
        for (b, d) in bands.iter().zip( data.into_iter()) {
            *downloaded += d.len();
            mems.push( MemBand::new( tile, b, d)?);
        }
        Ok( (mems.iter().map( |m| m.path.clone()).collect(), mems, true))
    } else {
        Ok( (bands.iter().map( |b| source.band_path( tile, b)).collect(), Vec::new(), false))
    }
}

/// screen the B12 band for pixels that can pass the detection tests of their biome
fn screen_b12 (tile: &L1cTile, b12_data: Vec<u8>, cloud_data: Option<Vec<u8>>, biomes: &BiomeMap)->Result<Screen> {
    let mem = MemBand::new( tile, band::B12, b12_data)?;
    let b12 = read_band( &mem.path, None, None)?;
    drop( mem);
    let clouds = match cloud_data { // band 1 of the mask is opaque clouds
        Some(data) => { let mem = MemBand::new( tile, band::CLOUD_MASK, data)?; Some( read_band( &mem.path, None, None)?) }
        None => None
    };
    let is_cloud = |x: usize, y: usize| clouds.as_ref().map( |c| {
        let (cx, cy) = (x * c.width / b12.width, y * c.height / b12.height);
        cx < c.width && cy < c.height && c.get( cx, cy) != 0
    }).unwrap_or( false);
    let (w, h) = (b12.width, b12.height);
    let srs_wkt = b12.srs_wkt.clone();
    let ct = utm_to_geo( &srs_wkt)?;

    // biome lookup on a coarse grid
    let (ncx, ncy) = (w.div_ceil( BIOME_STEP), h.div_ceil( BIOME_STEP));
    let mut xs: Vec<f64> = Vec::with_capacity( ncx * ncy);
    let mut ys: Vec<f64> = Vec::with_capacity( ncx * ncy);
    for cy in 0..ncy {
        for cx in 0..ncx {
            let (ux, uy) = b12.pixel_center( (cx * BIOME_STEP + BIOME_STEP/2).min(w-1), (cy * BIOME_STEP + BIOME_STEP/2).min(h-1));
            xs.push( ux); ys.push( uy);
        }
    }
    ct.transform_coords( &mut xs, &mut ys, &mut [])?;
    let bbox = [ xs.iter().cloned().fold( f64::MAX, f64::min) - 0.1, ys.iter().cloned().fold( f64::MAX, f64::min) - 0.1,
                 xs.iter().cloned().fold( f64::MIN, f64::max) + 0.1, ys.iter().cloned().fold( f64::MIN, f64::max) + 0.1 ];
    let grid = biomes.grid( bbox)?;
    let cell_biome: Vec<u8> = xs.iter().zip( ys.iter()).map( |(lon,lat)| grid.get_nearby( *lon, *lat, 3)).collect();
    let cell_floor: Vec<f32> = cell_biome.iter().map( |b| screen_floor( *b)).collect();

    let mut stats = ScreenStats::default();
    let mut candidates: Vec<(usize,usize)> = Vec::new();
    let mut data_blocks = vec![false; w.div_ceil( BLOCK_SIZE) * h.div_ceil( BLOCK_SIZE)];
    let mut needed: BTreeSet<(usize,usize)> = BTreeSet::new();
    let mut biome_counts = [0usize; 256];
    let (nbx, nby) = (w.div_ceil( BLOCK_SIZE), h.div_ceil( BLOCK_SIZE));
    let refl = tile.reflectance_fn();

    for y in 0..h {
        for x in 0..w {
            let dn = b12.get( x, y);
            if dn == NODATA_DN { continue }
            stats.n_valid += 1;
            data_blocks[ (y / BLOCK_SIZE) * nbx + x / BLOCK_SIZE] = true;
            let ci = (y / BIOME_STEP) * ncx + x / BIOME_STEP;
            if x % BIOME_STEP == 0 && y % BIOME_STEP == 0 { biome_counts[ cell_biome[ci] as usize] += 1 }

            let r12 = refl( dn).unwrap_or( 0.0);
            if r12 >= cell_floor[ci] {
                if is_cloud( x, y) { stats.n_cloud_rejected += 1; continue }
                candidates.push( (x, y));
                if afd_s2_criteria( cell_biome[ci]).is_some() { // no contextual tests, we only need the pixel itself
                    needed.insert( (x / BLOCK_SIZE, y / BLOCK_SIZE));
                } else { // Schroeder contextual tests need the 61x61 neighborhood
                    let (bx0, by0) = (x.saturating_sub( CONTEXT_RADIUS) / BLOCK_SIZE, y.saturating_sub( CONTEXT_RADIUS) / BLOCK_SIZE);
                    let (bx1, by1) = (((x + CONTEXT_RADIUS) / BLOCK_SIZE).min( nbx-1), ((y + CONTEXT_RADIUS) / BLOCK_SIZE).min( nby-1));
                    for by in by0..=by1 { for bx in bx0..=bx1 { needed.insert( (bx,by)); } }
                }
            }
        }
    }
    stats.n_candidates = candidates.len();
    stats.n_blocks = data_blocks.iter().filter( |b| **b).count();
    stats.n_needed_blocks = needed.len();
    stats.biomes = biome_counts.iter().enumerate().filter( |(_,n)| **n > 0).map( |(b,n)| (b as u8, *n)).collect();

    Ok( Screen { b12, srs_wkt, ncx, cell_biome, candidates, needed, stats })
}

fn utm_to_geo (srs_wkt: &str)->Result<CoordTransform> {
    let mut utm_srs = SpatialRef::from_wkt( srs_wkt)?;
    utm_srs.set_axis_mapping_strategy( AxisMappingStrategy::TraditionalGisOrder);
    let mut geo_srs = SpatialRef::from_epsg( 4326)?;
    geo_srs.set_axis_mapping_strategy( AxisMappingStrategy::TraditionalGisOrder);
    Ok( CoordTransform::new( &utm_srs, &geo_srs)?)
}

/// result of stage 2
struct Stage2 {
    screen: Screen,
    r11: SparseRefl,
    r8a: SparseRefl,
    r12: SparseRefl,
    fires: Vec<FirePixel>,                  // detected without B04 (Schroeder unambiguous)
    pending: Vec<(usize,usize)>,            // candidates that need B04 tests
    needed4: BTreeSet<(usize,usize)>,       // blocks of B04 we need for pending candidates
}

/// apply the B04 independent tests to the screened candidates. Paths are the GDAL paths of B11 and B8A
fn prefilter (tile: &L1cTile, screen: Screen, p11: &str, p8a: &str)->Result<Stage2> {
    let (w, h) = (screen.b12.width, screen.b12.height);
    let r12 = SparseRefl::from_band( tile, &screen.b12);
    let r11 = SparseRefl::new( tile, read_blocks( p11, &screen.needed, BLOCK_SIZE, 1)?, w, h);
    let r8a = SparseRefl::new( tile, read_blocks( p8a, &screen.needed, BLOCK_SIZE, 1)?, w, h);
    let (nbx, nby) = (w.div_ceil( BLOCK_SIZE), h.div_ceil( BLOCK_SIZE));

    let mut fires = Vec::new();
    let mut pending = Vec::new();
    let mut needed4 = BTreeSet::new();
    let mut n_lost = 0;

    for &(x, y) in &screen.candidates {
        let (v5, v6, v7) = (r8a.at(x,y), r11.at(x,y), r12.at(x,y));
        if v7.is_nan() || v5.is_nan() || v6.is_nan() { continue } // nodata
        if is_lost( v5) || is_lost( v6) || near_lost( &r8a, x, y) || near_lost( &r11, x, y) { n_lost += 1; continue }
        let b = screen.biome_of( x, y);

        if schroeder_unambiguous( v5, v7) {
            fires.push( fire_pixel( x, y, HotspotConfidence::High, FireAlgorithm::Schroeder, b, f32::NAN, v5, v6, v7));
        } else if let Some(c) = afd_s2_criteria( b) {
            if c.test( 0.0, v6, v7) { // C1 with ρ4 = 0 is implied by the screen floor, this checks the other criteria
                pending.push( (x,y));
                needed4.insert( (x / BLOCK_SIZE, y / BLOCK_SIZE));
            }
        } else if schroeder_candidate( v5, v7) && v7 / v6.max(1e-4) > 1.6 { // tests 3 and 6
            pending.push( (x,y));
            let (bx0, by0) = (x.saturating_sub( CONTEXT_RADIUS) / BLOCK_SIZE, y.saturating_sub( CONTEXT_RADIUS) / BLOCK_SIZE);
            let (bx1, by1) = (((x + CONTEXT_RADIUS) / BLOCK_SIZE).min( nbx-1), ((y + CONTEXT_RADIUS) / BLOCK_SIZE).min( nby-1));
            for by in by0..=by1 { for bx in bx0..=bx1 { needed4.insert( (bx,by)); } }
        }
    }

    let mut screen = screen;
    screen.stats.n_lost_rejected = n_lost;
    Ok( Stage2 { screen, r11, r8a, r12, fires, pending, needed4 })
}

fn fire_pixel (x: usize, y: usize, conf: HotspotConfidence, algorithm: FireAlgorithm, biome: u8, r4: f32, r8a: f32, r11: f32, r12: f32)->FirePixel {
    FirePixel { x, y, lon: 0.0, lat: 0.0, corners: [(0.0,0.0);4], conf, algorithm, biome, r4, r8a, r11, r12, persistent: false }
}

/// apply the B04 dependent tests to the pending candidates of stage 2 and compute geographic fire pixel coordinates
fn finish (tile: &L1cTile, stage2: Stage2, p4: Option<&str>)->Result<TileFires> {
    let Stage2 { screen, r11, r8a, r12, mut fires, pending, needed4 } = stage2;
    let (w, h) = (screen.b12.width, screen.b12.height);
    let mut stats = screen.stats.clone();
    stats.n_b4_blocks = needed4.len();

    if let Some(p4) = p4 {
        let r4 = SparseRefl::new( tile, read_blocks( p4, &needed4, BLOCK_SIZE, 2)?, w, h);
        for &(x, y) in &pending {
            let (v4, v5, v6, v7) = (r4.at(x,y), r8a.at(x,y), r11.at(x,y), r12.at(x,y));
            if v4.is_nan() { continue }
            if is_lost( v4) || near_lost( &r4, x, y) { stats.n_lost_rejected += 1; continue }
            let b = screen.biome_of( x, y);
            let detected = match afd_s2_criteria( b) {
                Some(c) => c.test( v4, v6, v7).then_some( FireAlgorithm::AfdS2),
                None => passes_context( x, y, v5, v6, v7, &r4, &r8a, &r11, &r12).then_some( FireAlgorithm::Schroeder)
            };
            if let Some(algorithm) = detected {
                fires.push( fire_pixel( x, y, HotspotConfidence::Medium, algorithm, b, v4, v5, v6, v7));
            }
        }
    }

    // geographic coordinates of fire pixels
    if !fires.is_empty() {
        let ct = utm_to_geo( &screen.srs_wkt)?;
        let gt = &screen.b12.geo_transform;
        let utm = |px: f64, py: f64| (gt[0] + px * gt[1] + py * gt[2], gt[3] + px * gt[4] + py * gt[5]);
        let mut xs: Vec<f64> = Vec::with_capacity( fires.len() * 5);
        let mut ys: Vec<f64> = Vec::with_capacity( fires.len() * 5);
        for f in &fires {
            let (px, py) = (f.x as f64, f.y as f64);
            for (dx,dy) in [(0.5,0.5), (0.0,0.0), (1.0,0.0), (1.0,1.0), (0.0,1.0)] {
                let (ux,uy) = utm( px+dx, py+dy); xs.push(ux); ys.push(uy);
            }
        }
        ct.transform_coords( &mut xs, &mut ys, &mut [])?;
        for (i,f) in fires.iter_mut().enumerate() {
            let j = i * 5;
            f.lon = xs[j]; f.lat = ys[j];
            for k in 0..4 { f.corners[k] = (xs[j+1+k], ys[j+1+k]) }
        }
    }

    Ok( TileFires { fires, stats })
}

/// Schroeder contextual tests (4-6) for candidate pixel (x,y)
fn passes_context (x: usize, y: usize, r5: f32, r6: f32, r7: f32, r4: &SparseRefl, r8a: &SparseRefl, r11: &SparseRefl, r12: &SparseRefl)->bool {
    if !(r7 / r6.max(1e-4) > 1.6) { return false } // test 6, cheapest first
    let r75 = r7 / r5.max(1e-4);

    let (cx0, cy0) = (x.saturating_sub( CONTEXT_RADIUS), y.saturating_sub( CONTEXT_RADIUS));
    let (cx1, cy1) = ((x + CONTEXT_RADIUS + 1).min( r12.w), (y + CONTEXT_RADIUS + 1).min( r12.h));

    let (mut n, mut s_r, mut ss_r, mut s_7, mut ss_7) = (0usize, 0f64, 0f64, 0f64, 0f64);
    for yy in cy0..cy1 {
        for xx in cx0..cx1 {
            if xx == x && yy == y { continue }
            let (b4, b5, b6, b7) = (r4.at(xx,yy), r8a.at(xx,yy), r11.at(xx,yy), r12.at(xx,yy));
            if !(b7 > 0.0) || is_lost( b4) || is_lost( b5) || b6.is_nan() { continue } // nodata or lost data
            if is_water( b4, b5, b6, b7) || schroeder_unambiguous( b5, b7) { continue }
            let r = (b7 / b5.max(1e-4)) as f64;
            n += 1; s_r += r; ss_r += r*r; s_7 += b7 as f64; ss_7 += (b7 as f64) * (b7 as f64);
        }
    }
    if n < MIN_BACKGROUND_PIXELS { return false }
    let nf = n as f64;
    let (m_r, m_7) = (s_r / nf, s_7 / nf);
    let sd_r = (ss_r / nf - m_r * m_r).max(0.0).sqrt();
    let sd_7 = (ss_7 / nf - m_7 * m_7).max(0.0).sqrt();

    (r75 as f64) > m_r + (3.0 * sd_r).max(0.8)    // test 4
    && (r7 as f64) > m_7 + (3.0 * sd_7).max(0.08) // test 5
}

/// convert a fire pixel into a generic [`Hotspot`] of the given overpass
pub fn fire_to_hotspot (fp: &FirePixel, tile: &L1cTile, overpass: &Overpass)->Hotspot {
    let geo = Cartographic::from_degrees( fp.lon, fp.lat, 0.0);
    let pos = Cartesian3::from( &geo);
    let area = fp.corners.map( |(lon,lat)| Cartesian3::from( &Cartographic::from_degrees( lon, lat, 0.0)));

    let gp = overpass.closest_track_point( &pos);
    let geo_gp = Cartographic::from( gp);
    let alpha = geo.bearing_to( &geo_gp);

    Hotspot {
        pos, lon: Longitude::from_degrees( fp.lon), lat: Latitude::from_degrees( fp.lat), area,
        scan: Length::new::<meter>( FIRE_RES_M), track: Length::new::<meter>( FIRE_RES_M),
        rot: Angle180::from_radians( alpha), dist: Length::new::<meter>( geo_gp.distance_to( &geo)),
        date: tile.timestamp, conf: Some( fp.conf), temp: None, frp: None, cluster: None
    }
}

/// the biome specific algorithm and B12 screening threshold (for documentation/diagnostics)
pub fn screening_table ()->Vec<(u8, FireAlgorithm, f32)> {
    (1..=14u8).map( |b| (b, if afd_s2_criteria(b).is_some() { FireAlgorithm::AfdS2 } else { FireAlgorithm::Schroeder }, screen_floor(b))).collect()
}

//--- multi-temporal analysis

/// max age (days) of previous detections for the persistence test (Schroeder et al. 2016)
pub const PERSISTENCE_DAYS: i64 = 176;

#[derive(Debug,Default,Serialize,Deserialize)]
struct TileHistory {
    pixels: Vec<(u16,u16,NaiveDate)>, // 20m pixel coordinates within the tile and detection date
}

/// history of detected fire pixels per MGRS tile (one JSON file per tile), which is used to flag persistent heat
/// sources (multi-temporal test of Schroeder et al. 2016): a detection that coincides (±1 pixel) with a detection of
/// an earlier date within [`PERSISTENCE_DAYS`] is marked as persistent and gets low confidence. Typical persistent
/// sources are gas flares, industrial sites, hot/reflective rooftops and solar farms. Pixel coordinates are stable
/// since tiles of different overpasses use the same UTM grid
pub struct FireHistory {
    dir: PathBuf,
    lock: Mutex<()>,
}

impl FireHistory {
    pub fn new (dir: impl AsRef<Path>)->Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all( &dir)?;
        Ok( FireHistory { dir, lock: Mutex::new(()) })
    }

    /// the default history dir (`ODIN_ROOT/data/odin_orbital/s2_fire_history`) - this is not cache data since we need
    /// up to 176 days of history
    pub fn default_dir ()->PathBuf { odin_build::pkg_data_dir!().join("s2_fire_history") }

    fn path (&self, tile_id: &str)->PathBuf { self.dir.join( format!("{tile_id}.json")) }

    /// flag the `fires` of `tile` that are persistent and add them to the history. Returns the number of persistent fires
    pub fn update (&self, tile: &L1cTile, fires: &mut [FirePixel])->Result<usize> {
        let _guard = self.lock.lock().unwrap();
        let path = self.path( &tile.tile_id);
        let mut hist: TileHistory = match fs::read( &path) {
            Ok(data) => serde_json::from_slice( &data).unwrap_or_default(),
            Err(_) => TileHistory::default()
        };
        let date = tile.date;
        hist.pixels.retain( |(_,_,d)| (date - *d).num_days() <= PERSISTENCE_DAYS);

        let previous: HashSet<(u16,u16)> = hist.pixels.iter().filter( |(_,_,d)| *d < date).map( |(x,y,_)| (*x,*y)).collect();
        let mut n_persistent = 0;
        for f in fires.iter_mut() {
            let (x, y) = (f.x as i64, f.y as i64);
            let persistent = (-1..=1).any( |dy| (-1..=1).any( |dx| {
                let (xx, yy) = (x + dx, y + dy);
                xx >= 0 && yy >= 0 && previous.contains( &(xx as u16, yy as u16))
            }));
            if persistent {
                f.persistent = true;
                f.conf = HotspotConfidence::Low;
                n_persistent += 1;
            }
            if !hist.pixels.iter().any( |(px,py,d)| *px as usize == f.x && *py as usize == f.y && *d == date) {
                hist.pixels.push( (f.x as u16, f.y as u16, date));
            }
        }
        if !fires.is_empty() || path.is_file() {
            let tmp = path.with_extension("json.tmp");
            fs::write( &tmp, serde_json::to_vec( &hist).map_err( |e| op_failed!("{e}"))?)?;
            fs::rename( &tmp, &path)?;
        }
        Ok( n_persistent)
    }
}

/// remove fire pixels (of an overpass) whose centers are within 10m of an already accepted one (from overlapping tiles)
pub fn dedup_fires (fires: Vec<(L1cTile,FirePixel)>)->Vec<(L1cTile,FirePixel)> {
    let cell = 0.0005; // ~50m
    let mut grid: HashMap<(i64,i64),Vec<(f64,f64)>> = HashMap::new();
    let mut result = Vec::with_capacity( fires.len());
    for (t,f) in fires {
        let (cx, cy) = ((f.lon / cell).floor() as i64, (f.lat / cell).floor() as i64);
        let dlon = 10.0 / (111_320.0 * f.lat.to_radians().cos());
        let dlat = 10.0 / 111_320.0;
        let dup = (-1..=1).any( |dx| (-1..=1).any( |dy| grid.get( &(cx+dx,cy+dy))
            .map( |v| v.iter().any( |(lon,lat)| (lon - f.lon).abs() < dlon && (lat - f.lat).abs() < dlat)).unwrap_or(false)));
        if !dup {
            grid.entry( (cx,cy)).or_default().push( (f.lon, f.lat));
            result.push( (t,f));
        }
    }
    result
}

