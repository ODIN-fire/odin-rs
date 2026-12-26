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

//! source independent vertical wind (and temperature/humidity) profiles as provided by weather models
//! (e.g. from pressure level data of `odin_openmeteo` or `odin_hrrr`).
//!
//! The main use is to obtain the ambient (synoptic) wind at heights that are not significantly influenced by
//! surface friction or fire induced circulation, e.g. to estimate smoke plume drift from `odin_nexrad` reflectivity
//! volumes, or as input for ember transport/spotting models.
//!
//! Profiles are stored for a set of (generally irregular) horizontal sample points, a list of time steps and a fixed
//! list of vertical levels. Each sample has its own geopotential height since pressure levels are not at constant
//! altitude. Missing values (e.g. pressure levels below ground or fields not provided by the source) are stored as NaN
//! (serialized as JSON `null`).

use std::fmt;
use serde::{Serialize, Deserialize, Serializer, Deserializer};
use chrono::{DateTime, Utc};

use odin_common::geo::{GeoPoint, GeoRect};
use crate::{Result, errors::OdinWxError};

/// the kind of vertical level a profile sample refers to
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ProfileLevel {
    /// isobaric level in hPa
    Isobaric(f32),
    /// fixed height above ground level in meters
    AboveGround(f32),
}

impl fmt::Display for ProfileLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProfileLevel::Isobaric(p) => write!(f, "{p}hPa"),
            ProfileLevel::AboveGround(h) => write!(f, "{h}m"),
        }
    }
}

/// horizontal sample location of a profile
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ProfilePoint {
    /// longitude in degrees
    pub lon: f64,
    /// latitude in degrees
    pub lat: f64,
    /// ground elevation above MSL in meters (NaN if unknown)
    #[serde(with = "nan_f32")]
    pub elev: f32,
}

impl ProfilePoint {
    pub fn new(lon: f64, lat: f64, elev: f32) -> Self { ProfilePoint { lon, lat, elev } }
    pub fn geo_point(&self) -> GeoPoint { GeoPoint::from_lon_lat_degrees(self.lon, self.lat) }
}

/// a single profile sample. All values are in SI-ish units as used by the weather model sources.
/// Unavailable values are NaN
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindSample {
    /// geopotential height above MSL in meters
    #[serde(with = "nan_f32")]
    pub z: f32,
    /// eastward (earth relative) wind component in m/s
    #[serde(with = "nan_f32")]
    pub u: f32,
    /// northward (earth relative) wind component in m/s
    #[serde(with = "nan_f32")]
    pub v: f32,
    /// temperature in °C
    #[serde(with = "nan_f32")]
    pub t: f32,
    /// relative humidity as ratio [0..1]
    #[serde(with = "nan_f32")]
    pub rh: f32,
}

impl WindSample {
    pub const MISSING: WindSample = WindSample { z: f32::NAN, u: f32::NAN, v: f32::NAN, t: f32::NAN, rh: f32::NAN };

    pub fn has_wind(&self) -> bool { self.z.is_finite() && self.u.is_finite() && self.v.is_finite() }

    /// horizontal wind speed in m/s
    pub fn speed(&self) -> f32 { (self.u * self.u + self.v * self.v).sqrt() }

    /// meteorological wind direction (where the wind is coming from) in degrees [0..360)
    pub fn direction(&self) -> f32 { speed_dir_from_uv(self.u as f64, self.v as f64).1 as f32 }
}

impl Default for WindSample {
    fn default() -> Self { WindSample::MISSING }
}

/// a set of vertical profiles for given sample points and time steps.
/// The `data` vector is stored in `[time][point][level]` order
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindProfiles {
    /// name of the service that provided the data (e.g. "openmeteo" or "hrrr")
    pub source: String,
    /// name of the weather model (e.g. "ncep_hrrr_conus")
    pub model: String,
    /// bounding box of the sample points
    pub bbox: GeoRect,
    pub levels: Vec<ProfileLevel>,
    pub times: Vec<DateTime<Utc>>,
    pub points: Vec<ProfilePoint>,
    data: Vec<WindSample>,
}

/// number of nearest sample points used for horizontal inverse distance weighted interpolation
pub const IDW_NEIGHBORS: usize = 4;

impl WindProfiles {

    pub fn new(source: impl ToString, model: impl ToString, levels: Vec<ProfileLevel>, times: Vec<DateTime<Utc>>,
               points: Vec<ProfilePoint>, data: Vec<WindSample>) -> Result<Self> {
        let n = levels.len() * times.len() * points.len();
        if data.len() != n {
            return Err(OdinWxError::OpFailedError(format!("inconsistent profile data size {} (expected {n})", data.len())))
        }
        if points.is_empty() || levels.is_empty() || times.is_empty() {
            return Err(OdinWxError::OpFailedError("empty wind profiles".into()))
        }
        if !times.is_sorted() {
            return Err(OdinWxError::OpFailedError("wind profile time steps not sorted".into()))
        }
        let bbox = points_bbox(&points);

        Ok(WindProfiles { source: source.to_string(), model: model.to_string(), bbox, levels, times, points, data })
    }

    /// merge single (or multi) time step profiles that have the same points and levels into one instance.
    /// Profiles are sorted by time
    pub fn from_time_steps(mut steps: Vec<WindProfiles>) -> Result<Self> {
        if steps.is_empty() { return Err(OdinWxError::OpFailedError("no wind profile time steps".into())) }
        steps.sort_by_key(|s| s.times[0]);

        let mut it = steps.into_iter();
        let mut res = it.next().unwrap();
        for s in it {
            if s.levels != res.levels || s.points.len() != res.points.len() ||
               s.points.iter().zip(res.points.iter()).any(|(a, b)| a.lon != b.lon || a.lat != b.lat) {
                return Err(OdinWxError::OpFailedError("incompatible wind profile time steps".into()))
            }
            if s.times[0] <= *res.times.last().unwrap() {
                return Err(OdinWxError::OpFailedError(format!("duplicated wind profile time step {}", s.times[0])))
            }
            res.times.extend(s.times);
            res.data.extend(s.data);
        }
        Ok(res)
    }

    pub fn n_levels(&self) -> usize { self.levels.len() }
    pub fn n_points(&self) -> usize { self.points.len() }
    pub fn n_times(&self) -> usize { self.times.len() }

    pub fn data(&self) -> &[WindSample] { &self.data }

    #[inline]
    fn index(&self, ti: usize, pi: usize, li: usize) -> usize {
        (ti * self.points.len() + pi) * self.levels.len() + li
    }

    /// the sample for time step, point and level indices
    pub fn sample(&self, ti: usize, pi: usize, li: usize) -> Option<&WindSample> {
        if ti < self.times.len() && pi < self.points.len() && li < self.levels.len() {
            Some(&self.data[self.index(ti, pi, li)])
        } else { None }
    }

    /// all level samples for the given time step and point indices (in `levels` order)
    pub fn profile(&self, ti: usize, pi: usize) -> Option<&[WindSample]> {
        if ti < self.times.len() && pi < self.points.len() {
            let i0 = self.index(ti, pi, 0);
            Some(&self.data[i0..i0 + self.levels.len()])
        } else { None }
    }

    /// the valid wind samples (finite height/wind and not below ground) of a point profile, sorted by height
    pub fn valid_wind_profile(&self, ti: usize, pi: usize) -> Vec<WindSample> {
        let mut v: Vec<WindSample> = Vec::with_capacity(self.levels.len());
        if let Some(prof) = self.profile(ti, pi) {
            let elev = self.points[pi].elev;
            for s in prof {
                if s.has_wind() && !(elev.is_finite() && s.z < elev) {
                    v.push(*s)
                }
            }
            v.sort_by(|a, b| a.z.total_cmp(&b.z));
        }
        v
    }

    /// the area average of valid wind samples per level for given time step index (NaN if a level has no valid samples)
    pub fn mean_profile(&self, ti: usize) -> Vec<WindSample> {
        let nl = self.levels.len();
        let mut sums = vec![[0f64; 5]; nl];
        let mut counts = vec![[0usize; 5]; nl];

        for pi in 0..self.points.len() {
            let elev = self.points[pi].elev;
            if let Some(prof) = self.profile(ti, pi) {
                for (li, s) in prof.iter().enumerate() {
                    if s.z.is_finite() && elev.is_finite() && s.z < elev { continue } // below ground
                    for (k, x) in [s.z, s.u, s.v, s.t, s.rh].iter().enumerate() {
                        if x.is_finite() { sums[li][k] += *x as f64; counts[li][k] += 1; }
                    }
                }
            }
        }

        let avg = |li: usize, k: usize| if counts[li][k] > 0 { (sums[li][k] / counts[li][k] as f64) as f32 } else { f32::NAN };
        (0..nl).map(|li| WindSample { z: avg(li, 0), u: avg(li, 1), v: avg(li, 2), t: avg(li, 3), rh: avg(li, 4) }).collect()
    }

    /// interpolated (u,v) wind components in m/s at given position, height above MSL and time.
    /// This uses linear interpolation in time and height, and inverse distance weighting over the [`IDW_NEIGHBORS`]
    /// nearest sample points. Heights below the lowest valid sample of a point profile return the lowest sample
    /// value, heights above the highest valid sample are not interpolated.
    /// Returns None if time is outside of the covered interval or no valid sample is found
    pub fn wind_at(&self, pos: &GeoPoint, z: f64, time: &DateTime<Utc>) -> Option<(f64, f64)> {
        let (ti0, ti1, r) = self.time_bracket(time)?;
        let neighbors = self.nearest_points(pos, IDW_NEIGHBORS);

        let uv0 = self.idw_wind(&neighbors, ti0, z)?;
        if ti1 == ti0 || r == 0.0 {
            Some(uv0)
        } else {
            let uv1 = self.idw_wind(&neighbors, ti1, z)?;
            Some((uv0.0 + r * (uv1.0 - uv0.0), uv0.1 + r * (uv1.1 - uv0.1)))
        }
    }

    /// get bracketing time indices and fraction for given time
    fn time_bracket(&self, time: &DateTime<Utc>) -> Option<(usize, usize, f64)> {
        let n = self.times.len();
        if *time < self.times[0] || *time > self.times[n - 1] { return None }

        let i1 = self.times.partition_point(|t| t < time);
        if self.times[i1] == *time {
            Some((i1, i1, 0.0))
        } else {
            let i0 = i1 - 1; // can't underflow since time > times[0]
            let dt = (self.times[i1] - self.times[i0]).num_milliseconds() as f64;
            let d = (*time - self.times[i0]).num_milliseconds() as f64;
            Some((i0, i1, d / dt))
        }
    }

    /// indices and (equirectangular) squared distances of the n nearest sample points
    /// (brute force - profile point sets are small and queries are not in a hot loop)
    fn nearest_points(&self, pos: &GeoPoint, n: usize) -> Vec<(usize, f64)> {
        let lon = pos.longitude_degrees();
        let lat = pos.latitude_degrees();
        let cos_lat = lat.to_radians().cos();

        let mut d: Vec<(usize, f64)> = self.points.iter().enumerate().map(|(i, p)| {
            let dx = (p.lon - lon) * cos_lat;
            let dy = p.lat - lat;
            (i, dx * dx + dy * dy)
        }).collect();

        let n = n.min(d.len());
        if n < d.len() {
            d.select_nth_unstable_by(n, |a, b| a.1.total_cmp(&b.1));
            d.truncate(n);
        }
        d
    }

    fn idw_wind(&self, neighbors: &[(usize, f64)], ti: usize, z: f64) -> Option<(f64, f64)> {
        let mut su = 0.0;
        let mut sv = 0.0;
        let mut sw = 0.0;

        for (pi, d2) in neighbors {
            if let Some((u, v)) = vertical_interpolation(&self.valid_wind_profile(ti, *pi), z) {
                if *d2 < 1e-12 { return Some((u, v)) } // exact hit
                let w = 1.0 / d2; // inverse squared distance
                su += w * u;
                sv += w * v;
                sw += w;
            }
        }

        if sw > 0.0 { Some((su / sw, sv / sw)) } else { None }
    }
}

/// linear height interpolation of (u,v) within a valid, height sorted profile
pub fn vertical_interpolation(prof: &[WindSample], z: f64) -> Option<(f64, f64)> {
    let first = prof.first()?;
    let last = prof.last()?;

    if z <= first.z as f64 {
        Some((first.u as f64, first.v as f64))
    } else if z > last.z as f64 {
        None
    } else {
        let i1 = prof.partition_point(|s| (s.z as f64) < z);
        let s1 = &prof[i1];
        if i1 == 0 { return Some((s1.u as f64, s1.v as f64)) }
        let s0 = &prof[i1 - 1];
        let dz = (s1.z - s0.z) as f64;
        let r = if dz > 0.0 { (z - s0.z as f64) / dz } else { 0.0 };
        Some((s0.u as f64 + r * (s1.u - s0.u) as f64, s0.v as f64 + r * (s1.v - s0.v) as f64))
    }
}

fn points_bbox(points: &[ProfilePoint]) -> GeoRect {
    let mut w = f64::MAX; let mut s = f64::MAX; let mut e = f64::MIN; let mut n = f64::MIN;
    for p in points {
        w = w.min(p.lon); e = e.max(p.lon);
        s = s.min(p.lat); n = n.max(p.lat);
    }
    GeoRect::from_wsen_degrees(w, s, e, n)
}

/* #region meteorological helpers ************************************************************************************/

const G0: f64 = 9.80665;    // standard gravity [m/s²]
const RD: f64 = 287.05;     // gas constant for dry air [J/(kg K)]
const ISA_LAPSE: f64 = 0.0065; // standard atmosphere temperature lapse rate [K/m]

/// earth relative (u,v) components in m/s from wind speed in m/s and meteorological direction in degrees
/// (direction the wind is coming from, 0° = north)
pub fn uv_from_speed_dir(speed: f64, dir_deg: f64) -> (f64, f64) {
    let a = dir_deg.to_radians();
    (-speed * a.sin(), -speed * a.cos())
}

/// wind speed and meteorological direction in degrees [0..360) from (u,v) components
pub fn speed_dir_from_uv(u: f64, v: f64) -> (f64, f64) {
    let speed = (u * u + v * v).sqrt();
    let dir = if speed > 0.0 { (u.atan2(v).to_degrees() + 180.0).rem_euclid(360.0) } else { 0.0 };
    (speed, dir)
}

/// relative humidity ratio [0..1] from temperature and dew point in °C (Magnus formula)
pub fn rh_from_dew_point(t_c: f64, td_c: f64) -> f64 {
    let es = |t: f64| (17.625 * t / (t + 243.04)).exp();
    (es(td_c) / es(t_c)).clamp(0.0, 1.0)
}

/// hypsometric layer thickness in meters between pressure levels `p_bottom` and `p_top` (any consistent unit)
/// for given layer mean (virtual) temperature in °C
pub fn hypsometric_thickness(t_mean_c: f64, p_bottom: f64, p_top: f64) -> f64 {
    (RD * (t_mean_c + 273.15) / G0) * (p_bottom / p_top).ln()
}

/// temperature in °C at pressure level `p` extrapolated from a known temperature `t_ref_c` at `p_ref` along the
/// standard atmosphere lapse rate (only use this within the troposphere)
pub fn isa_temperature_at(t_ref_c: f64, p_ref: f64, p: f64) -> f64 {
    let t_ref = t_ref_c + 273.15;
    t_ref * (p / p_ref).powf(RD * ISA_LAPSE / G0) - 273.15
}

/* #endregion meteorological helpers */

/// serde helper to (de)serialize NaN f32 values as `null` (JSON does not support NaN)
pub mod nan_f32 {
    use super::*;

    pub fn serialize<S: Serializer>(x: &f32, s: S) -> std::result::Result<S::Ok, S::Error> {
        if x.is_finite() { s.serialize_f32(*x) } else { s.serialize_none() }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<f32, D::Error> {
        Ok(Option::<f32>::deserialize(d)?.unwrap_or(f32::NAN))
    }
}
