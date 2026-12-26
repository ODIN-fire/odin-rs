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

//! retrieval of vertical wind profiles (pressure level data) from Open-Meteo, as [`odin_wx::profile::WindProfiles`].
//!
//! Open-Meteo returns the native grid points of the requested model that are within the bounding box (e.g. the 3km
//! Lambert conformal grid for `ncep_hrrr_conus`). Responses are JSON with one entry per point, which can get large
//! (about 3.5kB per point and hour for the default levels), hence callers should restrict bounding box, time interval
//! and levels to what is needed. Responses are cached.

use std::{collections::HashMap, path::{Path, PathBuf}, fs};
use chrono::{DateTime, Utc, SecondsFormat};
use serde::Deserialize;

use odin_common::{
    datetime::dates_from_ymd_hm,
    fname::FilenameBuilder,
    geo::GeoRect,
    strings::format_float,
};
use odin_wx::profile::{ProfileLevel, ProfilePoint, WindProfiles, WindSample, uv_from_speed_dir};
use crate::{CACHE_DIR, OpenMeteoConfig, get_forecast_url, ids::ModelId, errors::{Result, op_failed}};

/// default pressure levels in hPa (covering plume heights up to about 12km). Note that availability depends on model
/// (HRRR and GFS support 25hPa steps up to 100hPa)
pub const DEFAULT_PRESSURE_LEVELS: &[u32] = &[
    1000, 975, 950, 925, 900, 875, 850, 825, 800, 775, 750, 725, 700, 675, 650, 625, 600, 575, 550, 525, 500,
    450, 400, 350, 300, 250, 200
];

/// default above ground levels in meters for which we retrieve (only) wind
pub const DEFAULT_AGL_WIND_LEVELS: &[u32] = &[10, 80];

/// the parameters of a wind profile query
#[derive(Debug, Clone)]
pub struct WindProfileQuery {
    pub model: ModelId,
    pub bbox: GeoRect,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    /// pressure levels in hPa
    pub levels: Vec<u32>,
    /// above ground levels in m (wind only)
    pub agl_levels: Vec<u32>,
}

impl WindProfileQuery {
    /// query with default levels. Start and end are truncated to full hours
    pub fn new(model: ModelId, bbox: GeoRect, start: DateTime<Utc>, end: DateTime<Utc>) -> Self {
        WindProfileQuery {
            model, bbox,
            start: odin_common::datetime::full_hour(&start),
            end: odin_common::datetime::full_hour(&end),
            levels: DEFAULT_PRESSURE_LEVELS.to_vec(),
            agl_levels: DEFAULT_AGL_WIND_LEVELS.to_vec()
        }
    }

    pub fn profile_levels(&self) -> Vec<ProfileLevel> {
        let mut v: Vec<ProfileLevel> = self.agl_levels.iter().map(|h| ProfileLevel::AboveGround(*h as f32)).collect();
        v.extend(self.levels.iter().map(|p| ProfileLevel::Isobaric(*p as f32)));
        v
    }

    pub fn fields(&self) -> String {
        let mut s = String::with_capacity(32 * (self.levels.len() * 5 + self.agl_levels.len() * 2));
        for h in &self.agl_levels {
            push_field(&mut s, "wind_speed_", *h, "m");
            push_field(&mut s, "wind_direction_", *h, "m");
        }
        for p in &self.levels {
            for f in ["wind_speed_", "wind_direction_", "geopotential_height_", "temperature_", "relative_humidity_"] {
                push_field(&mut s, f, *p, "hPa");
            }
        }
        s
    }

    /// the URL query string
    pub fn query(&self) -> String {
        format!("models={}&hourly={}&wind_speed_unit=ms&start_hour={}&end_hour={}&bounding_box={},{},{},{}",
            self.model.as_ref(), self.fields(),
            fmt_hour(&self.start), fmt_hour(&self.end),
            format_float(self.bbox.south().degrees(), 4), format_float(self.bbox.west().degrees(), 4),
            format_float(self.bbox.north().degrees(), 4), format_float(self.bbox.east().degrees(), 4))
    }

    /// cache filename for the (raw JSON) response, e.g.
    /// `wind-profiles__-122.2_37_-122_37.2__2026-12-21-0300z__3h__ncep_hrrr_conus__<hash>.json`.
    /// The hash covers the level selection
    pub fn cache_filename(&self) -> String {
        let hours = (self.end - self.start).num_hours().max(0) as u64;
        FilenameBuilder::new()
            .push_str("wind-profiles")
            .push_geo_rect(&self.bbox, 4)
            .push_hmz_dtg(&self.start)
            .push_hours_duration(std::time::Duration::from_secs(hours * 3600))
            .push_str(self.model.as_ref())
            .push_hash(&self.fields())
            .finish("json")
    }
}

fn push_field(s: &mut String, prefix: &str, n: u32, unit: &str) {
    if !s.is_empty() { s.push(',') }
    s.push_str(prefix);
    s.push_str(&n.to_string());
    s.push_str(unit);
}

fn fmt_hour(d: &DateTime<Utc>) -> String {
    d.format("%Y-%m-%dT%H:%M").to_string()
}

//--- response types

#[derive(Deserialize, Debug)]
struct ProfileLocationData {
    latitude: f64,
    longitude: f64,
    #[serde(default)]
    elevation: Option<f32>,
    hourly: ProfileHourly,
}

#[derive(Deserialize, Debug)]
struct ProfileHourly {
    #[serde(deserialize_with = "dates_from_ymd_hm")]
    time: Vec<DateTime<Utc>>,
    #[serde(flatten)]
    vars: HashMap<String, Vec<Option<f32>>>,
}

#[derive(Deserialize, Debug)]
#[serde(untagged)]
enum ProfileResponse {
    Many(Vec<ProfileLocationData>),
    One(ProfileLocationData),
    Error { reason: String },
}

/// parse an Open-Meteo pressure level JSON response into WindProfiles. Fields that are missing in the response
/// are set to NaN
pub fn parse_wind_profiles(json: &str, query: &WindProfileQuery) -> Result<WindProfiles> {
    let locs = match serde_json::from_str::<ProfileResponse>(json)? {
        ProfileResponse::Many(v) => v,
        ProfileResponse::One(l) => vec![l],
        ProfileResponse::Error { reason } => return Err(op_failed!("Open-Meteo error: {reason}")),
    };
    if locs.is_empty() { return Err(op_failed!("no profile locations in response")) }

    let times = locs[0].hourly.time.clone();
    let nt = times.len();
    let levels = query.profile_levels();
    let nl = levels.len();
    let np = locs.len();

    let mut data = vec![WindSample::MISSING; nt * np * nl];
    let mut points = Vec::with_capacity(np);

    for (pi, loc) in locs.iter().enumerate() {
        if loc.hourly.time != times { return Err(op_failed!("inconsistent time steps in response")) }
        let elev = loc.elevation.unwrap_or(f32::NAN);
        points.push(ProfilePoint::new(loc.longitude, loc.latitude, elev));

        let var = |name: String| loc.hourly.vars.get(&name);
        let val = |v: Option<&Vec<Option<f32>>>, ti: usize| v.and_then(|v| v.get(ti).copied().flatten()).unwrap_or(f32::NAN);

        for (li, level) in levels.iter().enumerate() {
            let (spd, dir, z, t, rh) = match level {
                ProfileLevel::AboveGround(h) => {
                    let h = *h as u32;
                    (var(format!("wind_speed_{h}m")), var(format!("wind_direction_{h}m")), None, None, None)
                }
                ProfileLevel::Isobaric(p) => {
                    let p = *p as u32;
                    (var(format!("wind_speed_{p}hPa")), var(format!("wind_direction_{p}hPa")),
                     var(format!("geopotential_height_{p}hPa")), var(format!("temperature_{p}hPa")),
                     var(format!("relative_humidity_{p}hPa")))
                }
            };

            for ti in 0..nt {
                let s = val(spd, ti);
                let d = val(dir, ti);
                let (u, v) = if s.is_finite() && d.is_finite() {
                    let (u, v) = uv_from_speed_dir(s as f64, d as f64);
                    (u as f32, v as f32)
                } else { (f32::NAN, f32::NAN) };

                let z = match level {
                    ProfileLevel::AboveGround(h) => elev + *h,
                    ProfileLevel::Isobaric(_) => val(z, ti),
                };

                data[(ti * np + pi) * nl + li] = WindSample { z, u, v, t: val(t, ti), rh: val(rh, ti) / 100.0 };
            }
        }
    }

    Ok(WindProfiles::new("openmeteo", query.model.as_ref(), levels, times, points, data)?)
}

/// retrieve wind profiles for given query, using a cached response in `dir` if it exists.
/// The response is only cached if it could be parsed
pub async fn get_cached_wind_profiles(config: &OpenMeteoConfig, query: &WindProfileQuery, dir: &Path) -> Result<WindProfiles> {
    let path = dir.join(query.cache_filename());

    if path.is_file() {
        let json = fs::read_to_string(&path)?;
        parse_wind_profiles(&json, query)

    } else {
        let url = get_forecast_url(config, &query.query());
        let response = reqwest::get(&url).await?;
        let status = response.status();
        let json = response.text().await?;
        if !status.is_success() {
            return Err(op_failed!("wind profile request failed with {status}: {}", json.chars().take(200).collect::<String>()))
        }

        let profiles = parse_wind_profiles(&json, query)?;
        let tmp_path = path.with_extension("tmp");
        fs::write(&tmp_path, &json)?;
        fs::rename(&tmp_path, &path)?;
        Ok(profiles)
    }
}

/// retrieve wind profiles using the default Open-Meteo cache dir
pub async fn get_wind_profiles(config: &OpenMeteoConfig, query: &WindProfileQuery) -> Result<WindProfiles> {
    get_cached_wind_profiles(config, query, CACHE_DIR.as_path()).await
}
