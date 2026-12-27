/*
 * Copyright © 2024, United States Government, as represented by the Administrator of
 * the National Aeronautics and Space Administration. All rights reserved.
 *
 * The “ODIN” software is licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License. You may obtain a copy
 * of the License at http://www.apache.org/licenses/LICENSE-2.0.
 *
 * Unless required by applicable law or agreed to in writing, software distributed under
 * the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND,
 * either express or implied. See the License for the specific language governing permissions
 * and limitations under the License.
 */
#![allow(unused)]

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Timelike, Utc};
use futures::Future;
use lazy_static::lazy_static;
use odin_common::{
    datetime::Dated,
    geo::{GeoPoint, GeoPoint3},
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
#[doc = include_str!("../doc/odin_goesr.md")]
use std::{
    fmt::{Debug, Display},
    fs::File,
    io::Write,
    ops::Deref,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use uom::si::f32::{Area, Length, Power, ThermodynamicTemperature};
use uom::si::{
    area::square_meter, f32::Time, length::meter, power::milliwatt,
    thermodynamic_temperature::kelvin,
};

use odin_actor::ActorHandle;
use odin_actor::error;
use odin_actor::prelude::*;
use odin_build::{define_load_asset, define_load_config};
use odin_common::if_let;
use odin_common::s3::{S3Client, S3Object, create_s3_client, download_s3_object, get_s3_objects};
use odin_common::{datetime::full_hour, ranges::LinearRange};
use odin_dem::DemSource;
use odin_gdal::{GridPoint, Pixel, RasterReader};

mod errors;
pub use errors::*;

pub mod actor;
pub use actor::*;

pub mod live_importer;
pub use live_importer::*;

pub mod goesr_service;
pub use goesr_service::*;

pub mod geo;
use geo::{GoesrBoundingBox, GoesrProjection, get_bounds};

pub mod geo_clr;

pub mod glm;

define_load_config! {}
define_load_asset! {}

/* #region Goes R data structures  ***************************************************************************/

#[derive(Debug, PartialEq, Clone)]
pub struct GoesrData {
    pub sat_id: u32,
    pub file: PathBuf,
    pub source: Arc<String>,
    pub date: DateTime<Utc>,
}

// data quality flag, see see https://www.goes-r.gov/products/docs/PUG-L2+-vol5.pdf pg.494pp
const DQF_UNKNOWN: u8 = 255;
const DQF_GOOD_FIRE: u8 = 0; // good_quality_fire_pixel_qf
const DQF_GOOD_FIRE_FREE: u8 = 1; // good_quality_fire_free_land_pixel_qf ?
const DQF_INVALID_CLOUD: u8 = 2; // invalid_due_to_opaque_cloud_pixel_qf
const DQF_INVALID_MISC: u8 = 3; // invalid_due_to_surface_type_or_sunglint_or_LZA_threshold_exceeded_or_off_earth_or_missing_input_data_qf
const DQF_INVALID_INPUT: u8 = 4; // invalid_due_to_bad_input_data_qf
const DWF_INVALID_ALG: u8 = 5; // invalid_due_to_algorithm_failure_qf

// mask values for fire pixels, see https://www.goes-r.gov/products/docs/PUG-L2+-vol5.pdf pg.493pp
const MASK_GOOD: u16 = 10; // good_fire_pixel
const MASK_SATURATED: u16 = 11; // saturated_fire_pixel
const MASK_CLOUD_CONTAMINATED: u16 = 12; // cloud_contaminated_fire_pixel
const MASK_HIGH_PROB: u16 = 13; // high_probability_fire_pixel
const MASK_MED_PROB: u16 = 14; // medium_probability_fire_pixel
const MASK_LOW_PROB: u16 = 15; // low_probability_fire_pixel
const MASK_TEMP_GOOD: u16 = 30; // temporally_filtered_good_fire_pixel
const MASK_TEMP_SATURATED: u16 = 31; // temporally_filtered_saturated_fire_pixel
const MASK_TEMP_COULD_CONTAMINATED: u16 = 32; // temporally_filtered_cloud_contaminated_fire_pixel
const MASK_TEMP_HIGH_PROB: u16 = 33; // temporally_filtered_high_probability_fire_pixel
const MASK_TEMP_MED_PROB: u16 = 34; // temporally_filtered_medium_probability_fire_pixel
const MASK_TEMP_LOW_PROB: u16 = 35; // temporally_filtered_low_probability_fire_pixel

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all(serialize = "camelCase"))]
pub struct GoesrHotspot {
    pub sat_id: u32,
    #[serde(serialize_with = "odin_common::datetime::ser_epoch_millis")]
    pub date: DateTime<Utc>,
    pub position: GeoPoint3,
    pub bounds: GoesrBoundingBox,
    pub bright: ThermodynamicTemperature,
    pub frp: Power,
    pub area: Area,
    pub dqf: u8,
    pub mask: u16,
    pub source: Arc<String>, // don't duplicate
    pub pixel_size: Length,
}

impl GoesrHotspot {
    pub fn new(
        data: &GoesrData,
        mask: u16,
        bright: u16,
        frp: f32,
        dqf: u8,
        area: u16,
        bounds: GoesrBoundingBox,
        center: GeoPoint3,
    ) -> Self {
        GoesrHotspot {
            sat_id: data.sat_id,
            date: data.date,
            //location info
            position: center,
            bounds: bounds,
            // data info
            bright: ThermodynamicTemperature::new::<kelvin>(bright.into()),
            frp: Power::new::<milliwatt>(frp.into()),
            area: Area::new::<square_meter>(area.into()),
            dqf: dqf,
            mask: mask,
            // product info
            source: data.source.clone(),
            pixel_size: Length::new::<meter>(2000.0),
        }
    }

    pub fn is_good_pixel(&self) -> bool {
        (self.mask == MASK_GOOD) || (self.mask == MASK_TEMP_GOOD)
    }
    pub fn is_high_probability_pixel(&self) -> bool {
        (self.mask == MASK_HIGH_PROB) || (self.mask == MASK_TEMP_HIGH_PROB)
    }
    pub fn is_medium_probability_pixel(&self) -> bool {
        (self.mask == MASK_MED_PROB) || (self.mask == MASK_TEMP_MED_PROB)
    }
    pub fn is_low_probability_pixel(&self) -> bool {
        (self.mask == MASK_LOW_PROB) || (self.mask == MASK_TEMP_LOW_PROB)
    }
    pub fn is_temporally_filtered(&self) -> bool {
        (self.mask == MASK_TEMP_GOOD)
            || (self.mask == MASK_TEMP_HIGH_PROB)
            || (self.mask == MASK_TEMP_MED_PROB)
            || (self.mask == MASK_TEMP_LOW_PROB)
    }
}

#[derive(Debug, Clone, Serialize)] // to do: add to json, to json pretty
#[serde(rename_all(serialize = "camelCase"))]
pub struct GoesrHotspotSet {
    pub sat_id: u32,
    #[serde(serialize_with = "odin_common::datetime::ser_epoch_millis")]
    pub date: DateTime<Utc>,
    pub source: Arc<String>,
    pub hotspots: Vec<GoesrHotspot>,
    //--- stats
    pub n_good: usize,
    pub n_high: usize,
    pub n_medium: usize,
    pub n_low: usize,
}

impl GoesrHotspotSet {
    pub fn new(data: &GoesrData, hotspot_vec: Vec<GoesrHotspot>) -> Self {
        let mut n_good = 0;
        let mut n_high = 0;
        let mut n_medium = 0;
        let mut n_low = 0;
        for h in &hotspot_vec {
            if h.is_good_pixel() {
                n_good += 1;
            }
            if h.is_high_probability_pixel() {
                n_high += 1;
            } else if h.is_medium_probability_pixel() {
                n_medium += 1;
            } else if h.is_low_probability_pixel() {
                n_low += 1;
            }
        }

        GoesrHotspotSet {
            date: data.date.clone(),
            sat_id: data.sat_id,
            source: data.source.clone(),
            hotspots: hotspot_vec,
            n_good,
            n_high,
            n_medium,
            n_low,
        }
    }
    pub fn to_json_pretty(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(&self)?)
    }
    pub fn to_json(&self) -> Result<String> {
        Ok(serde_json::to_string(&self)?)
    }

    pub async fn fill_in_position_heights(&mut self, dem: &DemSource) -> Result<()> {
        let hotspots = &mut self.hotspots;
        let ps: Vec<(f64, f64)> = hotspots
            .iter()
            .map(|h| {
                let pos = &h.position;
                (pos.longitude_degrees(), pos.latitude_degrees())
            })
            .collect();

        let heights = dem.get_heights(Some(0.0), &ps).await?;

        for i in 0..ps.len() {
            let hotspot = &mut hotspots[i];
            let pos = &mut hotspot.position;
            pos.set_altitude_meters(heights[i]);
        }
        Ok(())
    }
}

/// data structure to keep the max_capacity last GoesrHotspotSet items, with newest one first
#[derive(Debug, Clone, Serialize)]
pub struct GoesrHotspotStore {
    hotspots: VecDeque<GoesrHotspotSet>,
    max_capacity: usize,
}

impl GoesrHotspotStore {
    pub fn new(capacity: usize) -> Self {
        GoesrHotspotStore {
            hotspots: VecDeque::with_capacity(capacity),
            max_capacity: capacity,
        }
    }
    pub fn update_hotspots(&mut self, new_hotspots: GoesrHotspotSet) -> () {
        // if vec is not max add in - assume update is from newer date
        if self.hotspots.len() < self.max_capacity {
            self.hotspots.push_front(new_hotspots);
        } else {
            // remove last, add newest
            self.hotspots.pop_back();
            self.hotspots.push_front(new_hotspots);
        }
    }

    pub fn initialize_hotspots(&mut self, init_hotspots: Vec<GoesrHotspotSet>) -> () {
        for hs in init_hotspots {
            self.hotspots.push_front(hs);
        }
    }

    /// note this iterates old-to-new, i.e. the newest entry comes last
    pub fn iter_old_to_new<'a>(&'a self) -> impl Iterator<Item = &'a GoesrHotspotSet> {
        self.hotspots.iter().rev()
    }

    pub fn to_json_pretty(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(&self.hotspots)?)
    }
}

/* #endregion GoesR data structure */

/* #region GOES-R filename encoding *************************************************************************************/

lazy_static! {
    static ref FILENAME_RE: Regex =
        Regex::new(r#"(?:.*/)?(.*)_([^-]*)-([^-]*)-([^-]+)-(.*)_G(.*)_s(.*)_e(.*)_c(.*)\.(.*)"#)
            .unwrap();
    static ref DTG_RE: Regex = Regex::new(r#"(\d\d\d\d)(\d\d\d)(\d\d)(\d\d)(\d\d)(\d)"#).unwrap();
}

/// file info as encoded in files downloaded from AWS S3
/// see (GOES-R Series Product Guide)[<https://www.goes-r.gov/products/docs/PUG-L2+-vol5.pdf>] (pg 608)
/// schema:
///         «sys_env» _ «instrument» - «level» - «product» - «mode» _G «sat_id» _s «start-time» _e «end-time» _c «create-time» .nc
///
/// times are in UTC and specified as
///        yyyy : year
///         ddd : day of year (001-366)
///          HH : UTC hour of day (00-23)
///          MM : minutes (00-59)
///          SS : seconds (00-59)
///           s : tenths of second (0-9)
///
/// example: `OR_ABI-L2-FDCC-M6_G16_s20241380556172_e20241380558545_c20241380559122.nc`
#[derive(Debug)]
pub struct GoesrFileInfo {
    pub sys_env: String,    // e.g. "OR": operational realtime
    pub instrument: String, // e.g. "ABI"
    pub level: String,      // e.g. "L2"
    pub product: String,    // e.g. FDCC
    pub mode: String,       // e.g. "M6"
    pub sat_id: u32,        // SATCAT, e.g. 41866
    pub start_time: DateTime<Utc>,
    pub end_time: DateTime<Utc>,
    pub create_time: DateTime<Utc>,
}

/// parse GoesrFileInfo from given pathname
pub fn parse_filename(path: impl AsRef<Path>) -> Option<GoesrFileInfo> {
    let path: &Path = path.as_ref();
    let filename = path.file_name()?.to_str()?;

    if_let! {
        Some(cap) = FILENAME_RE.captures(filename),
        11 = cap.len(),
        sys_env = cap[1].to_string(),
        instrument = cap[2].to_string(),
        level = cap[3].to_string(),
        product = cap[4].to_string(),
        mode = cap[5].to_string(),
        Ok(sat_id) = cap[6].parse::<u32>(),
        Some(start_time) = parse_goesr_dtg( &cap[7]),
        Some(end_time) = parse_goesr_dtg( &cap[8]),
        Some(create_time) = parse_goesr_dtg(&cap[9]) => {
            return Some( GoesrFileInfo{sys_env,instrument,level,product,mode,sat_id,start_time,end_time,create_time} )
        }
    }
    None
}

pub fn parse_goesr_dtg(s: &str) -> Option<DateTime<Utc>> {
    if_let! {
        Some(cap) = DTG_RE.captures(s),
        7 = cap.len(),
        Ok(year) = cap[1].parse::<i32>(),
        Ok(doy) = cap[2].parse::<u32>(),
        Ok(hour) = cap[3].parse::<u32>(),
        Ok(min) = cap[4].parse::<u32>(),
        Ok(sec) = cap[5].parse::<u32>(),
        Ok(dec) = cap[6].parse::<u32>(),
        Some(nd) = NaiveDate::from_yo_opt( year, doy),
        Some(nt) = NaiveTime::from_hms_milli_opt(hour, min, sec, dec * 100) => {
            return Some( NaiveDateTime::new( nd, nt).and_utc() )
        }
    }
    None
}

pub fn parse_goesr_create_dtg(path: impl AsRef<Path>) -> Option<DateTime<Utc>> {
    let path: &Path = path.as_ref();
    let filename = path.file_name()?.to_str()?;
    filename
        .rfind("_c")
        .and_then(|idx| parse_goesr_dtg(&filename[idx + 2..]))
}

/* #endregion GOES-R filename encoding */

/* #region S3 support *************************************************************************************************/

/// the S3 object prefix (some sort of a path) for GoesR. Built from year, day-of-year and hour
fn get_prefix(dt: DateTime<Utc>, source: &str) -> String {
    format!(
        "{}/{}/{:03}/{:02}/",
        source,
        dt.year(),
        dt.ordinal(),
        dt.hour()
    )
}

/// return all objects within the given duration, in ascending time order (newest last)
/// Use this for getting initial data
pub async fn get_most_recent_objects(
    client: &S3Client,
    bucket: &str,
    source: &str,
    dur: Duration,
    now: DateTime<Utc>,
) -> Result<Vec<S3Object>> {
    let dt_start = now - dur;
    let hours = dur.as_secs() as i64 / 3600;
    let mut objects: Vec<S3Object> = Vec::with_capacity(12 * (hours + 1) as usize); // assuming update interval is 5min

    for h in (0..=hours).rev() {
        let dt = now - TimeDelta::hours(h);
        let prefix = get_prefix(dt, source);
        let mut objs = get_s3_objects(client, bucket, &prefix, None).await?;

        for o in objs {
            if o.is_newer(dt_start) {
                objects.push(o)
            }
        }
    }

    Ok(objects)
}

/// return all objects since the given last one, in ascending time order (newest last)
/// Use this for getting updates
pub async fn get_objects_since_last(
    client: &S3Client,
    bucket: &str,
    source: &str,
    last_obj: &S3Object,
    now: DateTime<Utc>,
) -> Result<Vec<S3Object>> {
    let key = last_obj.key().ok_or(OdinGoesrError::NoObjectKeyError())?;
    let dt_start = parse_goesr_create_dtg(key).ok_or(OdinGoesrError::NoObjectDateError())?;
    let hours = (full_hour(&now) - full_hour(&dt_start)).num_hours();
    let mut objects: Vec<S3Object> = Vec::with_capacity(12 * (hours + 1) as usize); // assuming update interval is 5min

    for h in (0..=hours).rev() {
        let dt = now - TimeDelta::hours(h);
        let prefix = get_prefix(dt, source);
        let marker = if h == hours { Some(key) } else { None };

        let mut objs = get_s3_objects(client, bucket, &prefix, marker).await?;
        for o in objs {
            if o.is_newer(dt_start) && o.is_older_or_equal(now) {
                objects.push(o)
            }
        }
    }

    Ok(objects)
}

// get all S3Objects either from last downloaded one or as a fallback since the provided DateTime<Utc>
pub async fn get_objects_since(
    client: &S3Client,
    bucket: &str,
    source: &str,
    last_obj: &Option<S3Object>,
    dt: DateTime<Utc>,
    now: DateTime<Utc>,
) -> Result<Vec<S3Object>> {
    if let Some(last_obj) = last_obj {
        get_objects_since_last(&client, bucket, &source, &last_obj, now).await
    } else {
        get_most_recent_objects(&client, bucket, &source, (now - dt).to_std()?, now).await
    }
}

pub async fn download_and_read_objects(
    client: &S3Client,
    bucket: &str,
    source: &Arc<String>,
    sat_id: u32,
    data_dir: &PathBuf,
    objs: &Vec<S3Object>,
) -> Result<Vec<GoesrHotspotSet>> {
    let mut hotspots: Vec<GoesrHotspotSet> = Vec::with_capacity(objs.len());

    for obj in objs {
        let gdata = get_goesr_data(client, obj, data_dir, bucket, source.clone(), sat_id).await?;
        match read_goesr_data(&gdata) {
            Ok(hs) => hotspots.push(hs),
            Err(e) => warn!("error parsing GOES-R data: {e:?}"),
        }
    }

    Ok(hotspots)
}

pub async fn get_goesr_data(
    client: &S3Client,
    obj: &S3Object,
    path: &PathBuf,
    bucket: &str,
    source: Arc<String>,
    sat_id: u32,
) -> Result<GoesrData> {
    if obj.is_dated() {
        let date = obj.date();
        let file = download_s3_object(client, bucket, obj, path).await?;
        let data = GoesrData {
            sat_id,
            file,
            source,
            date,
        };
        Ok(data)
    } else {
        Err(OdinGoesrError::NoObjectDateError())
    }
}

/* #endregion S3 support */

/* #region hotspot parsing *************************************************************************************************/

fn find_fire_pixels_in_slice(i1: usize, row: &[u16], grid_points: &mut Vec<GridPoint<u16>>) {
    for i0 in 0..row.len() {
        let mask = row[i0];
        if mask >= 10 && mask <= 35 {
            grid_points.push(GridPoint {
                i0,
                i1,
                value: mask,
            })
        }
    }
}

/// the stored values of `var` at the grid points `pts`, with nodata (and unreadable) values replaced by `sub_nodata`
fn grid_point_values<T: Pixel + Into<f64>, U> (path: &Path, var: &str, sub_nodata: T, pts: &[GridPoint<U>]) -> Result<Vec<T>> {
    let reader = RasterReader::open_nc_var(path, var)?;
    let nodata = reader.nodata(1);
    Ok(pts.iter().map(|p| {
        let v = reader.read_value::<T>(1, p.i0, p.i1).unwrap_or(sub_nodata);
        if nodata.is_some_and(|nd| v.into() == nd) { sub_nodata } else { v }
    }).collect())
}

/// the linear (physical) coordinate range of a 1D (scaled) netCDF coordinate variable
fn linear_range(path: &Path, var: &str) -> Result<LinearRange<f64>> {
    let reader = RasterReader::open_nc_var(path, var)?;
    let n = reader.grid().width;
    let bi = reader.band_info(1);
    let scale = bi.and_then(|b| b.scale).unwrap_or(1.0);
    let offset = bi.and_then(|b| b.offset).unwrap_or(0.0);

    // based on the whole range to minimize truncation errors
    let first = reader.read_value::<f64>(1, 0, 0)? * scale + offset;
    let last = reader.read_value::<f64>(1, n - 1, 0)? * scale + offset;
    let inc = if n > 1 { (last - first) / ((n - 1) as f64) } else { 0.0 }; // n values span n-1 increments
    Ok(LinearRange::new(first, inc, n))
}

pub fn read_goesr_data(data: &GoesrData) -> Result<GoesrHotspotSet> {
    let path = data.file.as_path();
    let mask = RasterReader::open_nc_var(path, "Mask")?;
    let proj = GoesrProjection::from_metadata(mask.metadata())?;
    let mut hs: Vec<GridPoint<u16>> = Vec::new();
    for i1 in 0..mask.grid().height { // row by row to avoid reading full disk grids at once
        let row = mask.read_window::<u16>(1, 0, i1, mask.grid().width, 1)?;
        find_fire_pixels_in_slice(i1, &row, &mut hs);
    }

    let area: Vec<f32> = grid_point_values(path, "Area", f32::NAN, &hs)?;
    let power: Vec<f32> = grid_point_values(path, "Power", f32::NAN, &hs)?;
    let temp: Vec<f32> = grid_point_values(path, "Temp", f32::NAN, &hs)?;
    let dqf: Vec<u8> = grid_point_values(path, "DQF", DQF_UNKNOWN, &hs)?;

    let x_range = linear_range(path, "x")?;
    let y_range = linear_range(path, "y")?;

    let mut hotspots: Vec<GoesrHotspot> = Vec::with_capacity(hs.len());
    for (i, p) in hs.iter().enumerate() {
        let center = proj.geo3_from_instrument_angles(x_range.at(p.i0), y_range.at(p.i1), 0.0); // height filled in later
        let bounds = get_bounds(&proj, &x_range, &y_range, &p);

        if !temp[i].is_nan() {
            let hotspot = GoesrHotspot::new(
                data,
                p.value,
                temp[i] as u16,
                power[i],
                dqf[i],
                area[i] as u16,
                bounds,
                center,
            );
            hotspots.push(hotspot)
        }
    }

    Ok(GoesrHotspotSet::new(data, hotspots))
}

/* #endregion hotspot parsing */
