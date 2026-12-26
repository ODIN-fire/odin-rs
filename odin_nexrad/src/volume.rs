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

//! volumetric reflectivity grids for a bounding box, computed from the Level II volumes of all stations that are within
//! range (phase 1 of the plume model, see the `odin_nexrad` documentation).
//!
//! The grid is geographic (EPSG:4326) with square cells (at the bbox center latitude) and constant height layers above
//! MSL. For each station the polar sweep data is sampled at the cell centers using the 4/3 effective earth radius beam
//! propagation model of the `nexrad` crate: a cell gets the value of the nearest elevation sweep(s) if it is within half
//! the beam width of it, or the linearly interpolated (dBZ) value of the bracketing sweeps if their elevation gap is not
//! larger than `max_interpolation_gap_deg`. Cells that are not covered (beyond range, below the lowest or above the
//! highest sweep - the cone of silence - or within larger sweep gaps) are marked as [`VOL_NO_DATA`], which is different
//! from observed cells without echo ([`VOL_BELOW_THRESHOLD`]). Station grids are merged by taking the max code, which
//! gives valid values priority over below-threshold and no-data cells.
//!
//! Grids are stored as gzip compressed `u8` codes in x (longitude, fastest), y (latitude, south to north),
//! z (height) order, which is the memory order of Cesium `VoxelPrimitive` ellipsoid shapes.

use std::{io::Write, path::{Path,PathBuf}, thread, time::{Duration, Instant}};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use flate2::{Compression, write::GzEncoder};
use nexrad::model::{data::{GateStatus, Product, Scan, SweepField}, geo::RadarCoordinateSystem};

use odin_common::{datetime::deserialize_duration, fname::FilenameBuilder, geo::GeoRect, s3::S3Client};

use crate::{
    NexradConfig, RadarKind, Station, VolumeInfo, code_to_dbz, dbz_to_code, decode_volume, download_volume,
    list_volumes_between, volume_path,
    errors::{Result, op_failed},
    product::{METERS_PER_DEG_LAT, cell_size_deg, coordinate_system},
};

/// code of cells that are not observed by any station
pub const VOL_NO_DATA: u8 = 0;
/// code of observed cells without echo
pub const VOL_BELOW_THRESHOLD: u8 = 1;

/// max elevation difference \[deg\] of sweeps that are combined into one elevation group (e.g. split cuts and SAILS repeats)
const ELEVATION_GROUP_TOLERANCE: f64 = 0.25;

const EARTH_RADIUS_M: f64 = 6_371_000.0;
const EFFECTIVE_EARTH_RADIUS_M: f64 = EARTH_RADIUS_M * 4.0 / 3.0;

/* #region config *****************************************************************************************************/

/// configuration of volumetric reflectivity grids
#[derive(Debug,Clone,Deserialize)]
pub struct VolumeConfig {
    /// max distance \[km\] between a station and the bbox for the station to be used. Beyond ~250km the lowest beam is
    /// more than 4km above ground and the azimuthal resolution is worse than 2km
    #[serde(default="default_max_station_range_km")]
    pub max_station_range_km: f64,

    /// max number of stations per volume grid (nearest stations first)
    #[serde(default="default_max_stations")]
    pub max_stations: usize,

    /// include TDWR stations
    #[serde(default)]
    pub include_tdwr: bool,

    /// horizontal cell size in meters
    #[serde(default="default_resolution_m")]
    pub resolution_m: f64,

    /// height of grid layers in meters
    #[serde(default="default_layer_height_m")]
    pub layer_height_m: f64,

    /// top of the grid in meters above MSL (the bottom is MSL)
    #[serde(default="default_max_height_m")]
    pub max_height_m: f64,

    /// max number of grid cells (requests for larger grids are rejected)
    #[serde(default="default_max_cells")]
    pub max_cells: usize,

    /// station volumes that are older than this (relative to the requested time) are not used
    #[serde(default="default_max_age", deserialize_with="deserialize_duration")]
    pub max_age: Duration,

    /// (half power) beam width in degrees. Cells within half the beam width of a sweep get its values
    #[serde(default="default_beam_width_deg")]
    pub beam_width_deg: f64,

    /// max elevation gap \[deg\] between sweeps that is interpolated. Larger gaps are no-data
    #[serde(default="default_max_interpolation_gap_deg")]
    pub max_interpolation_gap_deg: f64,

    /// max number of volume grid files we keep in the cache
    #[serde(default="default_max_files")]
    pub max_files: usize,
}

fn default_max_station_range_km()->f64 { 230.0 }
fn default_max_stations()->usize { 4 }
fn default_resolution_m()->f64 { 500.0 }
fn default_layer_height_m()->f64 { 250.0 }
fn default_max_height_m()->f64 { 12_000.0 }
fn default_max_cells()->usize { 6_000_000 }
fn default_max_age()->Duration { Duration::from_secs( 15 * 60) }
fn default_beam_width_deg()->f64 { 0.95 }
fn default_max_interpolation_gap_deg()->f64 { 4.0 }
fn default_max_files()->usize { 20 }

impl Default for VolumeConfig {
    fn default()->Self {
        VolumeConfig {
            max_station_range_km: default_max_station_range_km(), max_stations: default_max_stations(), include_tdwr: false,
            resolution_m: default_resolution_m(), layer_height_m: default_layer_height_m(), max_height_m: default_max_height_m(),
            max_cells: default_max_cells(), max_age: default_max_age(), beam_width_deg: default_beam_width_deg(),
            max_interpolation_gap_deg: default_max_interpolation_gap_deg(), max_files: default_max_files()
        }
    }
}

impl VolumeConfig {
    /// check config values (to be reported as config errors)
    pub fn check (&self)->Result<()> {
        if !(self.resolution_m >= 50.0) { return Err( op_failed!("invalid volume resolution_m {}", self.resolution_m)) }
        if !(self.layer_height_m >= 25.0) { return Err( op_failed!("invalid volume layer_height_m {}", self.layer_height_m)) }
        if !(self.max_height_m > self.layer_height_m) { return Err( op_failed!("invalid volume max_height_m {}", self.max_height_m)) }
        if !(self.beam_width_deg > 0.0) { return Err( op_failed!("invalid volume beam_width_deg {}", self.beam_width_deg)) }
        if self.max_stations == 0 { return Err( op_failed!("volume max_stations has to be > 0")) }
        Ok(())
    }
}

/* #endregion config */

/* #region grid *******************************************************************************************************/

/// a geographic voxel grid with constant height layers. Codes are stored in x (lon), y (lat, south to north),
/// z (height) order
#[derive(Debug,Clone,PartialEq)]
pub struct VolumeGrid {
    pub west: f64,
    pub south: f64,
    pub res_lon: f64,
    pub res_lat: f64,
    pub nx: usize,
    pub ny: usize,
    pub nz: usize,
    /// bottom of the grid \[m MSL\]
    pub z0: f64,
    /// layer height \[m\]
    pub dz: f64,
    pub codes: Vec<u8>,
}

impl VolumeGrid {
    /// grid that covers the given bbox \[west,south,east,north\] (rounded up to whole cells) with cells that are square
    /// at the bbox center latitude. Fails if the bbox is invalid or the grid would exceed `max_cells`
    pub fn for_bbox (bbox: &[f64;4], cfg: &VolumeConfig)->Result<Self> {
        let [west, south, east, north] = *bbox;
        if !(west < east && south < north && south >= -90.0 && north <= 90.0 && west >= -180.0 && east <= 180.0) {
            return Err( op_failed!("invalid volume bbox {bbox:?}"))
        }
        let (res_lon, res_lat) = cell_size_deg( (south + north) / 2.0, cfg.resolution_m);
        let nx = ((east - west) / res_lon).ceil() as usize;
        let ny = ((north - south) / res_lat).ceil() as usize;
        let nz = (cfg.max_height_m / cfg.layer_height_m).ceil() as usize;
        let n = nx * ny * nz;
        if n == 0 { return Err( op_failed!("empty volume grid")) }
        if n > cfg.max_cells {
            return Err( op_failed!("volume grid too large ({nx}x{ny}x{nz} = {n} cells, max {})", cfg.max_cells))
        }
        Ok( VolumeGrid { west, south, res_lon, res_lat, nx, ny, nz, z0: 0.0, dz: cfg.layer_height_m, codes: vec![VOL_NO_DATA; n] })
    }

    pub fn len (&self)->usize { self.nx * self.ny * self.nz }

    pub fn east (&self)->f64 { self.west + self.nx as f64 * self.res_lon }
    pub fn north (&self)->f64 { self.south + self.ny as f64 * self.res_lat }
    pub fn top (&self)->f64 { self.z0 + self.nz as f64 * self.dz }

    #[inline]
    pub fn index (&self, ix: usize, iy: usize, iz: usize)->usize { (iz * self.ny + iy) * self.nx + ix }

    /// (lon, lat) of a cell column center
    pub fn column_center (&self, ix: usize, iy: usize)->(f64,f64) {
        (self.west + (ix as f64 + 0.5) * self.res_lon, self.south + (iy as f64 + 0.5) * self.res_lat)
    }

    /// height \[m MSL\] of a layer center
    pub fn layer_center (&self, iz: usize)->f64 { self.z0 + (iz as f64 + 0.5) * self.dz }

    pub fn code (&self, ix: usize, iy: usize, iz: usize)->u8 { self.codes[self.index( ix, iy, iz)] }

    /// merge codes of another grid with the same geometry (max code)
    pub fn merge_max (&mut self, codes: &[u8]) {
        for (a,b) in self.codes.iter_mut().zip( codes.iter()) { if *b > *a { *a = *b } }
    }

    /// (number of cells with valid reflectivity, number of observed cells, max dBZ)
    pub fn stats (&self)->(usize, usize, Option<f32>) {
        let mut n_valid = 0;
        let mut n_observed = 0;
        let mut max_code = 0u8;
        for c in &self.codes {
            if *c != VOL_NO_DATA { n_observed += 1 }
            if *c > VOL_BELOW_THRESHOLD { n_valid += 1; max_code = max_code.max( *c) }
        }
        (n_valid, n_observed, code_to_dbz( max_code).filter( |_| n_valid > 0))
    }
}

/* #endregion grid */

/* #region station sampling *******************************************************************************************/

/// the reflectivity sweeps of a scan at (about) the same elevation
struct ElevationGroup<'a> {
    elevation: f64,
    fields: Vec<&'a SweepField>,
}

fn elevation_groups (fields: &[SweepField])->Vec<ElevationGroup<'_>> {
    let mut sorted: Vec<&SweepField> = fields.iter().collect();
    sorted.sort_by( |a,b| a.elevation_angle_degrees().total_cmp( &b.elevation_angle_degrees()));

    let mut groups: Vec<ElevationGroup> = Vec::new();
    for f in sorted {
        let e = f.elevation_angle_degrees() as f64;
        match groups.last_mut() {
            Some(g) if e - g.elevation <= ELEVATION_GROUP_TOLERANCE => g.fields.push( f),
            _ => groups.push( ElevationGroup { elevation: e, fields: vec![f] })
        }
    }
    groups
}

/// max code of the fields of a group at a polar position
fn group_code (group: &ElevationGroup, azimuth: f64, range_km: f64)->u8 {
    let mut code = VOL_NO_DATA;
    for f in &group.fields {
        // value_at_polar floors the gate index - shift by half a gate to get the nearest gate center
        if let Some((v, status)) = f.value_at_polar( azimuth, range_km + f.gate_interval_km() / 2.0) {
            let c = match status {
                GateStatus::Valid => dbz_to_code( v),
                GateStatus::BelowThreshold => VOL_BELOW_THRESHOLD,
                _ => VOL_NO_DATA // range folded or no data
            };
            code = code.max( c);
        }
    }
    code
}

/// elevation angle \[deg\] and slant range \[km\] of the beam that passes through a point at `ground_range_m` (great
/// circle distance from the radar) and height `h` \[m MSL\], for an antenna at height `h0` \[m MSL\]. This is the inverse
/// of `RadarCoordinateSystem::beam_height_meters` / `ground_range_km` (4/3 effective earth radius model)
pub fn beam_elevation_range (ground_range_m: f64, h: f64, h0: f64)->(f64, f64) {
    let phi = ground_range_m / EFFECTIVE_EARTH_RADIUS_M;
    let a = EFFECTIVE_EARTH_RADIUS_M + h0;
    let b = EFFECTIVE_EARTH_RADIUS_M + h;
    let dx = b * phi.sin();
    let dy = b * phi.cos() - a;
    (dy.atan2( dx).to_degrees(), dx.hypot( dy) / 1000.0)
}

/// azimuth \[deg\] and great circle distance \[m\] from (lat1,lon1) to (lat2,lon2) on the spherical earth of the
/// `nexrad` crate
pub fn azimuth_distance (lat1: f64, lon1: f64, lat2: f64, lon2: f64)->(f64, f64) {
    let (lat1, lon1, lat2, lon2) = (lat1.to_radians(), lon1.to_radians(), lat2.to_radians(), lon2.to_radians());
    let d_lon = lon2 - lon1;
    let y = d_lon.sin() * lat2.cos();
    let x = lat1.cos() * lat2.sin() - lat1.sin() * lat2.cos() * d_lon.cos();
    let azimuth = (y.atan2( x).to_degrees() + 360.0) % 360.0;
    let a = ((lat2 - lat1) / 2.0).sin().powi(2) + lat1.cos() * lat2.cos() * (d_lon / 2.0).sin().powi(2);
    (azimuth, 2.0 * a.sqrt().asin() * EARTH_RADIUS_M)
}

/// the code of a cell at elevation angle `elev` and slant range `range_km` from the elevation groups (sorted by elevation)
fn cell_code (groups: &[ElevationGroup], azimuth: f64, elev: f64, range_km: f64, half_beam: f64, max_gap: f64)->u8 {
    let i_hi = groups.partition_point( |g| g.elevation < elev); // first group at or above elev
    let lo = if i_hi > 0 { groups.get( i_hi - 1) } else { None };
    let hi = groups.get( i_hi);

    let d_lo = lo.map( |g| elev - g.elevation).unwrap_or( f64::MAX);
    let d_hi = hi.map( |g| g.elevation - elev).unwrap_or( f64::MAX);

    if d_lo.min( d_hi) <= half_beam { // within the beam of the nearest sweep
        let g = if d_lo <= d_hi { lo.unwrap() } else { hi.unwrap() };
        return group_code( g, azimuth, range_km)
    }

    if let (Some(lo), Some(hi)) = (lo, hi) && hi.elevation - lo.elevation <= max_gap { // interpolate between sweeps
        let c_lo = group_code( lo, azimuth, range_km);
        let c_hi = group_code( hi, azimuth, range_km);
        if let (Some(v_lo), Some(v_hi)) = (code_to_dbz( c_lo), code_to_dbz( c_hi)) {
            let r = d_lo / (d_lo + d_hi);
            return dbz_to_code( v_lo + (v_hi - v_lo) * r as f32)
        }
        return if d_lo <= d_hi { c_lo } else { c_hi }
    }

    VOL_NO_DATA
}

/// sample the reflectivity sweeps of a scan at all cell centers of a grid (the grid codes are not modified).
/// Returns the station codes in grid order
pub fn sample_station (scan: &Scan, cs: &RadarCoordinateSystem, grid: &VolumeGrid, cfg: &VolumeConfig)->Vec<u8> {
    sample_fields( &scan.fields( Product::Reflectivity), cs, grid, cfg)
}

/// sample reflectivity sweep fields (of one station) at all cell centers of a grid (see [`sample_station`])
pub fn sample_fields (fields: &[SweepField], cs: &RadarCoordinateSystem, grid: &VolumeGrid, cfg: &VolumeConfig)->Vec<u8> {
    let groups = elevation_groups( fields);
    let mut codes = vec![VOL_NO_DATA; grid.len()];
    if groups.is_empty() { return codes }

    let max_range_km = fields.iter().map( |f| f.max_range_km()).fold( 0.0, f64::max);
    let half_beam = cfg.beam_width_deg / 2.0;
    let max_gap = cfg.max_interpolation_gap_deg;
    let (lat0, lon0, h0) = (cs.latitude(), cs.longitude(), cs.antenna_height_meters());
    let (nx, ny, nz) = (grid.nx, grid.ny, grid.nz);

    // rows (latitudes) are computed in parallel, each thread returns the [iz][ix] codes of its rows
    let n_threads = thread::available_parallelism().map( |n| n.get()).unwrap_or(4).max(1).min( ny);
    let rows_per_thread = ny.div_ceil( n_threads);
    let groups = &groups;

    let row_blocks: Vec<(usize, Vec<u8>)> = thread::scope( |scope| {
        let handles: Vec<_> = (0..ny).step_by( rows_per_thread).map( |iy0| {
            scope.spawn( move || {
                let mut out = Vec::new();
                for iy in iy0..(iy0 + rows_per_thread).min( ny) {
                    let mut block = vec![VOL_NO_DATA; nz * nx];
                    for ix in 0..nx {
                        let (lon, lat) = grid.column_center( ix, iy);
                        let (azimuth, ground_range_m) = azimuth_distance( lat0, lon0, lat, lon);
                        if ground_range_m / 1000.0 > max_range_km { continue }
                        for iz in 0..nz {
                            let (elev, range_km) = beam_elevation_range( ground_range_m, grid.layer_center( iz), h0);
                            if range_km > max_range_km { continue }
                            block[iz * nx + ix] = cell_code( groups, azimuth, elev, range_km, half_beam, max_gap);
                        }
                    }
                    out.push( (iy, block));
                }
                out
            })
        }).collect();
        handles.into_iter().flat_map( |h| h.join().unwrap_or_default()).collect()
    });

    for (iy, block) in row_blocks {
        for iz in 0..nz {
            let i0 = (iz * ny + iy) * nx;
            codes[i0..i0 + nx].copy_from_slice( &block[iz * nx..(iz + 1) * nx]);
        }
    }
    codes
}

/* #endregion station sampling */

/* #region stations and volumes ***************************************************************************************/

/// great circle distance \[km\] between a station and the nearest point of a bbox \[west,south,east,north\]
/// (0 if the station is inside)
pub fn bbox_distance_km (station: &Station, bbox: &[f64;4])->f64 {
    let lon = station.longitude.clamp( bbox[0], bbox[2]);
    let lat = station.latitude.clamp( bbox[1], bbox[3]);
    azimuth_distance( station.latitude, station.longitude, lat, lon).1 / 1000.0
}

/// the stations to use for a bbox: within `max_station_range_km`, nearest first, at most `max_stations`
pub fn select_stations (catalog: &[Station], bbox: &[f64;4], cfg: &VolumeConfig)->Vec<Station> {
    let mut candidates: Vec<(f64,&Station)> = catalog.iter()
        .filter( |s| cfg.include_tdwr || s.kind != RadarKind::Tdwr)
        .map( |s| (bbox_distance_km( s, bbox), s))
        .filter( |(d,_)| *d <= cfg.max_station_range_km)
        .collect();
    candidates.sort_by( |a,b| a.0.total_cmp( &b.0));
    candidates.into_iter().take( cfg.max_stations).map( |(_,s)| s.clone()).collect()
}

/// a station volume that contributed to a grid
#[derive(Debug,Clone,PartialEq,Serialize,Deserialize)]
pub struct VolumeSource {
    pub station: String,
    #[serde(rename="date", with="chrono::serde::ts_milliseconds")]
    pub scan_time: DateTime<Utc>,
}

/// the result of a volume grid computation (the grid itself is stored in `path`). This is also the content of the
/// JSON metadata file that is stored next to each grid file (see [`volume_meta_path`]) and of the "volume(s)" messages
#[derive(Debug,Clone,Serialize,Deserialize)]
#[serde(rename_all="camelCase")]
pub struct VolumeResult {
    pub name: String,
    pub file: String,
    #[serde(skip)]
    pub path: PathBuf,
    /// scan time of the newest source volume
    #[serde(with="chrono::serde::ts_milliseconds")]
    pub date: DateTime<Utc>,
    /// time when the grid was computed
    #[serde(with="chrono::serde::ts_milliseconds")]
    pub created: DateTime<Utc>,
    pub west: f64, pub south: f64, pub east: f64, pub north: f64,
    pub nx: usize, pub ny: usize, pub nz: usize,
    pub z0: f64, pub dz: f64,
    pub sources: Vec<VolumeSource>,
    pub n_valid: usize,
    pub n_observed: usize,
    pub max_dbz: Option<f32>,
    #[serde(rename="computeMillis", with="duration_millis")]
    pub compute_time: Duration,
    /// saved in the data dir (not purged) or transient (in the cache dir). This is set from the location of the file
    #[serde(default)]
    pub permanent: bool,
}

impl VolumeResult {
    pub fn json_value (&self)->serde_json::Value {
        serde_json::to_value( self).unwrap_or( serde_json::Value::Null)
    }
}

mod duration_millis {
    use std::time::Duration;
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer> (d: &Duration, s: S)->Result<S::Ok,S::Error> { s.serialize_u64( d.as_millis() as u64) }
    pub fn deserialize<'de,D: Deserializer<'de>> (d: D)->Result<Duration,D::Error> { Ok( Duration::from_millis( u64::deserialize(d)?)) }
}

/// max length of user provided volume names
pub const MAX_VOLUME_NAME_LEN: usize = 48;

/// the user provided volume name as it is used in file names and messages (sanitized and truncated)
pub fn volume_name (name: &str)->String {
    let name: String = name.trim().chars().take( MAX_VOLUME_NAME_LEN).collect();
    FilenameBuilder::new().push_str( &name).finish_stem()
}

/// file name of a volume grid, e.g. `volume__my_fire__2026-12-21-010203z__-122.5_37_-121.5_38.bin.gz`. The name is
/// sanitized with [`volume_name`], the date is the newest scan time of the sources. Name and date identify a volume
/// grid, i.e. sequences of volumes for the same area use the same name (and sort by date)
pub fn volume_file_name (name: &str, grid: &VolumeGrid, sources: &[VolumeSource])->String {
    let latest = sources.iter().map( |s| s.scan_time).max().unwrap_or_default();
    FilenameBuilder::new()
        .push_str( "volume")
        .push_str( &volume_name( name))
        .push_hmsz_dtg( &latest)
        .push_geo_rect( &GeoRect::from_wsen_degrees( grid.west, grid.south, grid.east(), grid.north()), 3)
        .finish( "bin.gz")
}

/// the file name prefix that identifies a volume grid (name and date)
pub fn volume_id_prefix (name: &str, date: &DateTime<Utc>)->String {
    let mut prefix = FilenameBuilder::new().push_str( "volume").push_str( &volume_name( name)).push_hmsz_dtg( date).finish_stem();
    prefix.push_str( odin_common::fname::GROUP_SEPARATOR);
    prefix
}

/// an existing volume grid with the same name and date in any of `dirs` (first dir has precedence)
pub fn find_volume_by_id (name: &str, date: &DateTime<Utc>, dirs: &[&Path])->Option<PathBuf> {
    let prefix = volume_id_prefix( name, date);
    dirs.iter().find_map( |dir| {
        volume_files( dir).into_iter().map( |(_,p)| p)
            .find( |p| p.file_name().and_then( |n| n.to_str()).map( |n| n.starts_with( &prefix)).unwrap_or(false))
    })
}

/// is this a (plain) volume grid file name
pub fn is_volume_file_name (file: &str)->bool {
    file.starts_with("volume__") && file.ends_with(".bin.gz") && !file.contains(['/', '\\']) && !file.starts_with('.')
}

/// path of the JSON metadata file ([`VolumeResult`]) that belongs to a volume grid file
pub fn volume_meta_path (path: &Path)->PathBuf {
    let s = path.to_string_lossy();
    PathBuf::from( format!("{}.json", s.strip_suffix(".bin.gz").unwrap_or( &s)))
}

/// write a file atomically through a tmp file
fn write_atomic (path: &Path, write: impl FnOnce(std::fs::File)->Result<()>)->Result<()> {
    if let Some(dir) = path.parent() { std::fs::create_dir_all( dir)?; }
    let tmp_path = path.with_extension( "tmp");
    match std::fs::File::create( &tmp_path).map_err( |e| e.into()).and_then( write) {
        Ok(()) => { std::fs::rename( &tmp_path, path)?; Ok(()) }
        Err(e) => { let _ = std::fs::remove_file( &tmp_path); Err(e) }
    }
}

/// write grid codes as gzip compressed file (atomically, through a tmp file)
pub fn write_volume_file (path: &Path, codes: &[u8])->Result<()> {
    write_atomic( path, |file| {
        let mut enc = GzEncoder::new( file, Compression::fast());
        enc.write_all( codes)?;
        enc.finish()?;
        Ok(())
    })
}

/// write the JSON metadata of a volume grid file (atomically)
pub fn write_volume_meta (res: &VolumeResult)->Result<()> {
    let json = serde_json::to_vec_pretty( res).map_err( |e| op_failed!("failed to serialize volume metadata: {e}"))?;
    write_atomic( &volume_meta_path( &res.path), |mut file| { file.write_all( &json)?; Ok(()) })
}

/// read the JSON metadata of a volume grid file
pub fn read_volume_meta (path: &Path)->Result<VolumeResult> {
    let meta_path = volume_meta_path( path);
    let mut res: VolumeResult = serde_json::from_slice( &std::fs::read( &meta_path)?)
        .map_err( |e| op_failed!("invalid volume metadata {:?}: {e}", meta_path))?;
    res.path = path.to_path_buf();
    Ok(res)
}

/// the volume grid files in `dir` (with their modification time)
fn volume_files (dir: &Path)->Vec<(std::time::SystemTime, PathBuf)> {
    let Ok(rd) = std::fs::read_dir( dir) else { return Vec::new() };
    rd.flatten()
        .filter( |de| de.file_name().to_str().map( is_volume_file_name).unwrap_or(false))
        .filter_map( |de| de.metadata().ok().and_then( |m| m.modified().ok()).map( |t| (t, de.path())))
        .collect()
}

/// the metadata of all volume grids in `dir` that have a (valid) metadata file, newest scan time first.
/// `permanent` is set for all of them
pub fn list_volume_files (dir: &Path, permanent: bool)->Vec<VolumeResult> {
    let mut list: Vec<VolumeResult> = volume_files( dir).into_iter()
        .filter_map( |(_,p)| read_volume_meta( &p).ok())
        .map( |mut v| { v.permanent = permanent; v })
        .collect();
    sort_volumes( &mut list);
    list
}

fn sort_volumes (list: &mut Vec<VolumeResult>) {
    list.sort_by( |a,b| b.date.cmp( &a.date).then_with( || b.created.cmp( &a.created)));
}

/// the transient (`cache_dir`) and permanent (`data_dir`) volume grids, newest scan time first. If a file exists in
/// both dirs only the permanent one is listed
pub fn list_all_volume_files (cache_dir: &Path, data_dir: &Path)->Vec<VolumeResult> {
    let mut list = list_volume_files( data_dir, true);
    let transient: Vec<VolumeResult> = list_volume_files( cache_dir, false).into_iter()
        .filter( |v| !list.iter().any( |p| p.file == v.file))
        .collect();
    list.extend( transient);
    sort_volumes( &mut list);
    list
}

/// the path of a volume grid file in the first of `dirs` that contains it
pub fn find_volume_file (file: &str, dirs: &[&Path])->Option<PathBuf> {
    if !is_volume_file_name( file) { return None }
    dirs.iter().map( |d| d.join( file)).find( |p| p.is_file())
}

/// move a transient volume grid file and its metadata from `cache_dir` to `data_dir` (which can be on a different
/// file system, i.e. we copy through a tmp file and then remove the source). The grid file is moved first so that the
/// metadata - which makes it visible - is only in the target dir if the grid file is complete
pub fn save_volume_file (file: &str, cache_dir: &Path, data_dir: &Path)->Result<()> {
    if !is_volume_file_name( file) { return Err( op_failed!("invalid volume file name {file}")) }
    let src = cache_dir.join( file);
    if !src.is_file() {
        return if data_dir.join( file).is_file() { Ok(()) } else { Err( op_failed!("volume {file} not found")) }
    }
    let tgt = data_dir.join( file);
    let (src_meta, tgt_meta) = (volume_meta_path( &src), volume_meta_path( &tgt));
    if !src_meta.is_file() { return Err( op_failed!("volume {file} has no metadata")) }

    std::fs::create_dir_all( data_dir)?;
    copy_atomic( &src, &tgt)?;
    copy_atomic( &src_meta, &tgt_meta)?;
    let _ = std::fs::remove_file( &src_meta);
    let _ = std::fs::remove_file( &src);
    Ok(())
}

fn copy_atomic (src: &Path, tgt: &Path)->Result<()> {
    let tmp = tgt.with_extension( "tmp");
    match std::fs::copy( src, &tmp) {
        Ok(_) => { std::fs::rename( &tmp, tgt)?; Ok(()) }
        Err(e) => { let _ = std::fs::remove_file( &tmp); Err(e.into()) }
    }
}

/// remove a volume grid file and its metadata from all `dirs`. Returns true if anything was removed
pub fn remove_volume_file (file: &str, dirs: &[&Path])->bool {
    if !is_volume_file_name( file) { return false }
    let mut removed = false;
    for dir in dirs {
        let path = dir.join( file);
        removed |= std::fs::remove_file( volume_meta_path( &path)).is_ok(); // metadata first (makes it invisible)
        removed |= std::fs::remove_file( &path).is_ok();
    }
    removed
}

/// remove the oldest volume grid files (and their metadata) in `dir` so that at most `max_files` remain
pub fn purge_volume_files (dir: &Path, max_files: usize) {
    let mut files = volume_files( dir);
    if files.len() > max_files {
        files.sort_by_key( |(t,_)| *t);
        let n = files.len() - max_files;
        for (_,p) in files.into_iter().take( n) {
            let _ = std::fs::remove_file( volume_meta_path( &p));
            let _ = std::fs::remove_file( p);
        }
    }
}

/// the newest volume of a station with a scan time in [date - max_age, date]
async fn latest_volume (client: &S3Client, bucket: &str, station: &str, date: DateTime<Utc>, max_age: Duration)->Result<Option<VolumeInfo>> {
    let since = date - TimeDelta::from_std( max_age).map_err( |e| op_failed!("invalid max_age: {e}"))?;
    Ok( list_volumes_between( client, bucket, station, since, date).await?.pop())
}

/// the data of a volume - from our cache if it was kept, otherwise downloaded
async fn volume_data (client: &S3Client, config: &NexradConfig, cache_dir: &Path, volume: &VolumeInfo)->Result<Vec<u8>> {
    let path = volume_path( cache_dir, volume);
    if path.is_file() {
        Ok( std::fs::read( &path)?)
    } else {
        download_volume( client, &config.bucket, volume).await
    }
}

/// compute the volume grid with a user provided `name` for a bbox \[west,south,east,north\] at a given time from the
/// newest volumes of the selected stations (see [`select_stations`]) and store it (plus its JSON metadata) as a
/// transient grid in `<cache_dir>/volume/`. Stations without volume within `max_age` are skipped.
/// Name and date (newest scan time) identify a volume grid: if there already is a transient or permanent grid
/// (`permanent_dir`) with the same name and date it is returned without re-computation
pub async fn compute_volume (config: &NexradConfig, cfg: &VolumeConfig, client: &S3Client, cache_dir: &Path,
                             permanent_dir: Option<&Path>, catalog: &[Station], name: &str, bbox: [f64;4],
                             date: DateTime<Utc>)->Result<VolumeResult> {
    let t0 = Instant::now();
    let grid = VolumeGrid::for_bbox( &bbox, cfg)?;
    let stations = select_stations( catalog, &bbox, cfg);
    if stations.is_empty() { return Err( op_failed!("no NEXRAD stations within {}km of the area", cfg.max_station_range_km)) }

    let mut volumes: Vec<(Station,VolumeInfo)> = Vec::new();
    for s in stations {
        match latest_volume( client, &config.bucket, &s.id, date, cfg.max_age).await {
            Ok(Some(v)) => volumes.push( (s, v)),
            Ok(None) => {}
            Err(e) => odin_actor::warn!("failed to list {} volumes: {e}", s.id)
        }
    }
    if volumes.is_empty() { return Err( op_failed!("no recent NEXRAD volumes for the area")) }

    let sources: Vec<VolumeSource> = volumes.iter().map( |(s,v)| VolumeSource { station: s.id.clone(), scan_time: v.scan_time }).collect();
    let dir = cache_dir.join( "volume");
    let latest = sources.iter().map( |s| s.scan_time).max().unwrap_or_default();

    // permanent grids have precedence (we don't create a transient copy of them)
    let mut dirs: Vec<&Path> = permanent_dir.into_iter().collect();
    dirs.push( &dir);
    if let Some(path) = find_volume_by_id( name, &latest, &dirs) {
        if let Ok(mut res) = read_volume_meta( &path) {
            res.permanent = permanent_dir.map( |d| path.starts_with( d)).unwrap_or(false);
            return Ok(res)
        }
    }

    let file = volume_file_name( name, &grid, &sources);
    let path = dir.join( &file);
    let grid = {
        let mut data: Vec<(Station,Vec<u8>)> = Vec::new();
        for (s,v) in &volumes {
            match volume_data( client, config, cache_dir, v).await {
                Ok(d) => data.push( (s.clone(), d)),
                Err(e) => odin_actor::warn!("failed to get volume {}: {e}", v.name())
            }
        }
        let cfg = cfg.clone();
        let path = path.clone();
        tokio::task::spawn_blocking( move || -> Result<VolumeGrid> {
            let mut grid = grid;
            for (station, bytes) in data {
                let scan = decode_volume( bytes)?;
                let cs = coordinate_system( &scan, &station)?;
                let codes = sample_station( &scan, &cs, &grid, &cfg);
                grid.merge_max( &codes);
            }
            write_volume_file( &path, &grid.codes)?;
            Ok(grid)
        }).await.map_err( |e| op_failed!("volume task failed: {e}"))??
    };

    let (n_valid, n_observed, max_dbz) = grid.stats();
    let res = VolumeResult {
        name: volume_name( name), file, path,
        date: latest, created: Utc::now(),
        west: grid.west, south: grid.south, east: grid.east(), north: grid.north(),
        nx: grid.nx, ny: grid.ny, nz: grid.nz, z0: grid.z0, dz: grid.dz,
        sources, n_valid, n_observed, max_dbz,
        compute_time: t0.elapsed(),
        permanent: false
    };
    write_volume_meta( &res)?;
    purge_volume_files( &dir, cfg.max_files);
    Ok(res)
}

/// read a gzip compressed volume grid file
pub fn read_volume_file (path: &Path, len: usize)->Result<Vec<u8>> {
    use std::io::Read;
    let mut dec = flate2::read::GzDecoder::new( std::fs::File::open( path)?);
    let mut codes = Vec::with_capacity( len);
    dec.read_to_end( &mut codes)?;
    if codes.len() != len { return Err( op_failed!("invalid volume file size {:?}", path)) }
    Ok(codes)
}

/// cell size in meters of a grid (lon, lat) at its center latitude
pub fn cell_size_m (grid: &VolumeGrid)->(f64,f64) {
    let lat = (grid.south + grid.north()) / 2.0;
    (grid.res_lon * METERS_PER_DEG_LAT * lat.to_radians().cos(), grid.res_lat * METERS_PER_DEG_LAT)
}

/* #endregion stations and volumes */
