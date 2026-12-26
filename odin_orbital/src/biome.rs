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

//! global biome map derived from the [RESOLVE Ecoregions 2017](https://ecoregions.appspot.com/) dataset
//! (Dinerstein et al. 2017, CC-BY 4.0), which is used to select biome specific detection parameters (e.g. for
//! Sentinel-2 active fire detection). The vector dataset is rasterized into a compressed global GeoTIFF with
//! [`BIOME_RES_DEG`] resolution whose (byte) values are the RESOLVE `BIOME_NUM` numbers (0: no biome/water)

use std::{path::{Path,PathBuf}, fs};
use odin_build::pkg_data_dir;
use odin_gdal::{Dataset, apps::rasterize};
use crate::errors::{Result, OdinOrbitalError, op_failed};

/// download URL of the RESOLVE Ecoregions 2017 shapefile (zip, ~150MB)
pub const RESOLVE_URL: &str = "https://storage.googleapis.com/teow2016/Ecoregions2017.zip";

/// file name of the rasterized biome map (in the odin_orbital data dir)
pub const BIOME_MAP_FILE: &str = "resolve_biomes.tif";

/// resolution of the biome map in degrees (~2km)
pub const BIOME_RES_DEG: f64 = 0.02;

/// RESOLVE BIOME_NUM values
pub mod biome {
    pub const NONE: u8 = 0;
    pub const TROPICAL_MOIST_BROADLEAF_FORESTS: u8 = 1;
    pub const TROPICAL_DRY_BROADLEAF_FORESTS: u8 = 2;
    pub const TROPICAL_CONIFEROUS_FORESTS: u8 = 3;
    pub const TEMPERATE_BROADLEAF_MIXED_FORESTS: u8 = 4;
    pub const TEMPERATE_CONIFER_FORESTS: u8 = 5;
    pub const BOREAL_FORESTS_TAIGA: u8 = 6;
    pub const TROPICAL_GRASSLANDS_SAVANNAS_SHRUBLANDS: u8 = 7;
    pub const TEMPERATE_GRASSLANDS_SAVANNAS_SHRUBLANDS: u8 = 8;
    pub const FLOODED_GRASSLANDS_SAVANNAS: u8 = 9;
    pub const MONTANE_GRASSLANDS_SHRUBLANDS: u8 = 10;
    pub const TUNDRA: u8 = 11;
    pub const MEDITERRANEAN_FORESTS_WOODLANDS_SCRUB: u8 = 12;
    pub const DESERTS_XERIC_SHRUBLANDS: u8 = 13;
    pub const MANGROVES: u8 = 14;
}

pub fn biome_name (biome: u8)->&'static str {
    match biome {
        1 => "Tropical & Subtropical Moist Broadleaf Forests",
        2 => "Tropical & Subtropical Dry Broadleaf Forests",
        3 => "Tropical & Subtropical Coniferous Forests",
        4 => "Temperate Broadleaf & Mixed Forests",
        5 => "Temperate Conifer Forests",
        6 => "Boreal Forests/Taiga",
        7 => "Tropical & Subtropical Grasslands, Savannas & Shrublands",
        8 => "Temperate Grasslands, Savannas & Shrublands",
        9 => "Flooded Grasslands & Savannas",
        10 => "Montane Grasslands & Shrublands",
        11 => "Tundra",
        12 => "Mediterranean Forests, Woodlands & Scrub",
        13 => "Deserts & Xeric Shrublands",
        14 => "Mangroves",
        _ => "none"
    }
}

pub fn default_biome_map_path ()->PathBuf { pkg_data_dir!().join( BIOME_MAP_FILE) }

/// rasterize the RESOLVE `zip_path` (Ecoregions2017.zip) into the biome map GeoTIFF `dst`. This takes a while
pub fn rasterize_resolve (zip_path: &Path, dst: &Path)->Result<()> {
    let src_path = format!("/vsizip/{}/Ecoregions2017.shp", zip_path.display());
    let src = Dataset::open( &src_path).map_err( |e| op_failed!("failed to open {src_path}: {e}"))?;
    let res = BIOME_RES_DEG.to_string();
    let tmp = dst.with_extension("tif.tmp");
    let ds = rasterize( &src, &tmp, &[
        "-of", "GTiff", "-a", "BIOME_NUM", "-te", "-180", "-90", "180", "90", "-tr", &res, &res,
        "-ot", "Byte", "-init", "0", "-a_nodata", "255", "-co", "COMPRESS=DEFLATE", "-co", "TILED=YES"
    ])?;
    drop(ds);
    fs::rename( &tmp, dst)?;
    Ok(())
}

/// the biome map. This only holds the path since we read windows on demand (the global map is >100MB uncompressed)
#[derive(Debug,Clone)]
pub struct BiomeMap {
    path: PathBuf,
}

impl BiomeMap {
    /// open the biome map in the odin_orbital data dir. Returns an error if it does not exist (use `get_biomes` to create it)
    pub fn new ()->Result<Self> { Self::from_path( default_biome_map_path()) }

    pub fn from_path (path: impl AsRef<Path>)->Result<Self> {
        let path = path.as_ref().to_path_buf();
        if !path.is_file() { return Err( op_failed!("biome map {} not found (run get_biomes to create it)", path.display())) }
        Ok( BiomeMap { path })
    }

    pub fn path (&self)->&Path { &self.path }

    /// read the biome grid for a geographic bbox \[west,south,east,north\] (degrees). Blocking call
    pub fn grid (&self, bbox: [f64;4])->Result<BiomeGrid> {
        let ds = Dataset::open( &self.path).map_err( |e| op_failed!("failed to open biome map {}: {e}", self.path.display()))?;
        let gt = ds.geo_transform()?;
        let (w, h) = ds.raster_size();
        let col = |lon: f64| (((lon - gt[0]) / gt[1]).floor().max(0.0) as usize).min( w-1);
        let row = |lat: f64| (((lat - gt[3]) / gt[5]).floor().max(0.0) as usize).min( h-1);
        let (x0, x1) = (col( bbox[0]), col( bbox[2]));
        let (y0, y1) = (row( bbox[3]), row( bbox[1]));
        let (gw, gh) = (x1 - x0 + 1, y1 - y0 + 1);
        let buf = ds.rasterband(1)?.read_as::<u8>( (x0 as isize, y0 as isize), (gw, gh), (gw, gh), None)?;
        let (_, data) = buf.into_shape_and_vec();
        Ok( BiomeGrid { lon0: gt[0] + x0 as f64 * gt[1], lat0: gt[3] + y0 as f64 * gt[5], d_lon: gt[1], d_lat: gt[5], width: gw, height: gh, data })
    }
}

/// a window of the biome map
pub struct BiomeGrid {
    lon0: f64, lat0: f64,  // upper left corner
    d_lon: f64, d_lat: f64, // d_lat is negative
    width: usize, height: usize,
    data: Vec<u8>,
}

impl BiomeGrid {
    /// biome at the given position (0 if outside of the grid)
    pub fn get (&self, lon: f64, lat: f64)->u8 {
        let x = ((lon - self.lon0) / self.d_lon).floor();
        let y = ((lat - self.lat0) / self.d_lat).floor();
        if x < 0.0 || y < 0.0 || x as usize >= self.width || y as usize >= self.height { return biome::NONE }
        match self.data[ y as usize * self.width + x as usize] { 255 => biome::NONE, b => b }
    }

    /// the most frequent biome (other than NONE) within `r` cells around (lon,lat). This is used for positions on
    /// coast lines or lakes (biome NONE) so that they still get land parameters
    pub fn get_nearby (&self, lon: f64, lat: f64, r: i64)->u8 {
        let b = self.get( lon, lat);
        if b != biome::NONE { return b }
        let mut counts = [0u32; 256];
        for dy in -r..=r {
            for dx in -r..=r {
                let b = self.get( lon + dx as f64 * self.d_lon, lat + dy as f64 * self.d_lat);
                if b != biome::NONE { counts[b as usize] += 1 }
            }
        }
        counts.iter().enumerate().max_by_key( |(_,c)| **c).filter( |(_,c)| **c > 0).map( |(i,_)| i as u8).unwrap_or( biome::NONE)
    }
}
