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

//! sensor independent parts of true color snapshots, i.e. images of user selected areas of satellite overpasses that
//! are stored permanently (e.g. to collect training data for AI models). The sensor specific parts (how to render the
//! image of an area) are provided by [`SnapshotSource`] implementations such as
//! [`crate::sentinel2_snapshot::Sentinel2SnapshotSource`] (10m, UTM) or
//! [`crate::mosaic_snapshot::MosaicSnapshotSource`] (300m, EPSG:4326). Snapshots of all sources share the
//! same store (see [`crate::snapshot_service`]).
//!
//! Snapshots are stored as `<file>.jpg` together with a `<file>.json` metadata file ([`SnapshotInfo`]) that contains
//! the sources, geo-referencing and the hotspots of the overpass within the image. Annotations (label rectangles and
//! attributes) are stored alongside as `<file>.txt` and `<file>.yaml` (see [`odin_common::label`])

use std::path::Path;
use async_trait::async_trait;
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uom::si::{f64::Length, length::meter};
use odin_common::{
    angle::{Latitude, Longitude},
    cartesian3::Cartesian3, cartographic::Cartographic,
    geo::{GeoPoint, GeoRect, lat_degrees_per_meter, lon_degrees_per_meter, wsen_degrees, lon_lat_degrees},
    uom::{de_length_from_meters, ser_length_as_meters},
};
use crate::{
    Overpass,
    errors::{Result, OdinOrbitalError, op_failed},
    mosaic::ToneCorrection,
};

/// configuration of snapshots of a source (e.g. `sentinel-2_snapshot.ron` or `sentinel-3_snapshot.ron`)
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct SnapshotConfig {
    /// max width and height of snapshot areas (in meters in config files)
    #[serde(serialize_with="ser_length_as_meters", deserialize_with="de_length_from_meters")]
    pub max_size: Length,

    /// JPEG quality [1-100] of stored snapshot images
    pub quality: u8,

    /// max number of concurrently processed snapshot requests
    pub max_jobs: usize,
}

/// a hotspot of the overpass within a snapshot image
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct SnapshotHotspot {
    pub conf: u8,
    pub lon: Longitude,
    pub lat: Latitude,
    /// footprint polygon in relative image coordinates \[0,1\] (origin is the top left corner)
    pub footprint: Vec<[f64;2]>,
}

fn default_source ()->String { "sentinel2".to_string() } // snapshots stored before there were other sources

/// metadata of a stored snapshot (`<file>.json`)
#[derive(Debug,Clone,Serialize,Deserialize)]
#[serde(rename_all="camelCase")]
pub struct SnapshotInfo {
    /// snapshot dir relative path of all snapshot files without extension (`<dataset-path>/<filename>` for
    /// `<file>.jpg`, `<file>.json` ..). This is always set from the location of the metadata file when it is read
    pub file: String,

    /// name of the [`SnapshotSource`] that created the snapshot (e.g. "sentinel2" or "sentinel3_olci")
    #[serde(default="default_source")]
    pub source: String,

    pub sat_id: u32,
    pub sat_name: String,
    #[serde(with="chrono::serde::ts_milliseconds")]
    pub overpass_start: DateTime<Utc>,
    #[serde(with="chrono::serde::ts_milliseconds")]
    pub overpass_end: DateTime<Utc>,
    #[serde(with="chrono::serde::ts_milliseconds")]
    pub captured: DateTime<Utc>,

    /// requested area (stored as \[west,south,east,north\] degrees)
    #[serde(with="wsen_degrees")]
    pub bbox: GeoRect,

    /// coordinate system of the image (UTM for Sentinel-2, 4326 for Sentinel-3)
    pub epsg: u32,
    /// GDAL geo transform of the image (in `epsg` coordinates)
    pub geo_transform: [f64;6],
    pub width: usize,
    pub height: usize,
    /// the image corners: top left, top right, bottom right, bottom left (stored as \[lon,lat\] degrees)
    #[serde(with="lon_lat_degrees")]
    pub corners: [GeoPoint;4],

    /// the products (tiles or granules) the image was created from
    pub sources: Vec<String>,
    /// the tone correction that was applied to the source true color values (if any)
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

/// the north-up pixel grid of a snapshot image. Grid coordinates (geo transform) are in units of its coordinate
/// reference system (`epsg`), i.e. they are not necessarily geographic
pub trait ImageGrid: Send + Sync {
    fn epsg (&self)->u32;
    /// GDAL geo transform (in `epsg` coordinates)
    fn geo_transform (&self)->[f64;6];
    fn width (&self)->usize;
    fn height (&self)->usize;

    /// approximate width and height of the image
    fn size (&self)->(Length,Length);

    /// relative image coordinates \[x,y\] (origin top left) of a geographic position. Values are outside of \[0,1\]
    /// for positions outside of the image
    fn relative_pos (&self, pos: &GeoPoint)->Option<[f64;2]>;

    /// the image corners: top left, top right, bottom right, bottom left
    fn corners (&self)->[GeoPoint;4];
}

/// the approximate width (at the center latitude) and height of a geographic rectangle
pub fn geo_rect_size (rect: &GeoRect)->(Length,Length) {
    let lat = rect.center().latitude();
    let width = (rect.east().degrees() - rect.west().degrees()) / lon_degrees_per_meter( lat);
    let height = (rect.north().degrees() - rect.south().degrees()) / lat_degrees_per_meter( lat);
    (Length::new::<meter>( width), Length::new::<meter>( height))
}

/// check if `rect` is a valid (non-empty) snapshot area
pub fn check_geo_rect (rect: &GeoRect)->Result<()> {
    let [w, s, e, n] = rect.to_wsen_degrees();
    if w < e && s < n { Ok(()) } else { Err( op_failed!("empty snapshot area [{w},{s},{e},{n}]")) }
}

/// the error message if `size` exceeds `max_size` in any dimension
pub fn check_max_size (size: (Length,Length), max_size: Length)->std::result::Result<(),String> {
    if size.0 > max_size || size.1 > max_size {
        let km = |l: Length| l.get::<meter>() / 1000.0;
        Err( format!("snapshot area too large ({:.1} x {:.1} km, max {:.1} km)", km(size.0), km(size.1), km(max_size)))
    } else { Ok(()) }
}

/// a north-up EPSG:4326 pixel grid (e.g. a window of a mosaic). Grid coordinates and cell sizes are in degrees but
/// not normalized (as GDAL geo transforms)
#[derive(Debug,Clone,Copy,PartialEq)]
pub struct GeoSnapshotGrid {
    pub west: f64,
    pub north: f64,
    pub dx: f64, // degrees
    pub dy: f64, // degrees (positive)
    pub width: usize,
    pub height: usize,
}

impl GeoSnapshotGrid {
    pub fn east (&self)->f64 { self.west + self.width as f64 * self.dx }
    pub fn south (&self)->f64 { self.north - self.height as f64 * self.dy }

    /// the window of the north-up EPSG:4326 `geo_transform` grid with `width` x `height` cells that covers `rect`
    /// (snapped outwards to cell edges and clipped to the grid). Returns the grid and the (column,row) pixel offset of
    /// the window, or `None` if `rect` does not overlap the grid
    pub fn window (geo_transform: &[f64;6], width: usize, height: usize, rect: &GeoRect)->Option<(Self,usize,usize)> {
        let [x0, dx, _, y0, _, ndy] = *geo_transform;
        let dy = -ndy;
        if dx <= 0.0 || dy <= 0.0 { return None }
        let [w, s, e, n] = rect.to_wsen_degrees();

        const EPS: f64 = 1e-6; // cells - bbox edges that are (numerically) on cell edges don't add a cell
        let lo = |v: f64| (v + EPS).floor().max(0.0) as usize;
        let hi = |v: f64| (v - EPS).ceil().max(0.0) as usize;
        let (c0, c1) = (lo( (w - x0) / dx), hi( (e - x0) / dx).min( width));
        let (r0, r1) = (lo( (y0 - n) / dy), hi( (y0 - s) / dy).min( height));
        if c0 >= c1 || r0 >= r1 { return None }

        let grid = GeoSnapshotGrid { west: x0 + c0 as f64 * dx, north: y0 - r0 as f64 * dy, dx, dy, width: c1 - c0, height: r1 - r0 };
        Some( (grid, c0, r0))
    }
}

impl ImageGrid for GeoSnapshotGrid {
    fn epsg (&self)->u32 { 4326 }
    fn geo_transform (&self)->[f64;6] { [self.west, self.dx, 0.0, self.north, 0.0, -self.dy] }
    fn width (&self)->usize { self.width }
    fn height (&self)->usize { self.height }

    fn size (&self)->(Length,Length) {
        geo_rect_size( &GeoRect::from_wsen_degrees( self.west, self.south(), self.east(), self.north))
    }

    fn relative_pos (&self, pos: &GeoPoint)->Option<[f64;2]> {
        let (w, h) = (self.width as f64 * self.dx, self.height as f64 * self.dy);
        Some( [ (pos.longitude_degrees() - self.west) / w, (self.north - pos.latitude_degrees()) / h ])
    }

    fn corners (&self)->[GeoPoint;4] {
        let (w, n, e, s) = (self.west, self.north, self.east(), self.south());
        let p = GeoPoint::from_lon_lat_degrees;
        [p(w,n), p(e,n), p(e,s), p(w,s)]
    }
}

/// the image grid of a stored snapshot with the given coordinate system, (north-up) geo transform and size. Supported are
/// EPSG:4326 ([`GeoSnapshotGrid`]) and WGS84 UTM zones ([`crate::sentinel2_snapshot::SnapshotGrid`], square pixels),
/// None for other coordinate systems or rotated transforms
pub fn snapshot_grid (epsg: u32, geo_transform: &[f64;6], width: usize, height: usize)->Option<Box<dyn ImageGrid>> {
    let [x0, dx, rx, y0, ry, ndy] = *geo_transform;
    if rx != 0.0 || ry != 0.0 || !(dx > 0.0) || !(ndy < 0.0) { return None }
    if epsg == 4326 {
        Some( Box::new( GeoSnapshotGrid { west: x0, north: y0, dx, dy: -ndy, width, height }))
    } else {
        let zone = odin_common::utm::UtmZone::from_epsg( epsg)?;
        if (dx + ndy).abs() > 1e-9 * dx { return None } // not square
        Some( Box::new( crate::sentinel2_snapshot::SnapshotGrid { zone, res: dx, west: x0, north: y0, width, height }))
    }
}

impl SnapshotInfo {
    /// the metadata of the cut (sub-image) `rect` (pixels, has to be within the image) of this snapshot, which is stored
    /// as snapshot `file`: the geo-referencing is that of the cut area (`bbox` being the envelope of its corners),
    /// hotspots are those within the cut (with footprints in relative coordinates of the cut). Source information is
    /// that of the original snapshot
    pub fn cut (&self, file: &str, rect: &odin_common::label::ImageRect)->Result<SnapshotInfo> {
        let (c, r, w, h) = (rect.x as usize, rect.y as usize, rect.width as usize, rect.height as usize);
        if w == 0 || h == 0 || c + w > self.width || r + h > self.height {
            return Err( op_failed!("cut {rect:?} is not within {}x{} snapshot {}", self.width, self.height, self.file))
        }
        let [x0, dx, rx, y0, ry, dy] = self.geo_transform;
        let geo_transform = [x0 + c as f64 * dx + r as f64 * rx, dx, rx, y0 + c as f64 * ry + r as f64 * dy, ry, dy];
        let grid = snapshot_grid( self.epsg, &geo_transform, w, h)
            .ok_or_else( || op_failed!("unsupported geo-referencing of snapshot {} (EPSG:{})", self.file, self.epsg))?;

        let corners = grid.corners();
        let lons = corners.iter().map( |p| p.longitude_degrees());
        let lats = corners.iter().map( |p| p.latitude_degrees());
        let bbox = GeoRect::from_wsen_degrees( lons.clone().fold( f64::MAX, f64::min), lats.clone().fold( f64::MAX, f64::min),
                                               lons.fold( f64::MIN, f64::max), lats.fold( f64::MIN, f64::max));

        // relative coordinates of the original image -> relative coordinates of the cut
        let (fw, fh) = (self.width as f64, self.height as f64);
        let to_cut = |p: &[f64;2]| [ (p[0] * fw - c as f64) / w as f64, (p[1] * fh - r as f64) / h as f64 ];
        let inside = |p: &[f64;2]| p[0] >= 0.0 && p[0] <= 1.0 && p[1] >= 0.0 && p[1] <= 1.0;
        let hotspots = self.hotspots.iter().filter_map( |hs| {
            let footprint: Vec<[f64;2]> = hs.footprint.iter().map( to_cut).collect();
            let is_inside = if footprint.is_empty() {
                grid.relative_pos( &GeoPoint::from_lon_lat( hs.lon, hs.lat)).map( |p| inside( &p)).unwrap_or(false)
            } else {
                footprint.iter().any( inside)
            };
            is_inside.then( || SnapshotHotspot { footprint, ..hs.clone() })
        }).collect();

        Ok( SnapshotInfo {
            file: file.to_string(), captured: odin_common::datetime::utc_now(), bbox,
            geo_transform, width: w, height: h, corners, hotspots,
            source: self.source.clone(), sat_id: self.sat_id, sat_name: self.sat_name.clone(),
            overpass_start: self.overpass_start, overpass_end: self.overpass_end, epsg: self.epsg,
            sources: self.sources.clone(), tone: self.tone.clone()
        })
    }
}

/// the hotspots of a full hotspot list JSON (as stored in the cache, see `HotspotList::to_full_json`) that are within
/// the snapshot grid. Footprints are converted into relative image coordinates
pub fn snapshot_hotspots (hotspot_list_json: &str, grid: &dyn ImageGrid)->Result<Vec<SnapshotHotspot>> {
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
                        let gp = GeoPoint::from_lon_lat_degrees( cg.longitude.to_degrees(), cg.latitude.to_degrees());
                        if let Some(rp) = grid.relative_pos( &gp) { footprint.push( rp) }
                    }
                }
            }

            let inside = |p: &[f64;2]| p[0] >= 0.0 && p[0] <= 1.0 && p[1] >= 0.0 && p[1] <= 1.0;
            let pos = GeoPoint::from_lon_lat_degrees( lon, lat);
            let is_inside = if footprint.is_empty() {
                grid.relative_pos( &pos).map( |p| inside( &p)).unwrap_or(false)
            } else {
                footprint.iter().any( inside)
            };
            if is_inside { list.push( SnapshotHotspot { conf, lon: pos.longitude(), lat: pos.latitude(), footprint }) }
        }
    }
    Ok(list)
}

/// error of a snapshot capture: the HTTP status and message that is returned to the requester
pub type CaptureError = (StatusCode,String);

/// a rendered (and stored) snapshot image
pub struct SnapshotImage {
    pub grid: Box<dyn ImageGrid>,
    /// the products the image was created from
    pub sources: Vec<String>,
    pub tone: Option<ToneCorrection>,
}

/// the sensor specific part of snapshots
#[async_trait]
pub trait SnapshotSource: Send + Sync + 'static {
    /// short name of the source, stored in [`SnapshotInfo::source`]
    fn name (&self)->&str;

    /// do we provide snapshots of this satellite
    fn handles (&self, sat_id: u32)->bool;

    /// check if `bbox` is a valid capture area (e.g. it does not exceed `max_size`) before the (expensive) capture
    /// is started. Returns the error message if not
    fn check_area (&self, bbox: &GeoRect, max_size: Length)->std::result::Result<(),String>;

    /// render the snapshot image of `bbox` for `overpass` and store it as JPEG with `quality` at `img_path`.
    /// `stored_tone` returns the tone correction of a stored snapshot of the same overpass (if the source uses one)
    async fn capture (&self, overpass: &Overpass, bbox: &GeoRect, quality: u8, img_path: &Path,
                      stored_tone: &(dyn Fn()->Option<ToneCorrection> + Sync))->std::result::Result<SnapshotImage,CaptureError>;
}
