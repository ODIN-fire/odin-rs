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

//! true color snapshots of user selected areas of overpasses that are read from the true color mosaics of the overpass,
//! i.e. Sentinel-3 OLCI (300m, see [`crate::sentinel3_olci`]) and JPSS VIIRS (400m, see [`crate::jpss_viirs`]) snapshots.
//!
//! Snapshots are window reads of the (EPSG:4326) mosaic of the overpass, i.e. they do not download any data and use the
//! native mosaic grid (no resampling). This requires a running mosaic actor for the respective source
//! (`sentinel-3_mosaic.ron` or `jpss_mosaic.ron`) and is only possible as long as the mosaic of the overpass exists (its
//! `max_age`). The sensor independent parts are in [`crate::snapshot`]

use std::path::{Path, PathBuf};
use async_trait::async_trait;
use axum::http::StatusCode;
use uom::si::f64::Length;
use odin_build::pkg_cache_dir;
use odin_common::geo::GeoRect;
use odin_gdal::{GeoGrid, Crs, Raster, RasterFormat, WriteOptions, read_raster_info, read_raster_window, write_raster};
use crate::{
    Overpass,
    errors::{Result, OdinOrbitalError, op_failed},
    mosaic::{ToneCorrection, find_latest_mosaic, get_tile_paths},
    jpss_viirs::{VIIRS_MOSAIC_SOURCE, is_viirs_mosaic_sat, viirs_mosaic_name},
    sentinel3_olci::{OLCI_MOSAIC_SOURCE, olci_mosaic_name},
    snapshot::{CaptureError, GeoSnapshotGrid, ImageGrid, SnapshotImage, SnapshotSource, check_geo_rect, check_max_size, geo_rect_size},
};

/// snapshots that are read from the true color mosaics of the respective overpass. The sensor specific parts are
/// the source name (which is also the name of the mosaic root dir), the handled satellites, the mosaic name of an
/// overpass and the overpass direction for which we have (daytime) imagery
pub struct MosaicSnapshotSource {
    name: &'static str,        // source name, also the name of the mosaic root dir below `mosaics/`
    sensor: &'static str,      // for messages
    mosaic_root: PathBuf,      // the dir that contains the mosaic dirs of this source
    handles: fn(u32)->bool,
    mosaic_name: fn(&Overpass)->String,
    is_day: fn(&Overpass)->bool,
}

impl MosaicSnapshotSource {
    /// Sentinel-3 OLCI snapshots from the mosaics of the [`crate::mosaic_actor::OrbitalMosaicActor`]
    /// (`cache/odin_orbital/mosaics/sentinel3_olci/`). Daytime overpasses are descending
    pub fn olci ()->Self {
        Self::new( OLCI_MOSAIC_SOURCE, "Sentinel-3 OLCI", |id| crate::sentinel3::platform_for_sat_id( id).is_some(), olci_mosaic_name, |op| op.is_descending())
    }

    /// JPSS VIIRS snapshots from the mosaics of the [`crate::mosaic_actor::OrbitalMosaicActor`]
    /// (`cache/odin_orbital/mosaics/jpss_viirs/`). Daytime overpasses are ascending
    pub fn viirs ()->Self {
        Self::new( VIIRS_MOSAIC_SOURCE, "JPSS VIIRS", is_viirs_mosaic_sat, viirs_mosaic_name, |op| !op.is_descending())
    }

    fn new (name: &'static str, sensor: &'static str, handles: fn(u32)->bool, mosaic_name: fn(&Overpass)->String, is_day: fn(&Overpass)->bool)->Self {
        MosaicSnapshotSource { name, sensor, mosaic_root: pkg_cache_dir!().join("mosaics").join( name), handles, mosaic_name, is_day }
    }

    /// use the mosaics in `mosaic_root` (which contains the mosaic dirs of the overpasses)
    pub fn with_mosaic_root (mut self, mosaic_root: PathBuf)->Self { self.mosaic_root = mosaic_root; self }

    /// the directory of the mosaic for `overpass`
    pub fn mosaic_dir (&self, overpass: &Overpass)->PathBuf { self.mosaic_root.join( (self.mosaic_name)( overpass)) }
}

#[async_trait]
impl SnapshotSource for MosaicSnapshotSource {
    fn name (&self)->&str { self.name }

    fn handles (&self, sat_id: u32)->bool { (self.handles)( sat_id) }

    fn check_area (&self, bbox: &GeoRect, max_size: Length)->std::result::Result<(),String> {
        check_geo_rect( bbox).map_err( |e| e.to_string())?;
        check_max_size( geo_rect_size( bbox), max_size)
    }

    async fn capture (&self, overpass: &Overpass, bbox: &GeoRect, quality: u8, img_path: &Path,
                      _stored_tone: &(dyn Fn()->Option<ToneCorrection> + Sync))->std::result::Result<SnapshotImage,CaptureError> {
        if !(self.is_day)( overpass) { return Err( (StatusCode::BAD_REQUEST, format!("no {} imagery for night time overpasses", self.sensor))) }
        let dir = self.mosaic_dir( overpass);
        if find_latest_mosaic( &dir).is_none() {
            return Err( (StatusCode::NOT_FOUND, format!("no {} mosaic available (yet) for this overpass", self.sensor)))
        }

        let (path, bbox) = (img_path.to_path_buf(), bbox.clone());
        let res = tokio::task::spawn_blocking( move || render_mosaic_snapshot( &dir, &bbox, quality, &path)).await
            .map_err( |e| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        match res {
            Ok(Some((grid, sources))) => Ok( SnapshotImage { grid: Box::new( grid), sources, tone: None }),
            Ok(None) => Err( (StatusCode::NOT_FOUND, format!("capture area is outside of the {} mosaic of this overpass", self.sensor))),
            Err(e) => Err( (StatusCode::INTERNAL_SERVER_ERROR, format!("rendering snapshot failed: {e}")))
        }
    }
}

/// create the snapshot image `img_path` (JPEG) of `bbox` from the latest version of the mosaic in `mosaic_dir`. Returns
/// the image grid and the tiles that overlap it, or `None` if `bbox` is outside of the mosaic. This is a blocking call
pub fn render_mosaic_snapshot (mosaic_dir: &Path, bbox: &GeoRect, quality: u8, img_path: &Path)->Result<Option<(GeoSnapshotGrid,Vec<String>)>> {
    // the mosaic actor might replace the version we found by a new one (removing the old files) - just retry
    let mut last_err = None;
    for _ in 0..3 {
        let Some((_, gti)) = find_latest_mosaic( mosaic_dir) else { return Err( op_failed!("no mosaic in {mosaic_dir:?}")) };
        match render_gti_window( &gti, bbox, quality, img_path) {
            Ok(None) => return Ok(None),
            Ok(Some(grid)) => return Ok( Some( (grid, overlapping_tiles( mosaic_dir, &grid)))),
            Err(e) => { if gti.is_file() { return Err(e) } else { last_err = Some(e) } } // only retry if the version is gone
        }
    }
    Err( last_err.unwrap_or_else( || op_failed!("no mosaic in {mosaic_dir:?}")))
}

fn render_gti_window (gti: &Path, bbox: &GeoRect, quality: u8, img_path: &Path)->Result<Option<GeoSnapshotGrid>> {
    let info = read_raster_info( gti)?;
    let Some((grid, x0, y0)) = GeoSnapshotGrid::window( &info.grid.geo_transform, info.grid.width, info.grid.height, bbox) else { return Ok(None) };

    let rgba = read_raster_window::<u8>( gti, &[1,2,3,4], x0, y0, grid.width, grid.height)?;
    let mut bands: Vec<Vec<u8>> = rgba.bands;
    let alpha = bands.pop().ok_or_else( || op_failed!("no alpha band in {gti:?}"))?;
    for band in bands.iter_mut() { // pixels without data are black (as in Sentinel-2 snapshots)
        for (v, a) in band.iter_mut().zip( alpha.iter()) { if *a == 0 { *v = 0 } }
    }

    let image_grid = GeoGrid { width: grid.width, height: grid.height, geo_transform: grid.geo_transform(), crs: Some( Crs::WGS84) };
    let raster = Raster::from_bands( image_grid, bands, None)?;
    write_raster( img_path, &raster, &WriteOptions::new( RasterFormat::Jpeg).with_quality( quality))?;

    let aux = PathBuf::from( format!("{}.aux.xml", img_path.display())); // geo-referencing is in our metadata
    if aux.is_file() { let _ = std::fs::remove_file( aux); }
    Ok( Some( grid))
}

/// the ids (file stems) of the mosaic tiles that overlap `grid`
fn overlapping_tiles (mosaic_dir: &Path, grid: &GeoSnapshotGrid)->Vec<String> {
    let mut ids = Vec::new();
    for path in get_tile_paths( mosaic_dir).unwrap_or_default() {
        let Ok(info) = read_raster_info( &path) else { continue };
        let (w, s, e, n) = info.grid.bounds();
        if w < grid.east() && e > grid.west && s < grid.north && n > grid.south() {
            if let Some(id) = path.file_stem().and_then( |s| s.to_str()) { ids.push( id.to_string()) }
        }
    }
    ids
}
