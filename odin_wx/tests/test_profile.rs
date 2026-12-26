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

use chrono::{DateTime, TimeZone, Utc};
use odin_common::geo::GeoPoint;
use odin_wx::{Result, profile::*};

fn t(h: u32) -> DateTime<Utc> { Utc.with_ymd_and_hms(2026, 8, 1, h, 0, 0).unwrap() }

fn ws(z: f32, u: f32, v: f32) -> WindSample { WindSample { z, u, v, t: 10.0, rh: 0.5 } }

/// 2 points (lon -122 and -121.9 at lat 37), 3 levels, 2 time steps. Point 0 is at 500m elevation which puts
/// its 1000hPa level below ground
fn test_profiles(ti: usize) -> WindProfiles {
    let levels = vec![ProfileLevel::Isobaric(1000.0), ProfileLevel::Isobaric(850.0), ProfileLevel::Isobaric(700.0)];
    let points = vec![ProfilePoint::new(-122.0, 37.0, 500.0), ProfilePoint::new(-121.9, 37.0, 0.0)];
    let k = ti as f32;
    let data = vec![
        ws(100.0, 99.0, 99.0), ws(1500.0, 10.0 + k, 0.0), ws(3000.0, 20.0 + k, 0.0),   // point 0
        ws(100.0, 0.0, 4.0),   ws(1500.0, 0.0, 10.0),     ws(3000.0, 0.0, 20.0),       // point 1
    ];
    WindProfiles::new("test", "test", levels, vec![t(ti as u32)], points, data).unwrap()
}

#[test]
fn test_uv_conversion() {
    let (u, v) = uv_from_speed_dir(10.0, 270.0); // westerly wind blows towards east
    assert!((u - 10.0).abs() < 1e-9 && v.abs() < 1e-9);

    let (s, d) = speed_dir_from_uv(0.0, -5.0); // blowing towards south -> northerly
    assert!((s - 5.0).abs() < 1e-9 && d.abs() < 1e-9);

    let (s, d) = speed_dir_from_uv(-3.0, -3.0); // north-easterly
    assert!((s - 18f64.sqrt()).abs() < 1e-9 && (d - 45.0).abs() < 1e-9);
}

#[test]
fn test_met_helpers() {
    assert!((rh_from_dew_point(20.0, 20.0) - 1.0).abs() < 1e-9);
    let rh = rh_from_dew_point(30.0, 10.0);
    assert!(rh > 0.25 && rh < 0.32, "rh = {rh}");

    // 1000-500hPa thickness for a -10°C mean temperature layer is about 5.4km
    let dz = hypsometric_thickness(-10.0, 1000.0, 500.0);
    assert!(dz > 5300.0 && dz < 5450.0, "dz = {dz}");

    let t300 = isa_temperature_at(-15.0, 500.0, 300.0);
    assert!(t300 < -35.0 && t300 > -45.0, "t300 = {t300}");
}

#[test]
fn test_merge_and_access() -> Result<()> {
    let wp = WindProfiles::from_time_steps(vec![test_profiles(1), test_profiles(0)])?;
    assert_eq!(wp.n_times(), 2);
    assert_eq!(wp.times, vec![t(0), t(1)]);
    assert_eq!(wp.sample(1, 0, 1).unwrap().u, 11.0);

    // below-ground level of point 0 has to be filtered
    let vp = wp.valid_wind_profile(0, 0);
    assert_eq!(vp.len(), 2);
    assert_eq!(vp[0].z, 1500.0);

    let mp = wp.mean_profile(0);
    assert_eq!(mp[0].u, 0.0); // only point 1 is above ground
    assert_eq!(mp[1].u, 5.0);

    // duplicated time steps are rejected
    assert!(WindProfiles::from_time_steps(vec![test_profiles(0), test_profiles(0)]).is_err());
    Ok(())
}

#[test]
fn test_wind_at() -> Result<()> {
    let wp = WindProfiles::from_time_steps(vec![test_profiles(0), test_profiles(1)])?;
    let p0 = GeoPoint::from_lon_lat_degrees(-122.0, 37.0);

    // exact point, mid-level height, first time step
    let (u, v) = wp.wind_at(&p0, 2250.0, &t(0)).unwrap();
    assert!((u - 15.0).abs() < 1e-6 && v.abs() < 1e-6, "{u},{v}");

    // time interpolation (u changes by 1 between steps)
    let (u, _) = wp.wind_at(&p0, 2250.0, &Utc.with_ymd_and_hms(2026, 8, 1, 0, 30, 0).unwrap()).unwrap();
    assert!((u - 15.5).abs() < 1e-6, "{u}");

    // below lowest valid level uses lowest value, above top is None
    let (u, _) = wp.wind_at(&p0, 600.0, &t(0)).unwrap();
    assert!((u - 10.0).abs() < 1e-6, "{u}");
    assert!(wp.wind_at(&p0, 5000.0, &t(0)).is_none());

    // outside time range
    assert!(wp.wind_at(&p0, 2000.0, &t(2)).is_none());

    // midway between points: equal weights
    let pm = GeoPoint::from_lon_lat_degrees(-121.95, 37.0);
    let (u, v) = wp.wind_at(&pm, 1500.0, &t(0)).unwrap();
    assert!((u - 5.0).abs() < 1e-6 && (v - 5.0).abs() < 1e-6, "{u},{v}");
    Ok(())
}

#[test]
fn test_json_nan_roundtrip() -> Result<()> {
    let levels = vec![ProfileLevel::Isobaric(850.0), ProfileLevel::AboveGround(80.0)];
    let points = vec![ProfilePoint::new(-122.0, 37.0, f32::NAN)];
    let data = vec![WindSample { z: 1500.0, u: 1.0, v: 2.0, t: f32::NAN, rh: f32::NAN }, WindSample::MISSING];
    let wp = WindProfiles::new("test", "test", levels, vec![t(0)], points, data)?;

    let json = serde_json::to_string(&wp).unwrap();
    assert!(json.contains("null"));
    let wp2: WindProfiles = serde_json::from_str(&json).unwrap();
    assert_eq!(wp2.levels, wp.levels);
    assert!(wp2.sample(0, 0, 0).unwrap().t.is_nan());
    assert_eq!(wp2.sample(0, 0, 0).unwrap().v, 2.0);
    assert!(!wp2.sample(0, 0, 1).unwrap().has_wind());
    Ok(())
}
