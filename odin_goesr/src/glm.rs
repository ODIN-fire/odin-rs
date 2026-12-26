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

//! support for the GOES-R Geostationary Lightning Mapper (GLM) `GLM-L2-LCFA` product (Lightning Cluster Filter
//! Algorithm), which is published as NetCDF-4 files on the NOAA AWS S3 buckets (`noaa-goes18`, `noaa-goes19`, ..)
//! under `GLM-L2-LCFA/<year>/<day-of-year>/<hour>/`.
//!
//! Each file covers a contiguous 20 sec interval (the end time of a file is the start time of the next one). The data
//! is a hierarchy of *events* (single pixel detections with 2ms integration time), *groups* (simultaneous events in
//! adjacent pixels) and *flashes* (groups that are close in space and time). A flash is only written once it is
//! complete, i.e. it is reported exactly once in the file in which it ended. Events of such a flash can therefore
//! precede the file start time by a few seconds, but files never overlap and can just be concatenated.
//!
//! GLM data is not suited to derive ground strike points (it observes the cloud top and does not discriminate between
//! intra-cloud and cloud-to-ground flashes). The main derived product is the *Flash Extent Density* (FED): the number
//! of flashes whose footprint covers a grid cell within a given time window (NOAA uses 1min and 5min windows on the
//! 2km ABI fixed grid). Here we use a regular lat/lon grid and approximate the footprint of each event by a square of
//! the (view angle dependent) GLM pixel size, which avoids the GLM pixel corner lookup tables used by NOAA.

use std::{collections::{HashMap, VecDeque}, fmt::Write as _, path::{Path, PathBuf}, sync::Arc, time::Duration};
use chrono::{DateTime, Datelike, NaiveDateTime, TimeDelta, Timelike, Utc};
use serde::{Deserialize, Serialize};
use tokio::task::{AbortHandle, JoinHandle};

use odin_actor::prelude::*;
use odin_actor::{error, warn, info, debug};
use odin_common::{
    geo::GeoRect,
    datetime::deserialize_duration,
    fname::FilenameBuilder,
    s3::{S3Client, create_s3_client, get_s3_object_bytes, list_s3_objects}
};
use odin_gdal::{
    self,
    gdal::{
        cpl::CslStringList,
        raster::{Buffer, Group, MDArray, RasterCreationOptions},
        vsi::{create_mem_file, unlink_mem_file},
        Dataset, DatasetOptions, DriverManager, GdalOpenFlags,
        spatial_ref::SpatialRef
    }
};

use crate::{Result, misc_error, parse_goesr_dtg};

/// GLM pixel size at nadir \[km\]
pub const GLM_NADIR_PIXEL_KM: f64 = 8.0;

/// ratio of max (edge of field of view) and nadir GLM pixel size (~14km / 8km)
pub const GLM_MAX_PIXEL_RATIO: f64 = 1.75;

/// default FED grid cell size \[deg\] (~2km in latitude, comparable to the 2km ABI fixed grid used by NOAA)
pub const DEFAULT_FED_CELL_DEG: f64 = 0.02;

/// default Gaussian smoothing sigma \[km\] of published FED frames
pub const DEFAULT_FED_SMOOTH_KM: f64 = 2.5;

const KM_PER_DEG: f64 = 111.195;

const EARTH_RADIUS_KM: f64 = 6371.0;
const GEO_HEIGHT_KM: f64 = 35786.0;

/* #region GLM flash data ******************************************************************************************/

/// a single GLM flash (all values from the L2 product)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GlmFlash {
    pub id: u16,             // product unique flash id (only unique within a file)
    pub start: DateTime<Utc>, // time of first constituent event
    pub end: DateTime<Utc>,   // time of last constituent event
    pub lat: f32,            // energy weighted centroid [deg]
    pub lon: f32,            // energy weighted centroid [deg]
    pub area_km2: f32,       // area covered by pixels with at least one constituent event
    pub energy_fj: f32,      // radiant energy [fJ]
    pub quality: u16,        // 0: good, 1: events out of time order, 3: event count exceeds threshold, 5: duration exceeds threshold
}

impl GlmFlash {
    pub fn is_good (&self)->bool { self.quality == 0 }

    pub fn duration (&self)->TimeDelta { self.end - self.start }
}

/// the events of all flashes in a file (column store), together with the index of their parent flash
#[derive(Debug, Clone, Default)]
pub struct GlmEvents {
    pub lat: Vec<f32>,
    pub lon: Vec<f32>,
    pub flash_idx: Vec<u32>, // index into GlmData.flashes
}

impl GlmEvents {
    pub fn len (&self)->usize { self.lat.len() }
    pub fn is_empty (&self)->bool { self.lat.is_empty() }
}

/// the relevant contents of a single GLM-L2-LCFA file
#[derive(Debug, Clone)]
pub struct GlmData {
    pub platform: String,     // e.g. "G19"
    pub start: DateTime<Utc>, // time_coverage_start
    pub end: DateTime<Utc>,   // time_coverage_end
    pub sub_lon: f64,         // nominal satellite sub-point longitude [deg]
    pub flashes: Vec<GlmFlash>,
    pub events: GlmEvents,    // events sorted by flash (in order of appearance in file)
    pub n_groups: usize,
}

impl GlmData {
    /// return a copy that only contains flashes (and their events) that satisfy the given predicate
    pub fn filtered<F> (&self, pred: F)->GlmData where F: Fn(&GlmFlash)->bool {
        let mut idx_map: Vec<Option<u32>> = vec![None; self.flashes.len()];
        let mut flashes = Vec::with_capacity( self.flashes.len());
        for (i,f) in self.flashes.iter().enumerate() {
            if pred(f) {
                idx_map[i] = Some(flashes.len() as u32);
                flashes.push( f.clone());
            }
        }

        let mut events = GlmEvents::default();
        for i in 0..self.events.len() {
            if let Some(fi) = idx_map[ self.events.flash_idx[i] as usize] {
                events.lat.push( self.events.lat[i]);
                events.lon.push( self.events.lon[i]);
                events.flash_idx.push( fi);
            }
        }

        GlmData { platform: self.platform.clone(), start: self.start, end: self.end, sub_lon: self.sub_lon, flashes, events, n_groups: self.n_groups }
    }

    /// only keep flashes with good quality and a centroid inside of the optional bbox
    pub fn filtered_by (&self, bbox: Option<&GeoRect>, good_only: bool)->GlmData {
        let bounds = bbox.map(|r| r.to_wsen_degrees());
        self.filtered( |f| {
            (!good_only || f.is_good()) &&
            bounds.map_or( true, |[w,s,e,n]| { let (lat,lon) = (f.lat as f64, f.lon as f64); lon >= w && lon <= e && lat >= s && lat <= n })
        })
    }
}

/// read a GLM-L2-LCFA NetCDF file
pub fn read_glm_file (path: impl AsRef<Path>)->Result<GlmData> {
    let path = path.as_ref();
    let opts = DatasetOptions { open_flags: GdalOpenFlags::GDAL_OF_MULTIDIM_RASTER, ..Default::default() };
    let ds = Dataset::open_ex( path, opts)?;
    let root = ds.root_group()?;
    read_glm_group( &root).map_err(|e| misc_error( format!("failed to read GLM file {path:?}: {e}")))
}

/// read GLM-L2-LCFA NetCDF data from memory (e.g. as retrieved from S3). The `name` is only used to create a unique
/// GDAL memory file name and should be the S3 object (file) name
pub fn read_glm_bytes (name: &str, data: Vec<u8>)->Result<GlmData> {
    odin_gdal::silence_hdf5_current_thread(); // TODO - remove hack when GDAL NetCDF driver is updated
    let mem_path = format!("/vsimem/{name}");
    create_mem_file( &mem_path, data)?;
    let res = read_glm_file( &mem_path);
    let _ = unlink_mem_file( &mem_path);
    res
}

fn read_glm_group (root: &Group)->Result<GlmData> {
    let platform = root.attribute("platform_ID")?.read_as_string();
    let start = parse_dtg( &root.attribute("time_coverage_start")?.read_as_string())?;
    let end = parse_dtg( &root.attribute("time_coverage_end")?.read_as_string())?;
    let sub_lon = read_scalar( root, "nominal_satellite_subpoint_lon")?;

    //--- flashes
    let flash_id: Vec<u16> = read_raw( root, "flash_id")?;
    let flash_lat: Vec<f32> = read_raw( root, "flash_lat")?;
    let flash_lon: Vec<f32> = read_raw( root, "flash_lon")?;
    let flash_area = read_scaled( root, "flash_area")?;
    let flash_energy = read_scaled( root, "flash_energy")?;
    let flash_quality: Vec<u16> = read_raw( root, "flash_quality_flag")?;
    let (t_first, base) = read_time_offsets( root, "flash_time_offset_of_first_event")?;
    let (t_last, _) = read_time_offsets( root, "flash_time_offset_of_last_event")?;

    let n_flashes = flash_id.len();
    let mut flashes = Vec::with_capacity( n_flashes);
    let mut flash_map: HashMap<u16,u32> = HashMap::with_capacity( n_flashes);
    for i in 0..n_flashes {
        flash_map.insert( flash_id[i], i as u32);
        flashes.push( GlmFlash {
            id: flash_id[i],
            start: base + secs_to_delta( t_first[i]),
            end: base + secs_to_delta( t_last[i]),
            lat: flash_lat[i],
            lon: flash_lon[i],
            area_km2: (flash_area[i] * 1e-6) as f32,
            energy_fj: (flash_energy[i] * 1e15) as f32,
            quality: flash_quality[i],
        });
    }

    //--- groups (only needed to map events to flashes)
    let group_id: Vec<u32> = read_raw( root, "group_id")?;
    let group_parent: Vec<u16> = read_raw( root, "group_parent_flash_id")?;
    let n_groups = group_id.len();
    let mut group_map: HashMap<u32,u32> = HashMap::with_capacity( n_groups);
    for i in 0..n_groups {
        if let Some(fi) = flash_map.get( &group_parent[i]) {
            group_map.insert( group_id[i], *fi);
        }
    }

    //--- events
    let event_lat = read_scaled( root, "event_lat")?;
    let event_lon = read_scaled( root, "event_lon")?;
    let event_parent: Vec<u32> = read_raw( root, "event_parent_group_id")?;
    let n_events = event_lat.len();
    let mut events = GlmEvents {
        lat: Vec::with_capacity( n_events), lon: Vec::with_capacity( n_events), flash_idx: Vec::with_capacity( n_events)
    };
    for i in 0..n_events {
        if let Some(fi) = group_map.get( &event_parent[i]) {
            events.lat.push( event_lat[i] as f32);
            events.lon.push( event_lon[i] as f32);
            events.flash_idx.push( *fi);
        }
    }

    Ok( GlmData { platform, start, end, sub_lon, flashes, events, n_groups } )
}

fn open_array<'a> (root: &'a Group, name: &str)->Result<MDArray<'a>> {
    Ok( root.open_md_array( name, CslStringList::new())? )
}

/// read the raw (unscaled) values of a 1-dim array. Note that GDAL already handles `_Unsigned`
fn read_raw<T: Copy + odin_gdal::gdal::raster::GdalType> (root: &Group, name: &str)->Result<Vec<T>> {
    let a = open_array( root, name)?;
    let n = a.num_elements() as usize;
    if n == 0 { return Ok( Vec::new()) }
    Ok( a.read_as::<T>( vec![0], vec![n])? )
}

fn scale_offset (a: &MDArray)->(f64,f64) {
    let scale = a.attribute("scale_factor").map( |a| a.read_as_f64()).unwrap_or(1.0);
    let offset = a.attribute("add_offset").map( |a| a.read_as_f64()).unwrap_or(0.0);
    (scale, offset)
}

/// read the physical values of a 1-dim array (with `scale_factor` and `add_offset` applied)
fn read_scaled (root: &Group, name: &str)->Result<Vec<f64>> {
    let a = open_array( root, name)?;
    let n = a.num_elements() as usize;
    if n == 0 { return Ok( Vec::new()) }
    let (scale, offset) = scale_offset( &a);
    let mut v: Vec<f64> = a.read_as::<f64>( vec![0], vec![n])?;
    for x in v.iter_mut() { *x = *x * scale + offset; }
    Ok(v)
}

fn read_scalar (root: &Group, name: &str)->Result<f64> {
    let a = open_array( root, name)?;
    let (scale, offset) = scale_offset( &a);
    let v: Vec<f64> = a.read_as::<f64>( vec![], vec![])?;
    v.first().map( |x| x * scale + offset).ok_or_else( || misc_error( format!("no value for {name}")))
}

/// read time offsets [sec] together with their base time (which is encoded in the CF `units` attribute, e.g.
/// "seconds since 2026-08-21 19:00:40.000")
fn read_time_offsets (root: &Group, name: &str)->Result<(Vec<f64>,DateTime<Utc>)> {
    let a = open_array( root, name)?;
    let units = a.attribute("units")?.read_as_string();
    let base = parse_cf_time_base( &units)?;
    Ok( (read_scaled( root, name)?, base) )
}

pub fn parse_cf_time_base (units: &str)->Result<DateTime<Utc>> {
    let s = units.strip_prefix("seconds since ").ok_or_else( || misc_error( format!("unsupported time units '{units}'")))?;
    let ndt = NaiveDateTime::parse_from_str( s.trim(), "%Y-%m-%d %H:%M:%S%.f")
        .map_err( |e| misc_error( format!("invalid time base '{s}': {e}")))?;
    Ok( ndt.and_utc() )
}

fn parse_dtg (s: &str)->Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339( s.trim())
        .map( |dt| dt.with_timezone( &Utc))
        .map_err( |e| misc_error( format!("invalid time '{s}': {e}")))
}

fn secs_to_delta (secs: f64)->TimeDelta {
    TimeDelta::microseconds( (secs * 1e6).round() as i64)
}

/* #endregion GLM flash data */

/* #region flash extent density ************************************************************************************/

/// side length \[km\] of the (square) approximation of a GLM pixel footprint at the given location. The GLM pixel size
/// grows from 8km at nadir to ~14km at the edge of the field of view. We scale the nadir size with the slant range
/// and use the geometric mean of the foreshortened (radial) and unaffected (tangential) pixel dimensions. Since the
/// GLM focal plane uses a variable pixel pitch (to limit the ground pixel size) we cap the result at 14/8 of the
/// nadir size
pub fn glm_pixel_size_km (lat: f64, lon: f64, sub_lon: f64, nadir_km: f64)->f64 {
    let r = EARTH_RADIUS_KM;
    let rs = r + GEO_HEIGHT_KM;
    let cos_gamma = lat.to_radians().cos() * (lon - sub_lon).to_radians().cos(); // central angle to sub-point
    let range = (r*r + rs*rs - 2.0*r*rs*cos_gamma).sqrt();
    let sin_gamma = (1.0 - cos_gamma*cos_gamma).max(0.0).sqrt();
    let sin_vza = (rs * sin_gamma / range).min(1.0);
    let cos_vza = (1.0 - sin_vza*sin_vza).sqrt().max(0.2); // avoid blowing up at the limb

    (nadir_km * (range / GEO_HEIGHT_KM) / cos_vza.sqrt()).min( nadir_km * GLM_MAX_PIXEL_RATIO)
}

/// a single non-zero FED cell
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FedCell {
    pub idx: u32,   // row major cell index (row 0 is north)
    pub count: u16,
}

/// a regular lat/lon Flash Extent Density grid (row 0 is the northern most row)
#[derive(Debug, Clone)]
pub struct FedGrid {
    pub west: f64,
    pub north: f64,
    pub cell_deg: f64,
    pub width: usize,
    pub height: usize,
    pub counts: Vec<u16>,
    pub n_flashes: usize, // number of flashes that contributed

    stamp: Vec<u32>, // last flash serial (+1) that incremented a cell - to count each flash only once per cell
    serial: u32,
}

impl FedGrid {
    pub fn new (bbox: &GeoRect, cell_deg: f64)->Self {
        let [w,s,e,n] = bbox.to_wsen_degrees();
        let width = ((e - w) / cell_deg).ceil().max(1.0) as usize;
        let height = ((n - s) / cell_deg).ceil().max(1.0) as usize;
        let len = width * height;
        FedGrid { west: w, north: n, cell_deg, width, height, counts: vec![0; len], n_flashes: 0, stamp: vec![0; len], serial: 0 }
    }

    pub fn clear (&mut self) {
        self.counts.fill(0);
        self.stamp.fill(0);
        self.serial = 0;
        self.n_flashes = 0;
    }

    pub fn len (&self)->usize { self.counts.len() }

    pub fn east (&self)->f64 { self.west + self.width as f64 * self.cell_deg }
    pub fn south (&self)->f64 { self.north - self.height as f64 * self.cell_deg }

    /// GDAL geo transform (EPSG:4326)
    pub fn geo_transform (&self)->[f64;6] { [self.west, self.cell_deg, 0.0, self.north, 0.0, -self.cell_deg] }

    pub fn max_count (&self)->u16 { self.counts.iter().copied().max().unwrap_or(0) }

    pub fn non_zero_count (&self)->usize { self.counts.iter().filter( |c| **c > 0).count() }

    /// add all flashes of the given GLM data (the caller is responsible for filtering). Each flash increments each cell
    /// that is covered by the footprint of at least one of its events by one
    pub fn add_glm_data (&mut self, data: &GlmData, nadir_km: f64) {
        let ev = &data.events;
        let n = data.flashes.len();
        let mut contributed = vec![false; n];

        // events are not necessarily grouped by flash - use a unique serial per flash to mark cells
        let base_serial = self.serial;
        for i in 0..ev.len() {
            let fi = ev.flash_idx[i] as usize;
            if self.add_event( ev.lat[i] as f64, ev.lon[i] as f64, data.sub_lon, nadir_km, base_serial + fi as u32 + 1) {
                contributed[fi] = true;
            }
        }
        self.serial += n as u32;
        self.n_flashes += contributed.iter().filter( |c| **c).count();
    }

    // returns true if any cell was incremented
    fn add_event (&mut self, lat: f64, lon: f64, sub_lon: f64, nadir_km: f64, serial: u32)->bool {
        let size_km = glm_pixel_size_km( lat, lon, sub_lon, nadir_km);
        let dlat = 0.5 * size_km / KM_PER_DEG;
        let dlon = dlat / lat.to_radians().cos().max(0.01);

        // cells whose center is inside of the footprint square
        let c = self.cell_deg;
        let col0 = (((lon - dlon - self.west) / c) - 0.5).ceil().max(0.0) as i64;
        let col1 = (((lon + dlon - self.west) / c) - 0.5).floor().min( self.width as f64 - 1.0) as i64;
        let row0 = (((self.north - (lat + dlat)) / c) - 0.5).ceil().max(0.0) as i64;
        let row1 = (((self.north - (lat - dlat)) / c) - 0.5).floor().min( self.height as f64 - 1.0) as i64;

        let mut incremented = false;
        for row in row0..=row1 {
            let base = row as usize * self.width;
            for col in col0..=col1 {
                let idx = base + col as usize;
                if self.stamp[idx] != serial {
                    self.stamp[idx] = serial;
                    self.counts[idx] = self.counts[idx].saturating_add(1);
                    incremented = true;
                }
            }
        }
        incremented
    }

    /// the non-zero cells of this grid (which is typically a small fraction since lightning is sparse)
    pub fn sparse_cells (&self)->Vec<FedCell> {
        self.counts.iter().enumerate()
            .filter( |(_,c)| **c > 0)
            .map( |(i,c)| FedCell { idx: i as u32, count: *c })
            .collect()
    }

    /// add (accumulate) sparse cells, e.g. from a FED grid of another time interval
    pub fn add_sparse (&mut self, cells: &[FedCell]) {
        for c in cells { let v = &mut self.counts[c.idx as usize]; *v = v.saturating_add( c.count); }
    }

    /// subtract sparse cells that were previously added (e.g. when they drop out of the accumulation window)
    pub fn sub_sparse (&mut self, cells: &[FedCell]) {
        for c in cells { let v = &mut self.counts[c.idx as usize]; *v = v.saturating_sub( c.count); }
    }

    /// save as single band UInt16 GeoTIFF (EPSG:4326), e.g. for visual inspection with GIS tools
    pub fn save_as_geotiff (&self, path: impl AsRef<Path>)->Result<()> {
        let driver = DriverManager::get_driver_by_name( "GTiff")?;
        let mut ds = driver.create_with_band_type::<u16,_>( path.as_ref(), self.width, self.height, 1)?;
        ds.set_geo_transform( &self.geo_transform())?;
        ds.set_spatial_ref( &SpatialRef::from_epsg( 4326)?)?;
        let mut band = ds.rasterband(1)?;
        band.set_no_data_value( Some(0.0))?;
        let mut buf = Buffer::new( (self.width, self.height), self.counts.clone());
        band.write( (0,0), (self.width, self.height), &mut buf)?;
        Ok(())
    }

    /// the counts clipped to 255 (row 0 is north), e.g. to create 8bit greyscale images
    pub fn to_u8 (&self)->Vec<u8> {
        self.counts.iter().map( |c| (*c).min(255) as u8).collect()
    }

    /// the Gaussian smoothed counts (rounded and clipped to 255, row 0 is north). This is used for display purposes
    /// to remove the blocky appearance of the GLM pixel footprints. `sigma_km` <= 0 returns the unsmoothed counts.
    /// Only the area around non-zero cells is processed
    pub fn to_smoothed_u8 (&self, sigma_km: f64)->Vec<u8> {
        self.to_smoothed_u8_with( sigma_km, |v| v.round().min(255.0) as u8)
    }

    /// the Gaussian smoothed counts encoded with [`fed_sqrt_encode`], which has sub-flash resolution for low counts.
    /// This is the format of published FED frames (smoothed counts are interpolated by clients, and integer
    /// quantization would show as steps at low color thresholds)
    pub fn to_smoothed_sqrt_u8 (&self, sigma_km: f64)->Vec<u8> {
        self.to_smoothed_u8_with( sigma_km, fed_sqrt_encode)
    }

    /// Gaussian smoothed counts with explicit encoding of (smoothed) count values into u8 (0.0 has to map to 0)
    pub fn to_smoothed_u8_with (&self, sigma_km: f64, encode: impl Fn(f32)->u8)->Vec<u8> {
        if !(sigma_km > 0.0) { return self.counts.iter().map( |c| encode( *c as f32)).collect() }

        let (w, h) = (self.width, self.height);
        let mut out = vec![0u8; w * h];

        // bounds of non-zero cells
        let (mut r0, mut r1, mut c0, mut c1) = (usize::MAX, 0, usize::MAX, 0);
        for r in 0..h {
            let row = &self.counts[r*w..(r+1)*w];
            if let Some(a) = row.iter().position( |c| *c > 0) {
                let b = row.iter().rposition( |c| *c > 0).unwrap();
                r0 = r0.min(r); r1 = r; c0 = c0.min(a); c1 = c1.max(b);
            }
        }
        if r0 == usize::MAX { return out } // no data

        let sigma_lat = sigma_km / KM_PER_DEG / self.cell_deg; // [cells]
        let row_lat = |r: usize| self.north - (r as f64 + 0.5) * self.cell_deg;
        let cos_lat = |r: usize| row_lat(r).to_radians().cos().max(0.01);

        // horizontal pass over the rows with data (longitude sigma depends on row latitude)
        let rx_max = (r0..=r1).map( |r| gaussian_radius( sigma_lat / cos_lat(r))).max().unwrap_or(1);
        let ca = c0.saturating_sub( rx_max);
        let cb = (c1 + rx_max).min( w - 1);
        let tw = cb - ca + 1;
        let th = r1 - r0 + 1;
        let mut tmp = vec![0f32; tw * th];

        for r in r0..=r1 {
            let src = &self.counts[r*w..(r+1)*w];
            if src[c0..=c1].iter().all( |c| *c == 0) { continue }
            let k = gaussian_kernel( sigma_lat / cos_lat(r));
            let rk = (k.len() / 2) as isize;
            let dst = &mut tmp[(r-r0)*tw..(r-r0+1)*tw];
            for c in c0..=c1 {
                let v = src[c];
                if v == 0 { continue }
                let v = v as f32;
                for (i, kv) in k.iter().enumerate() {
                    let cc = c as isize + i as isize - rk;
                    if cc >= ca as isize && cc <= cb as isize { dst[cc as usize - ca] += v * kv; }
                }
            }
        }

        // vertical pass into the output rows (fixed latitude sigma)
        let k = gaussian_kernel( sigma_lat);
        let rk = k.len() / 2;
        let ra = r0.saturating_sub( rk);
        let rb = (r1 + rk).min( h - 1);
        let mut acc = vec![0f32; tw];
        for r in ra..=rb {
            acc.fill(0.0);
            for (i, kv) in k.iter().enumerate() {
                let rs = r as isize + i as isize - rk as isize;
                if rs < r0 as isize || rs > r1 as isize { continue }
                let src = &tmp[(rs as usize - r0)*tw..(rs as usize - r0 + 1)*tw];
                for (a, s) in acc.iter_mut().zip( src) { *a += s * kv; }
            }
            let dst = &mut out[r*w + ca..r*w + cb + 1];
            for (d, a) in dst.iter_mut().zip( &acc) { *d = encode( *a); }
        }

        out
    }
}

/// encoding name of [`fed_sqrt_encode`] pixel values in published FED frames
pub const FED_ENCODING_SQRT16: &str = "sqrt16";

/// scale factor of the square root encoding of FED counts in published frames
pub const FED_SQRT_SCALE: f32 = 16.0;

/// smoothed counts below this value are encoded as 0 (they are well below meaningful color thresholds and the smoothing
/// tails would otherwise significantly increase the PNG size)
pub const FED_MIN_ENCODED_COUNT: f32 = 0.25;

/// encode a (smoothed) FED count as `round(16 * sqrt(count))`, clipped to 255. This has a resolution of 1/16 flash
/// around 1 flash and covers counts up to ~254. Clients decode with `count = (v / 16)²`. Counts below
/// [`FED_MIN_ENCODED_COUNT`] are encoded as 0
pub fn fed_sqrt_encode (count: f32)->u8 {
    if count < FED_MIN_ENCODED_COUNT { return 0 }
    (FED_SQRT_SCALE * count.max(0.0).sqrt()).round().min(255.0) as u8
}

/// inverse of [`fed_sqrt_encode`]
pub fn fed_sqrt_decode (v: u8)->f32 {
    let x = v as f32 / FED_SQRT_SCALE;
    x * x
}

fn gaussian_radius (sigma: f64)->usize { (3.0 * sigma).ceil().max(1.0) as usize }

/// normalized 1D Gaussian kernel with 3 sigma radius
fn gaussian_kernel (sigma: f64)->Vec<f32> {
    let r = gaussian_radius( sigma) as isize;
    let s = sigma.max(1e-3);
    let mut k: Vec<f32> = (-r..=r).map( |i| (-0.5 * (i as f64 / s).powi(2)).exp() as f32).collect();
    let sum: f32 = k.iter().sum();
    k.iter_mut().for_each( |v| *v /= sum);
    k
}

/// save 8bit greyscale cell values (row 0 is north) as PNG
pub fn save_u8_png (path: impl AsRef<Path>, width: usize, height: usize, data: Vec<u8>)->Result<()> {
    let path = path.as_ref();
    let mem = DriverManager::get_driver_by_name( "MEM")?;
    let mut ds = mem.create_with_band_type::<u8,_>( "", width, height, 1)?;
    let mut band = ds.rasterband(1)?;
    let mut buf = Buffer::new( (width, height), data);
    band.write( (0,0), (width, height), &mut buf)?;

    // write to a temp file first so that clients never see partial images
    let tmp_path = path.with_extension("tmp");
    let png = DriverManager::get_driver_by_name( "PNG")?;
    ds.create_copy( &png, &tmp_path, &RasterCreationOptions::from_iter( ["ZLEVEL=6"]))?;
    std::fs::rename( &tmp_path, path)?;
    let _ = std::fs::remove_file( tmp_path.with_extension("tmp.aux.xml")); // GDAL PAM side car (if any)
    Ok(())
}

/* #endregion flash extent density */

/* #region config ****************************************************************************************************/

/// the S3 source of a satellite's GLM data
#[derive(Serialize,Deserialize,Debug,Clone)]
pub struct GlmSatConfig {
    pub sat_id: u32,       // SATCAT number (e.g. 60133 for GOES-19)
    pub s3_region: String, // e.g. "us-east-1"
    pub bucket: String,    // e.g. "noaa-goes19"
}

impl GlmSatConfig {
    /// short satellite name from the bucket name (e.g. "G19" for "noaa-goes19")
    pub fn name (&self)->String {
        format!("G{}", self.bucket.trim_start_matches( |c: char| !c.is_ascii_digit()))
    }
}

/// configuration of the GoesrGlmActor
#[derive(Serialize,Deserialize,Debug,Clone)]
pub struct GoesrGlmActorConfig {
    pub satellites: Vec<GlmSatConfig>,

    /// area of interest for flashes and FED grid. This is required since it determines the FED grid size (memory)
    pub bbox: GeoRect,

    /// only use flashes with good quality flags
    pub good_only: bool,

    /// S3 polling interval (GLM files cover 20sec)
    #[serde(deserialize_with="deserialize_duration")]
    pub poll_interval: Duration,

    /// how far back we retrieve GLM files on start
    #[serde(deserialize_with="deserialize_duration")]
    pub init_duration: Duration,

    /// FED accumulation window (NOAA uses 1min and 5min)
    #[serde(deserialize_with="deserialize_duration")]
    pub fed_window: Duration,

    /// FED grid cell size \[deg\]
    pub fed_cell_deg: f64,

    /// GLM pixel size at nadir \[km\] for event footprints
    #[serde(default="default_nadir_pixel_km")]
    pub nadir_pixel_km: f64,

    /// Gaussian smoothing (sigma) \[km\] of published FED frames to avoid blocky GLM pixel footprints (0: no smoothing)
    #[serde(default="default_fed_smooth_km")]
    pub fed_smooth_km: f64,

    /// interval at which we publish new FED frames
    #[serde(deserialize_with="deserialize_duration")]
    pub fed_update_interval: Duration,

    /// interval at which we publish new flash batches
    #[serde(deserialize_with="deserialize_duration")]
    pub flash_update_interval: Duration,

    /// number of FED frames we keep per satellite
    pub max_frames: usize,

    /// how long we keep flash batches (should be at least the client flash fade time)
    #[serde(deserialize_with="deserialize_duration")]
    pub flash_history: Duration,
}

fn default_nadir_pixel_km ()->f64 { GLM_NADIR_PIXEL_KM }
fn default_fed_smooth_km ()->f64 { DEFAULT_FED_SMOOTH_KM }

/* #endregion config */

/* #region store *****************************************************************************************************/

/// a published FED frame (PNG with 8bit encoded and smoothed flash counts per cell, row 0 is north)
#[derive(Serialize,Debug,Clone)]
#[serde(rename_all="camelCase")]
pub struct GlmFedFrame {
    pub sat_id: u32,
    pub sat: String,
    #[serde(serialize_with="odin_common::datetime::ser_epoch_millis")]
    pub date: DateTime<Utc>, // end of accumulation window
    pub window: u64,         // accumulation window [sec]
    pub n_flashes: usize,
    pub max_count: u16,      // max flashes per (unsmoothed) cell (can be > 255)
    pub encoding: String,    // pixel value encoding: "sqrt16" (count = (v/16)²) or "linear" (count = v)
    pub bbox: [f64;4],       // west, south, east, north of the grid [deg]
    pub file: String,
    #[serde(skip)]
    pub path: PathBuf,
}

/// a published batch of flashes (JSON file)
#[derive(Serialize,Debug,Clone)]
#[serde(rename_all="camelCase")]
pub struct GlmFlashBatch {
    pub sat_id: u32,
    pub sat: String,
    #[serde(serialize_with="odin_common::datetime::ser_epoch_millis")]
    pub start: DateTime<Utc>,
    #[serde(serialize_with="odin_common::datetime::ser_epoch_millis")]
    pub date: DateTime<Utc>, // end of covered interval
    pub n_flashes: usize,
    pub file: String,
    #[serde(skip)]
    pub path: PathBuf,
}

/// satellite info for clients
#[derive(Serialize,Debug,Clone)]
#[serde(rename_all="camelCase")]
pub struct GlmSatInfo {
    pub sat_id: u32,
    pub name: String,
}

/// the currently published FED frames and flash batches of all satellites (oldest first)
#[derive(Serialize,Debug,Default)]
#[serde(rename_all="camelCase")]
pub struct GlmStore {
    pub satellites: Vec<GlmSatInfo>,
    pub fed_frames: Vec<GlmFedFrame>,
    pub flash_batches: Vec<GlmFlashBatch>,
}

/// a change of the GlmStore
#[derive(Debug,Clone)]
pub enum GlmUpdate {
    Fed { added: GlmFedFrame, removed: Vec<GlmFedFrame> },
    Flashes { added: GlmFlashBatch, removed: Vec<GlmFlashBatch> },
}

impl GlmUpdate {
    /// websocket message type
    pub fn msg_type (&self)->&'static str {
        match self { Self::Fed{..} => "glmFedFrame", Self::Flashes{..} => "glmFlashBatch" }
    }

    pub fn json_value (&self)->serde_json::Value {
        match self {
            Self::Fed{added,removed} => serde_json::json!({ "added": added, "removed": removed.iter().map( |f| &f.file).collect::<Vec<_>>() }),
            Self::Flashes{added,removed} => serde_json::json!({ "added": added, "removed": removed.iter().map( |b| &b.file).collect::<Vec<_>>() }),
        }
    }

    pub fn removed_paths (&self)->Vec<&Path> {
        match self {
            Self::Fed{removed,..} => removed.iter().map( |f| f.path.as_path()).collect(),
            Self::Flashes{removed,..} => removed.iter().map( |b| b.path.as_path()).collect(),
        }
    }
}

impl GlmStore {
    /// add a FED frame, dropping the oldest ones of the same satellite above max_frames
    pub fn add_fed_frame (&mut self, frame: GlmFedFrame, max_frames: usize)->GlmUpdate {
        self.fed_frames.push( frame.clone());
        let n = self.fed_frames.iter().filter( |f| f.sat_id == frame.sat_id).count();
        let mut n_drop = n.saturating_sub( max_frames.max(1));
        let mut removed = Vec::new();
        self.fed_frames.retain( |f| {
            if n_drop > 0 && f.sat_id == frame.sat_id { n_drop -= 1; removed.push( f.clone()); false } else { true }
        });
        GlmUpdate::Fed { added: frame, removed }
    }

    /// add a flash batch, dropping batches of the same satellite that ended more than `history` before it
    pub fn add_flash_batch (&mut self, batch: GlmFlashBatch, history: Duration)->GlmUpdate {
        let cutoff = batch.date - TimeDelta::from_std( history).unwrap_or( TimeDelta::minutes(10));
        let mut removed = Vec::new();
        self.flash_batches.retain( |b| {
            if b.sat_id == batch.sat_id && b.date < cutoff { removed.push( b.clone()); false } else { true }
        });
        self.flash_batches.push( batch.clone());
        GlmUpdate::Flashes { added: batch, removed }
    }

    pub fn json_value (&self)->serde_json::Value {
        serde_json::to_value( self).unwrap_or( serde_json::Value::Null)
    }
}

/// file name of a FED frame, e.g. "glm_fed__G19__2026-08-21-190500z.png"
/// (see [ODIN filename convention](https://odin-fire.org/book/conventions.html))
pub fn fed_frame_file_name (sat: &str, date: &DateTime<Utc>)->String {
    FilenameBuilder::new().push_str( "glm_fed").push_str( sat).push_hmsz_dtg( date).finish( "png")
}

/// file name of a flash batch, e.g. "glm_flashes__G19__2026-08-21-190500z.json"
/// (see [ODIN filename convention](https://odin-fire.org/book/conventions.html))
pub fn flash_batch_file_name (sat: &str, date: &DateTime<Utc>)->String {
    FilenameBuilder::new().push_str( "glm_flashes").push_str( sat).push_hmsz_dtg( date).finish( "json")
}

/// compact JSON of a flash batch: `{"satId":..,"sat":..,"start":..,"date":..,"flashes":[[time,lat,lon,energy,area,duration],..]}`
/// with time as epoch millis of the first event, energy in fJ, area in km² and duration in millis
pub fn flash_batch_json<'a> (sat_id: u32, sat: &str, start: &DateTime<Utc>, date: &DateTime<Utc>, flashes: impl Iterator<Item=&'a GlmFlash>)->String {
    let mut s = format!(r#"{{"satId":{sat_id},"sat":"{sat}","start":{},"date":{},"flashes":["#, start.timestamp_millis(), date.timestamp_millis());
    for (i,f) in flashes.enumerate() {
        if i > 0 { s.push(','); }
        let _ = write!( s, "[{},{:.4},{:.4},{:.2},{:.0},{}]", f.start.timestamp_millis(), f.lat, f.lon, f.energy_fj, f.area_km2, f.duration().num_milliseconds());
    }
    s.push_str("]}");
    s
}

/* #endregion store */

/* #region GLM actor *************************************************************************************************/

/// the processed contents of a GLM file
#[derive(Debug)]
pub struct GlmFile {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub flashes: Vec<GlmFlash>,  // filtered by bbox and quality
    pub fed_cells: Vec<FedCell>, // FED contribution of this file
}

/// read GLM data, filter it and compute its FED contribution (blocking). `grid` is a re-usable scratch grid
pub fn process_glm_bytes (name: &str, data: Vec<u8>, bbox: &GeoRect, good_only: bool, nadir_km: f64, grid: &mut FedGrid)->Result<GlmFile> {
    let glm = read_glm_bytes( name, data)?.filtered_by( Some(bbox), good_only);
    grid.clear();
    grid.add_glm_data( &glm, nadir_km);
    Ok( GlmFile { start: glm.start, end: glm.end, flashes: glm.flashes, fed_cells: grid.sparse_cells() } )
}

//--- external messages
#[derive(Debug)] pub struct ExecGlmSnapshotAction( pub DynDataRefAction<GlmStore> );

//--- internal messages (from satellite tasks)
#[derive(Debug)] pub struct GlmFileAvailable { pub(crate) sat: usize, pub(crate) file: GlmFile }
#[derive(Debug)] pub struct GlmInitDone { pub(crate) sat: usize }

define_actor_msg_set! { pub GoesrGlmActorMsg = ExecGlmSnapshotAction | GlmFileAvailable | GlmInitDone }

const FED_TIMER: i64 = 1;
const FLASH_TIMER: i64 = 2;

#[derive(Default)]
struct GlmSatState {
    files: VecDeque<GlmFile>,              // oldest first
    last_frame: Option<DateTime<Utc>>,     // end of last published FED window
    last_batch: Option<DateTime<Utc>>,     // end of last published flash batch
}

/// actor that retrieves the GLM-L2-LCFA files of its satellites (one download task per satellite), and periodically
/// publishes FED frames (PNG) and flash batches (JSON) as files in its `file_dir`, which is served by the GoesrService.
/// Clients get notified about new files but only retrieve them if they display the respective satellite data
pub struct GoesrGlmActor<I,U> where I: DataRefAction<GlmStore>, U: DataRefAction<GlmUpdate> {
    config: Arc<GoesrGlmActorConfig>,
    file_dir: PathBuf,
    store: Option<GlmStore>,
    sats: Vec<GlmSatState>,
    grid: Option<FedGrid>, // accumulation grid
    tasks: Vec<JoinHandle<()>>,
    timers: Vec<AbortHandle>,
    init_action: I,   // executed once on start (with empty store)
    update_action: U, // executed for each new FED frame or flash batch
}

impl<I,U> GoesrGlmActor<I,U> where I: DataRefAction<GlmStore>, U: DataRefAction<GlmUpdate> {
    pub fn new (config: GoesrGlmActorConfig, init_action: I, update_action: U)->Self {
        Self::with_file_dir( config, default_glm_file_dir(), init_action, update_action)
    }

    pub fn with_file_dir (config: GoesrGlmActorConfig, file_dir: PathBuf, init_action: I, update_action: U)->Self {
        let sats = config.satellites.iter().map( |_| GlmSatState::default()).collect();
        GoesrGlmActor {
            config: Arc::new(config), file_dir, store: None, sats, grid: None, tasks: Vec::new(), timers: Vec::new(),
            init_action, update_action
        }
    }

    async fn start (&mut self, hself: ActorHandle<GoesrGlmActorMsg>)->Result<()> {
        let cfg = self.config.clone();
        if cfg.satellites.is_empty() { return Err( misc_error("no GLM satellites configured")) }
        if !(cfg.fed_cell_deg > 0.0) { return Err( misc_error( format!("invalid fed_cell_deg {}", cfg.fed_cell_deg))) }
        if !(cfg.fed_smooth_km >= 0.0) { return Err( misc_error( format!("invalid fed_smooth_km {}", cfg.fed_smooth_km))) }

        // we don't persist published files - they are re-created from the init_duration S3 files
        let _ = std::fs::remove_dir_all( &self.file_dir);
        std::fs::create_dir_all( &self.file_dir)?;

        let grid = FedGrid::new( &cfg.bbox, cfg.fed_cell_deg);
        info!("GLM FED grid {} x {} cells of {}°", grid.width, grid.height, grid.cell_deg);
        self.grid = Some(grid);

        let mut store = GlmStore::default();
        store.satellites = cfg.satellites.iter().map( |s| GlmSatInfo { sat_id: s.sat_id, name: s.name() }).collect();
        self.init_action.execute( &store).await;
        self.store = Some(store);

        let client = create_s3_client( &cfg.satellites[0].s3_region).await?;
        for (idx, sat) in cfg.satellites.iter().enumerate() {
            let task = spawn( &format!("glm-{}", sat.bucket), run_glm_sat( hself.clone(), idx, cfg.clone(), client.clone()))?;
            self.tasks.push( task);
        }

        self.timers.push( hself.start_repeat_timer( FED_TIMER, cfg.fed_update_interval, false)?);
        self.timers.push( hself.start_repeat_timer( FLASH_TIMER, cfg.flash_update_interval, false)?);
        Ok(())
    }

    fn add_file (&mut self, sat: usize, file: GlmFile) {
        let st = &mut self.sats[sat];
        if st.files.iter().any( |f| f.start == file.start) { return } // duplicate (e.g. re-processed file)
        let idx = st.files.iter().position( |f| f.start > file.start).unwrap_or( st.files.len());
        st.files.insert( idx, file);

        // drop files that are outside of the FED window and already published as flashes
        let newest = st.files.back().map( |f| f.end).unwrap();
        let window_start = newest - TimeDelta::from_std( self.config.fed_window).unwrap_or_default();
        while let Some(f) = st.files.front() {
            if f.end <= window_start && st.last_batch.map_or( false, |t| f.end <= t) { st.files.pop_front(); } else { break }
        }
    }

    async fn publish_fed_frame (&mut self, sat: usize) {
        let cfg = self.config.clone();
        let st = &mut self.sats[sat];
        let Some(end) = st.files.back().map( |f| f.end) else { return };
        if st.last_frame == Some(end) { return } // nothing new
        let Some(mut grid) = self.grid.take() else { return };

        let window_start = end - TimeDelta::from_std( cfg.fed_window).unwrap_or_default();
        grid.clear();
        let mut n_flashes = 0;
        for f in st.files.iter().filter( |f| f.start >= window_start) {
            grid.add_sparse( &f.fed_cells);
            n_flashes += f.flashes.len();
        }
        st.last_frame = Some(end);

        let sat_cfg = &cfg.satellites[sat];
        let sat_name = sat_cfg.name();
        let file = fed_frame_file_name( &sat_name, &end);
        let path = self.file_dir.join( &file);
        let frame = GlmFedFrame {
            sat_id: sat_cfg.sat_id, sat: sat_name, date: end, window: cfg.fed_window.as_secs(), n_flashes,
            max_count: grid.max_count(), encoding: FED_ENCODING_SQRT16.to_string(), bbox: [grid.west, grid.south(), grid.east(), grid.north], file, path: path.clone()
        };

        // smoothing and PNG encoding are compute intensive - move the grid into a blocking task and get it back
        let sigma_km = cfg.fed_smooth_km;
        let res = tokio::task::spawn_blocking( move || {
            let data = grid.to_smoothed_sqrt_u8( sigma_km);
            let res = save_u8_png( &path, grid.width, grid.height, data);
            (grid, res)
        }).await;
        let res = match res {
            Ok((grid, res)) => { self.grid = Some(grid); Ok(res) }
            Err(e) => { // grid is lost, re-create
                self.grid = Some( FedGrid::new( &cfg.bbox, cfg.fed_cell_deg));
                Err(e)
            }
        };
        match res {
            Ok(Ok(())) => {
                debug!("new GLM FED frame {}", frame.file);
                if let Some(store) = &mut self.store {
                    let update = store.add_fed_frame( frame, cfg.max_frames);
                    self.update_action.execute( &update).await;
                    remove_files( &update.removed_paths());
                }
            }
            Ok(Err(e)) => warn!("failed to save GLM FED frame {}: {e}", frame.file),
            Err(e) => warn!("GLM FED frame task failed: {e}"),
        }
    }

    async fn publish_flash_batch (&mut self, sat: usize) {
        let cfg = self.config.clone();
        let st = &mut self.sats[sat];
        let Some(end) = st.files.back().map( |f| f.end) else { return };
        if st.last_batch == Some(end) { return } // nothing new

        let new_files: Vec<&GlmFile> = st.files.iter().filter( |f| st.last_batch.map_or( true, |t| f.end > t)).collect();
        let start = new_files.first().map( |f| f.start).unwrap_or(end);
        let n_flashes: usize = new_files.iter().map( |f| f.flashes.len()).sum();
        let sat_cfg = &cfg.satellites[sat];
        let sat_name = sat_cfg.name();
        let json = flash_batch_json( sat_cfg.sat_id, &sat_name, &start, &end, new_files.iter().flat_map( |f| f.flashes.iter()));
        st.last_batch = Some(end);
        if n_flashes == 0 { return } // nothing to publish

        let file = flash_batch_file_name( &sat_name, &end);
        let path = self.file_dir.join( &file);
        let batch = GlmFlashBatch { sat_id: sat_cfg.sat_id, sat: sat_name, start, date: end, n_flashes, file, path: path.clone() };

        match write_file_atomic( &path, json.as_bytes()) {
            Ok(()) => {
                debug!("new GLM flash batch {} with {n_flashes} flashes", batch.file);
                if let Some(store) = &mut self.store {
                    let update = store.add_flash_batch( batch, cfg.flash_history);
                    self.update_action.execute( &update).await;
                    remove_files( &update.removed_paths());
                }
            }
            Err(e) => warn!("failed to save GLM flash batch {}: {e}", batch.file)
        }
    }
}

impl_actor! { match msg for Actor<GoesrGlmActor<I,U>, GoesrGlmActorMsg>
    where I: DataRefAction<GlmStore> + Send + Sync, U: DataRefAction<GlmUpdate> + Send + Sync
    as

    ExecGlmSnapshotAction => cont! {
        if let Some(store) = &self.store { msg.0.execute( store).await; }
    }

    GlmFileAvailable => cont! {
        self.add_file( msg.sat, msg.file);
    }

    GlmInitDone => cont! { // publish what we have right away
        self.publish_fed_frame( msg.sat).await;
        self.publish_flash_batch( msg.sat).await;
    }

    _Timer_ => cont! {
        for sat in 0..self.sats.len() {
            if msg.id == FED_TIMER { self.publish_fed_frame( sat).await; }
            else if msg.id == FLASH_TIMER { self.publish_flash_batch( sat).await; }
        }
    }

    _Start_ => cont! {
        let hself = self.hself.clone();
        if let Err(e) = self.start( hself).await {
            error!("failed to start GOES-R GLM import: {e}");
            odin_common::report_config_error( format!("failed to start GOES-R GLM import: {e}"));
        }
    }

    _Terminate_ => stop! {
        for task in &self.tasks { task.abort() }
        for timer in &self.timers { timer.abort() }
    }
}

/// the default directory for published GLM files
pub fn default_glm_file_dir ()->PathBuf {
    odin_build::pkg_cache_dir!().join("glm")
}

fn write_file_atomic (path: &Path, data: &[u8])->std::io::Result<()> {
    let tmp_path = path.with_extension("tmp");
    std::fs::write( &tmp_path, data)?;
    std::fs::rename( &tmp_path, path)
}

fn remove_files (paths: &[&Path]) {
    for p in paths {
        if let Err(err) = std::fs::remove_file( p) {
            if err.kind() != std::io::ErrorKind::NotFound { eprintln!("failed to remove {p:?}: {err}") }
        }
    }
}

/* #endregion GLM actor */

/* #region satellite tasks *******************************************************************************************/

/// S3 directory prefix of the GLM-L2-LCFA files of an hour, e.g. "GLM-L2-LCFA/2026/336/03/"
pub fn glm_hour_prefix (dt: &DateTime<Utc>)->String {
    format!("GLM-L2-LCFA/{:04}/{:03}/{:02}/", dt.year(), dt.ordinal(), dt.hour())
}

/// start time of a GLM file from its S3 key or file name (e.g. "..._s20263360357000_e..")
pub fn glm_start_time (key: &str)->Option<DateTime<Utc>> {
    let name = key.rsplit('/').next()?;
    let idx = name.find("_s")?;
    parse_goesr_dtg( &name[idx+2..])
}

/// list the keys of all GLM files that started at or after `since` and come after `last_key` (in key/time order)
pub async fn list_glm_keys (client: &S3Client, bucket: &str, since: DateTime<Utc>, now: DateTime<Utc>, last_key: Option<&str>)->Result<Vec<String>> {
    let mut keys = Vec::new();
    let mut dt = since.with_minute(0).and_then( |d| d.with_second(0)).and_then( |d| d.with_nanosecond(0)).unwrap_or(since);
    let mut n = 0;
    while dt <= now && n < 48 { // a hour has 180 files
        let prefix = glm_hour_prefix( &dt);
        let start_after = last_key.filter( |k| k.starts_with( &prefix));
        for obj in list_s3_objects( client, bucket, &prefix, start_after).await? {
            let key = obj.key_str();
            if last_key.map_or( true, |k| key > k) && glm_start_time( key).map_or( false, |t| t >= since) {
                keys.push( key.to_string());
            }
        }
        dt += TimeDelta::hours(1);
        n += 1;
    }
    Ok(keys)
}

/// the download task of a satellite: retrieve the files of the last `init_duration`, then poll for new ones. Files
/// are processed (read, filtered, FED contribution computed) in a blocking task and sent to the actor
async fn run_glm_sat (hself: ActorHandle<GoesrGlmActorMsg>, sat: usize, config: Arc<GoesrGlmActorConfig>, client: S3Client) {
    let sat_cfg = &config.satellites[sat];
    let mut last_key: Option<String> = None;
    let mut last_start: Option<DateTime<Utc>> = None;
    let mut scratch: Option<FedGrid> = None;
    let mut is_init = true;

    loop {
        let now = Utc::now();
        let since = last_start.unwrap_or_else( || now - TimeDelta::from_std( config.init_duration).unwrap_or( TimeDelta::minutes(10)));

        match list_glm_keys( &client, &sat_cfg.bucket, since, now, last_key.as_deref()).await {
            Ok(keys) => {
                for key in keys {
                    let bytes = match get_s3_object_bytes( &client, &sat_cfg.bucket, &key).await {
                        Ok(bytes) => bytes,
                        Err(e) => { warn!("failed to download {key}: {e}"); break } // retry with next poll
                    };

                    let name = key.rsplit('/').next().unwrap_or("glm.nc").to_string();
                    let grid = scratch.take().unwrap_or_else( || FedGrid::new( &config.bbox, config.fed_cell_deg));
                    let cfg = config.clone();
                    let res = tokio::task::spawn_blocking( move || {
                        let mut grid = grid;
                        let res = process_glm_bytes( &name, bytes, &cfg.bbox, cfg.good_only, cfg.nadir_pixel_km, &mut grid);
                        (grid, res)
                    }).await;

                    match res {
                        Ok((grid, res)) => {
                            scratch = Some(grid);
                            match res {
                                Ok(file) => if hself.send_msg( GlmFileAvailable { sat, file }).await.is_err() { return } // actor gone
                                Err(e) => warn!("failed to process {key}: {e}")
                            }
                        }
                        Err(e) => warn!("GLM processing task failed: {e}")
                    }
                    last_start = glm_start_time( &key).or( last_start);
                    last_key = Some(key);
                }
            }
            Err(e) => warn!("failed to list {} GLM files: {e}", sat_cfg.bucket)
        }

        if is_init {
            is_init = false;
            if hself.send_msg( GlmInitDone { sat }).await.is_err() { return }
        }
        tokio::time::sleep( config.poll_interval).await;
    }
}

/* #endregion satellite tasks */
