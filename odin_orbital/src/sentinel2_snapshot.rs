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

//! true color snapshots of user selected areas of Sentinel-2 overpasses at native (10m) resolution.
//!
//! Snapshots are read directly from the L1C `TCI.jp2` tiles of the overpass (windowed reads, i.e. only the JPEG2000
//! blocks that cover the area are retrieved). The image grid is the UTM grid of the zone that contains the area center,
//! which is the native grid of the tiles in that zone (tiles of other zones are re-projected). The image covers the UTM
//! envelope of the requested geographic rectangle. Since L1C is not atmospherically corrected we apply the same
//! [`ToneCorrection`] as true color mosaics, with haze values that are estimated from all tiles of the overpass (so
//! that snapshots of the same overpass are consistent).
//!
//! Snapshots are stored permanently (e.g. to collect training data for AI models) as `<file>.jpg` together with a
//! `<file>.json` metadata file ([`SnapshotInfo`]) that contains the source tiles, geo-referencing and the hotspots of
//! the overpass within the image. Annotations (label rectangles and attributes) are stored alongside as `<file>.txt`
//! and `<file>.yaml` (see [`odin_common::label`])

use std::{path::{Path, PathBuf}, sync::Arc};
use chrono::{DateTime, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use odin_common::{
    cartesian3::Cartesian3, cartographic::Cartographic, geo::GeoPoint,
    utm::{UtmPoint, UtmZone, geo_to_utm_zone, naive_utm_zone, utm_to_geo}
};
use odin_gdal::{Buffer, Dataset, apps::{translate, warp}};
use crate::{
    Overpass,
    copernicus::{TileKdTree, get_swath_tiles_with_margin},
    errors::{Result, OdinOrbitalError, op_failed},
    mosaic::ToneCorrection,
    sentinel2::{EXPECTED_TILES_STEP_KM, SWATH_MARGIN_KM, TCI_RES_M, estimate_tone},
    sentinel2_l1c::{band, get_cdse_overpass_tiles, L1cSource, L1cTile},
};

/// configuration of Sentinel-2 snapshots (`sentinel2_snapshot.ron`)
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Sentinel2SnapshotConfig {
    /// max width and height of snapshot areas \[m\]
    pub max_size: f64,

    /// JPEG quality [1-100] of stored snapshot images
    pub quality: u8,

    /// max number of concurrently processed snapshot requests
    pub max_jobs: usize,
}

/// a hotspot of the overpass within a snapshot image
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct SnapshotHotspot {
    pub conf: u8,
    pub lon: f64,
    pub lat: f64,
    /// footprint polygon in relative image coordinates \[0,1\] (origin is the top left corner)
    pub footprint: Vec<[f64;2]>,
}

/// metadata of a stored snapshot (`<file>.json`)
#[derive(Debug,Clone,Serialize,Deserialize)]
#[serde(rename_all="camelCase")]
pub struct SnapshotInfo {
    /// snapshot dir relative path of all snapshot files without extension (`<dataset-path>/<filename>` for
    /// `<file>.jpg`, `<file>.json` ..). This is always set from the location of the metadata file when it is read
    pub file: String,

    pub sat_id: u32,
    pub sat_name: String,
    #[serde(with="chrono::serde::ts_milliseconds")]
    pub overpass_start: DateTime<Utc>,
    #[serde(with="chrono::serde::ts_milliseconds")]
    pub overpass_end: DateTime<Utc>,
    #[serde(with="chrono::serde::ts_milliseconds")]
    pub captured: DateTime<Utc>,

    /// requested area \[west,south,east,north\] (degrees)
    pub bbox: [f64;4],

    /// UTM coordinate system of the image
    pub epsg: u32,
    /// GDAL geo transform of the image (in `epsg` coordinates)
    pub geo_transform: [f64;6],
    pub width: usize,
    pub height: usize,
    /// \[lon,lat\] (degrees) of the image corners: top left, top right, bottom right, bottom left
    pub corners: [[f64;2];4],

    /// the L1C products the image was created from
    pub sources: Vec<String>,
    /// the tone correction that was applied to the L1C true color values
    pub tone: Option<ToneCorrection>,

    /// the hotspots of the overpass within the image
    pub hotspots: Vec<SnapshotHotspot>,
}

impl SnapshotInfo {
    pub fn image_name (&self)->String { image_filename( &self.file) }
    pub fn metadata_name (&self)->String { metadata_filename( &self.file) }
}

pub fn image_filename (file: &str)->String { format!("{file}.jpg") }
pub fn metadata_filename (file: &str)->String { format!("{file}.json") }

/// the UTM pixel grid of a snapshot. The origin is the top left (north west) corner
#[derive(Debug,Clone,Copy,PartialEq)]
pub struct SnapshotGrid {
    pub zone: UtmZone,
    pub res: f64,
    pub west: f64,   // easting of the left image edge
    pub north: f64,  // northing of the top image edge
    pub width: usize,
    pub height: usize,
}

impl SnapshotGrid {
    /// the grid of the UTM envelope of `bbox` \[west,south,east,north\] (degrees) in the zone of its center, snapped
    /// outwards to multiples of `res` (which is the native pixel grid of Sentinel-2 tiles in this zone)
    pub fn for_bbox (bbox: &[f64;4], res: f64)->Result<Self> {
        let [w, s, e, n] = *bbox;
        if !(w < e && s < n) || w < -180.0 || e > 180.0 || s < -80.0 || n > 84.0 {
            return Err( op_failed!("invalid snapshot area {bbox:?}"))
        }
        let zone = naive_utm_zone( &GeoPoint::from_lon_lat_degrees( (w+e)/2.0, (s+n)/2.0));

        // corners and edge midpoints (UTM northing/easting of geographic edges are not constant)
        let (xm, ym) = ((w+e)/2.0, (s+n)/2.0);
        let mut pts: Vec<UtmPoint> = Vec::with_capacity( 8);
        for (lon, lat) in [(w,s),(w,n),(e,s),(e,n),(xm,s),(xm,n),(w,ym),(e,ym)] {
            pts.push( geo_to_utm_zone( &GeoPoint::from_lon_lat_degrees( lon, lat), zone)
                .ok_or_else( || op_failed!("cannot map snapshot area {bbox:?} to UTM zone {}", zone.zone))?);
        }
        let x0 = (pts.iter().map( |p| p.easting).fold( f64::MAX, f64::min) / res).floor() * res;
        let x1 = (pts.iter().map( |p| p.easting).fold( f64::MIN, f64::max) / res).ceil() * res;
        let y0 = (pts.iter().map( |p| p.northing).fold( f64::MAX, f64::min) / res).floor() * res;
        let y1 = (pts.iter().map( |p| p.northing).fold( f64::MIN, f64::max) / res).ceil() * res;

        let width = ((x1 - x0) / res).round() as usize;
        let height = ((y1 - y0) / res).round() as usize;
        Ok( SnapshotGrid { zone, res, west: x0, north: y1, width, height })
    }

    pub fn epsg (&self)->u32 { self.zone.epsg() }
    pub fn east (&self)->f64 { self.west + self.width as f64 * self.res }
    pub fn south (&self)->f64 { self.north - self.height as f64 * self.res }
    pub fn width_m (&self)->f64 { self.width as f64 * self.res }
    pub fn height_m (&self)->f64 { self.height as f64 * self.res }

    pub fn geo_transform (&self)->[f64;6] { [self.west, self.res, 0.0, self.north, 0.0, -self.res] }

    /// relative image coordinates \[x,y\] (origin top left) of a geographic position (degrees). Values are outside
    /// of \[0,1\] for positions outside of the image
    pub fn relative_pos (&self, lon: f64, lat: f64)->Option<[f64;2]> {
        let p = geo_to_utm_zone( &GeoPoint::from_lon_lat_degrees( lon, lat), self.zone)?;
        Some( [ (p.easting - self.west) / self.width_m(), (self.north - p.northing) / self.height_m() ])
    }

    /// \[lon,lat\] (degrees) of the image corners: top left, top right, bottom right, bottom left
    pub fn corners (&self)->[[f64;2];4] {
        let geo = |x: f64, y: f64| {
            let g = utm_to_geo( &UtmPoint { easting: x, northing: y, utm_zone: self.zone });
            [g.longitude().degrees(), g.latitude().degrees()]
        };
        [ geo( self.west, self.north), geo( self.east(), self.north), geo( self.east(), self.south()), geo( self.west, self.south()) ]
    }
}

/// the hotspots of a full hotspot list JSON (as stored in the cache, see `HotspotList::to_full_json`) that are within
/// the snapshot grid. Footprints are converted into relative image coordinates
pub fn snapshot_hotspots (hotspot_list_json: &str, grid: &SnapshotGrid)->Result<Vec<SnapshotHotspot>> {
    let v: serde_json::Value = serde_json::from_str( hotspot_list_json).map_err( |e| op_failed!("invalid hotspot list: {e}"))?;
    let mut list = Vec::new();

    if let Some(hotspots) = v.get("hotspots").and_then( |h| h.as_array()) {
        for h in hotspots {
            let (Some(lon), Some(lat)) = (h.get("lon").and_then( |x| x.as_f64()), h.get("lat").and_then( |x| x.as_f64())) else { continue };
            let conf = h.get("conf").and_then( |x| x.as_u64()).unwrap_or(0) as u8;

            let mut footprint: Vec<[f64;2]> = Vec::with_capacity(4);
            if let Some(area) = h.get("area").and_then( |a| a.as_array()) {
                for p in area {
                    let c = |k: &str| p.get(k).and_then( |x| x.as_f64());
                    if let (Some(x), Some(y), Some(z)) = (c("x"), c("y"), c("z")) {
                        let cg = Cartographic::from( &Cartesian3 { x, y, z });
                        if let Some(rp) = grid.relative_pos( cg.longitude.to_degrees(), cg.latitude.to_degrees()) { footprint.push( rp) }
                    }
                }
            }

            let inside = |p: &[f64;2]| p[0] >= 0.0 && p[0] <= 1.0 && p[1] >= 0.0 && p[1] <= 1.0;
            let is_inside = if footprint.is_empty() {
                grid.relative_pos( lon, lat).map( |p| inside( &p)).unwrap_or(false)
            } else {
                footprint.iter().any( inside)
            };
            if is_inside { list.push( SnapshotHotspot { conf, lon, lat, footprint }) }
        }
    }
    Ok(list)
}

/// the overpass tiles that cover `bbox` (from the CDSE catalog, falling back to swath prediction if the catalog is
/// not available)
pub async fn get_snapshot_tiles (client: &Client, l1c: &Arc<dyn L1cSource>, kdtree: &TileKdTree, overpass: &Overpass, bbox: Option<[f64;4]>)->Result<Vec<L1cTile>> {
    let tile_ids = match get_cdse_overpass_tiles( client, overpass, bbox).await {
        Ok(ids) => ids,
        Err(e) => {
            eprintln!("CDSE catalog query for S2 snapshot failed ({e}), using swath prediction");
            get_swath_tiles_with_margin( kdtree, overpass, bbox, EXPECTED_TILES_STEP_KM, SWATH_MARGIN_KM)
        }
    };
    if tile_ids.is_empty() { return Ok( Vec::new()) }
    l1c.get_tiles( client, overpass, &tile_ids).await
}

/// the tone correction of an overpass, estimated from the previews of all its tiles
pub async fn get_overpass_tone (client: &Client, l1c: &Arc<dyn L1cSource>, kdtree: &TileKdTree, overpass: &Overpass)->Result<Option<ToneCorrection>> {
    let tiles = get_snapshot_tiles( client, l1c, kdtree, overpass, None).await?;
    Ok( estimate_tone( client, l1c, &tiles).await)
}

/// create the snapshot image `img_path` (JPEG) for the given grid from the TCI bands of `tiles`. This is a blocking
/// call (use `spawn_blocking` from async code)
pub fn render_snapshot (l1c: &Arc<dyn L1cSource>, tiles: &[L1cTile], grid: &SnapshotGrid, tone: Option<&ToneCorrection>, quality: u8, img_path: &Path)->Result<()> {
    if tiles.is_empty() { return Err( op_failed!("no tiles")) }

    let srcs: Vec<Dataset> = tiles.iter().map( |t| {
        let path = l1c.band_path( t, band::TCI);
        Dataset::open( &path).map_err( |e| op_failed!("failed to open {path}: {e}"))
    }).collect::<Result<Vec<_>>>()?;
    let src_refs: Vec<&Dataset> = srcs.iter().collect();

    let t_srs = format!("EPSG:{}", grid.epsg());
    let te: Vec<String> = [grid.west, grid.south(), grid.east(), grid.north].iter().map( |v| format!("{v}")).collect();
    let (ts_w, ts_h) = (grid.width.to_string(), grid.height.to_string());
    let ds = warp( &src_refs, "snapshot", &[
        "-of", "MEM", "-t_srs", &t_srs, "-te", &te[0], &te[1], &te[2], &te[3], "-ts", &ts_w, &ts_h,
        "-r", "near", "-srcnodata", "0", "-wo", "INIT_DEST=0", "-multi", "-wo", "NUM_THREADS=ALL_CPUS"
    ])?;

    if let Some(tone) = tone {
        let size = (grid.width, grid.height);
        for c in 0..3 {
            let lut = tone.lut(c);
            let mut band = ds.rasterband( c+1)?;
            let buf = band.read_as::<u8>( (0,0), size, size, None)?;
            let (_, mut data) = buf.into_shape_and_vec();
            for v in data.iter_mut() { *v = lut[*v as usize] }
            let mut buf = Buffer::new( size, data);
            band.write( (0,0), size, &mut buf)?;
        }
    }

    let q = format!("QUALITY={}", quality.clamp(1,100));
    translate( &ds, img_path, &["-of", "JPEG", "-co", &q])?;

    let aux = PathBuf::from( format!("{}.aux.xml", img_path.display())); // geo-referencing is in our metadata
    if aux.is_file() { let _ = std::fs::remove_file( aux); }
    Ok(())
}
