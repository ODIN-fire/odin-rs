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

use std::fs;
use chrono::{TimeZone, Utc};
use odin_common::geo::GeoRect;
use odin_wx::profile::{ProfileLevel, uv_from_speed_dir};
use odin_openmeteo::{Result, ids::ModelId, profile::{WindProfileQuery, parse_wind_profiles}};

/// the query that was used to obtain resources/wind-profiles-hrrr.json
fn fixture_query() -> WindProfileQuery {
    let start = Utc.with_ymd_and_hms(2026, 12, 21, 3, 0, 0).unwrap();
    let end = Utc.with_ymd_and_hms(2026, 12, 21, 4, 0, 0).unwrap();
    let bbox = GeoRect::from_wsen_degrees(-122.05, 37.0, -122.0, 37.03);
    let mut q = WindProfileQuery::new(ModelId::ncep_hrrr_conus, bbox, start, end);
    q.levels = vec![1000, 850, 700, 500];
    q
}

#[test]
fn test_query() {
    let q = fixture_query();
    let qs = q.query();
    assert!(qs.contains("models=ncep_hrrr_conus"));
    assert!(qs.contains("wind_speed_unit=ms"));
    assert!(qs.contains("start_hour=2026-12-21T03:00&end_hour=2026-12-21T04:00"));
    assert!(qs.contains("wind_speed_80m,wind_direction_80m,wind_speed_1000hPa"));
    assert!(qs.contains("relative_humidity_500hPa"));

    let fname = q.cache_filename();
    assert!(fname.starts_with("wind-profiles__"), "{fname}");
    assert!(fname.contains("__2026-12-21-0300z__1h__ncep_hrrr_conus__"), "{fname}");

    let mut q2 = fixture_query();
    q2.levels.pop();
    assert_ne!(q2.cache_filename(), fname); // different levels have to result in different cache files
}

#[test]
fn test_parse() -> Result<()> {
    let q = fixture_query();
    let json = fs::read_to_string("resources/wind-profiles-hrrr.json")?;
    let wp = parse_wind_profiles(&json, &q)?;

    assert_eq!(wp.n_points(), 2);
    assert_eq!(wp.n_times(), 2);
    assert_eq!(wp.levels[0], ProfileLevel::AboveGround(10.0));
    assert_eq!(wp.levels[3], ProfileLevel::Isobaric(850.0));

    // values of the first point/time step in the fixture
    let p0 = &wp.points[0];
    assert_eq!(p0.elev, 151.0);

    let s = wp.sample(0, 0, 3).unwrap(); // 850hPa
    let (u, v) = uv_from_speed_dir(15.63, 280.0);
    assert!((s.u as f64 - u).abs() < 1e-3 && (s.v as f64 - v).abs() < 1e-3, "{s:?}");
    assert!((s.rh - 0.83).abs() < 1e-6);
    assert!(s.z > 1000.0 && s.z < 2000.0);

    let s80 = wp.sample(0, 0, 1).unwrap(); // 80m AGL
    assert_eq!(s80.z, 151.0 + 80.0);
    assert!(s80.t.is_nan());

    // 1000hPa (z=102m) is below the point elevation and has to be filtered from the valid profile
    let vp = wp.valid_wind_profile(0, 0);
    assert_eq!(vp.len(), wp.n_levels() - 1);
    assert!(vp.windows(2).all(|w| w[0].z <= w[1].z));

    // interpolation within covered heights
    let pos = p0.geo_point();
    assert!(wp.wind_at(&pos, 3000.0, &wp.times[0]).is_some());
    Ok(())
}

#[test]
fn test_error_response() {
    let q = fixture_query();
    let res = parse_wind_profiles(r#"{"error":true,"reason":"Data corrupted"}"#, &q);
    assert!(res.is_err());
}
