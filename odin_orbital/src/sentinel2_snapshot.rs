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
//! The sensor independent parts (metadata, storage, hotspots) are in [`crate::snapshot`], this module provides the
//! [`Sentinel2SnapshotSource`]

use std::{collections::HashMap, path::{Path, PathBuf}, sync::{Arc, Mutex}};
use async_trait::async_trait;
use axum::http::StatusCode;
use reqwest::Client;
use uom::si::{f64::Length, length::meter};
use odin_common::{
    geo::{GeoPoint, GeoRect},
    utm::{UtmPoint, UtmZone, geo_to_utm_zone, naive_utm_zone, utm_to_geo}
};
use odin_gdal::{RasterFormat, WriteOptions, apps::warp_files_to_raster, write_raster};
use crate::{
    Overpass,
    copernicus::{TileKdTree, get_swath_tiles_with_margin, load_kdtree},
    errors::{Result, OdinOrbitalError, op_failed},
    mosaic::ToneCorrection,
    sentinel2::{EXPECTED_TILES_STEP_KM, SWATH_MARGIN_KM, TCI_RES_M, estimate_tone, platform_for_sat_id},
    sentinel2_l1c::{band, get_cdse_overpass_tiles, AwsL1cSource, L1cSource, L1cTile},
    snapshot::{CaptureError, ImageGrid, SnapshotImage, SnapshotSource, check_max_size},
};

/// the UTM pixel grid of a snapshot. The origin is the top left (north west) corner. Grid coordinates and the cell
/// size are UTM meters (as GDAL geo transforms)
#[derive(Debug,Clone,Copy,PartialEq)]
pub struct SnapshotGrid {
    pub zone: UtmZone,
    pub res: f64,    // cell size in meters
    pub west: f64,   // easting of the left image edge
    pub north: f64,  // northing of the top image edge
    pub width: usize,
    pub height: usize,
}

impl SnapshotGrid {
    /// the grid of the UTM envelope of `bbox` in the zone of its center, snapped outwards to multiples of `res`
    /// (which is the native pixel grid of Sentinel-2 tiles in this zone)
    pub fn for_bbox (bbox: &GeoRect, res: Length)->Result<Self> {
        let [w, s, e, n] = bbox.to_wsen_degrees();
        let res = res.get::<meter>();
        if !(w < e && s < n) || s < -80.0 || n > 84.0 || !(res > 0.0) { // UTM is only defined within [-80,84]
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

    /// relative image coordinates \[x,y\] (origin top left) of a geographic position. Values are outside of \[0,1\]
    /// for positions outside of the image
    pub fn relative_pos (&self, pos: &GeoPoint)->Option<[f64;2]> {
        let p = geo_to_utm_zone( pos, self.zone)?;
        Some( [ (p.easting - self.west) / self.width_m(), (self.north - p.northing) / self.height_m() ])
    }

    /// the image corners: top left, top right, bottom right, bottom left
    pub fn corners (&self)->[GeoPoint;4] {
        let geo = |x: f64, y: f64| utm_to_geo( &UtmPoint { easting: x, northing: y, utm_zone: self.zone });
        [ geo( self.west, self.north), geo( self.east(), self.north), geo( self.east(), self.south()), geo( self.west, self.south()) ]
    }
}

impl ImageGrid for SnapshotGrid {
    fn epsg (&self)->u32 { SnapshotGrid::epsg( self) }
    fn geo_transform (&self)->[f64;6] { SnapshotGrid::geo_transform( self) }
    fn width (&self)->usize { self.width }
    fn height (&self)->usize { self.height }
    fn size (&self)->(Length,Length) { (Length::new::<meter>( self.width_m()), Length::new::<meter>( self.height_m())) }
    fn relative_pos (&self, pos: &GeoPoint)->Option<[f64;2]> { SnapshotGrid::relative_pos( self, pos) }
    fn corners (&self)->[GeoPoint;4] { SnapshotGrid::corners( self) }
}

/// the overpass tiles that cover `bbox` (from the CDSE catalog, falling back to swath prediction if the catalog is
/// not available)
pub async fn get_snapshot_tiles (client: &Client, l1c: &Arc<dyn L1cSource>, kdtree: &TileKdTree, overpass: &Overpass, bbox: Option<&GeoRect>)->Result<Vec<L1cTile>> {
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

    let srcs: Vec<String> = tiles.iter().map( |t| l1c.band_path( t, band::TCI)).collect();
    let src_refs: Vec<&str> = srcs.iter().map( |s| s.as_str()).collect();

    let t_srs = format!("EPSG:{}", grid.epsg());
    let te: Vec<String> = [grid.west, grid.south(), grid.east(), grid.north].iter().map( |v| format!("{v}")).collect();
    let (ts_w, ts_h) = (grid.width.to_string(), grid.height.to_string());
    let mut raster = warp_files_to_raster::<u8>( &src_refs, &[
        "-t_srs", &t_srs, "-te", &te[0], &te[1], &te[2], &te[3], "-ts", &ts_w, &ts_h,
        "-r", "near", "-srcnodata", "0", "-wo", "INIT_DEST=0", "-multi", "-wo", "NUM_THREADS=ALL_CPUS"
    ])?;

    if let Some(tone) = tone {
        for c in 0..3 {
            let lut = tone.lut(c);
            for v in raster.bands[c].iter_mut() { *v = lut[*v as usize] }
        }
    }

    write_raster( img_path, &raster, &WriteOptions::new( RasterFormat::Jpeg).with_quality( quality))?;

    let aux = PathBuf::from( format!("{}.aux.xml", img_path.display())); // geo-referencing is in our metadata
    if aux.is_file() { let _ = std::fs::remove_file( aux); }
    Ok(())
}

/* #region snapshot source *******************************************************************************************/

/// Sentinel-2 snapshots at native (10m) resolution from L1C TCI tiles
pub struct Sentinel2SnapshotSource {
    client: Client,
    l1c: Arc<dyn L1cSource>,
    kdtree: TileKdTree,
    tones: Mutex<HashMap<String,Option<ToneCorrection>>>, // overpass fname -> tone correction
}

impl Sentinel2SnapshotSource {
    pub fn new ()->Result<Self> {
        let kdtree = load_kdtree().map_err( |e| op_failed!("failed to load Sentinel-2 tile kd-tree: {e}"))?;
        let l1c: Arc<dyn L1cSource> = Arc::new( AwsL1cSource::new()?);
        Ok( Sentinel2SnapshotSource { client: Client::new(), l1c, kdtree, tones: Mutex::new( HashMap::new()) })
    }

    /// the tone correction of an overpass - estimated once (this requires the previews of all overpass tiles) and
    /// then re-used from memory or from stored snapshots of the same overpass
    async fn overpass_tone (&self, overpass: &Overpass, stored_tone: &(dyn Fn()->Option<ToneCorrection> + Sync))->Option<ToneCorrection> {
        if let Some(tone) = self.tones.lock().unwrap().get( &overpass.fname) { return *tone }

        let tone = match stored_tone() {
            Some(tone) => Some(tone),
            None => match get_overpass_tone( &self.client, &self.l1c, &self.kdtree, overpass).await {
                Ok(tone) => tone,
                Err(e) => { eprintln!("failed to estimate tone of overpass {}: {e}", overpass.fname); return None } // not cached
            }
        };
        self.tones.lock().unwrap().insert( overpass.fname.clone(), tone);
        tone
    }
}

#[async_trait]
impl SnapshotSource for Sentinel2SnapshotSource {
    fn name (&self)->&str { "sentinel2" }

    fn handles (&self, sat_id: u32)->bool { platform_for_sat_id( sat_id).is_some() }

    fn check_area (&self, bbox: &GeoRect, max_size: Length)->std::result::Result<(),String> {
        let grid = SnapshotGrid::for_bbox( bbox, Length::new::<meter>( TCI_RES_M)).map_err( |e| e.to_string())?;
        check_max_size( ImageGrid::size( &grid), max_size)
    }

    async fn capture (&self, overpass: &Overpass, bbox: &GeoRect, quality: u8, img_path: &Path,
                      stored_tone: &(dyn Fn()->Option<ToneCorrection> + Sync))->std::result::Result<SnapshotImage,CaptureError> {
        let failed = |msg: String| (StatusCode::INTERNAL_SERVER_ERROR, msg);
        if !overpass.is_descending() { return Err( (StatusCode::BAD_REQUEST, "no Sentinel-2 imagery for night time overpasses".into())) }
        let grid = SnapshotGrid::for_bbox( bbox, Length::new::<meter>( TCI_RES_M)).map_err( |e| (StatusCode::BAD_REQUEST, e.to_string()))?;

        let tiles = get_snapshot_tiles( &self.client, &self.l1c, &self.kdtree, overpass, Some(bbox)).await
            .map_err( |e| (StatusCode::BAD_GATEWAY, format!("tile lookup failed: {e}")))?;
        if tiles.is_empty() { return Err( (StatusCode::NOT_FOUND, "no Sentinel-2 tiles available (yet) for this area and overpass".into())) }

        let tone = self.overpass_tone( overpass, stored_tone).await;

        let (l1c, tiles_c, path) = (self.l1c.clone(), tiles.clone(), img_path.to_path_buf());
        tokio::task::spawn_blocking( move || render_snapshot( &l1c, &tiles_c, &grid, tone.as_ref(), quality, &path)).await
            .map_err( |e| failed( e.to_string()))?
            .map_err( |e| failed( format!("rendering snapshot failed: {e}")))?;

        Ok( SnapshotImage { grid: Box::new( grid), sources: tiles.iter().map( |t| t.product_name.clone()).collect(), tone })
    }
}

/* #endregion snapshot source */
