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

use odin_wx::profile::ProfileLevel;
use odin_hrrr::{Result, profile::read_wind_profile_file};

/// resources/hrrr-wind-profile.grib2 is a 7x8 cell `wind_profile` subset (Sierra Nevada, 2026-12-21 01:00Z)
#[test]
fn test_read_wind_profile() -> Result<()> {
    let wp = read_wind_profile_file("resources/hrrr-wind-profile.grib2")?;
    println!("{} points, levels: {:?}, times: {:?}", wp.n_points(), wp.levels, wp.times);
    let p = &wp.points[0];
    println!("p0: {p:?}");
    for s in wp.profile(0, 0).unwrap() {
        println!("  z={:7.0} spd={:5.1} dir={:5.0} t={:6.1} rh={:4.2}", s.z, s.speed(), s.direction(), s.t, s.rh);
    }

    assert_eq!(wp.n_points(), 56);
    assert_eq!(wp.n_times(), 1);
    assert_eq!(wp.levels.len(), 9);
    assert_eq!(wp.levels[0], ProfileLevel::AboveGround(10.0));
    assert_eq!(wp.levels[1], ProfileLevel::AboveGround(80.0));
    assert_eq!(wp.levels[2], ProfileLevel::Isobaric(1000.0));
    assert_eq!(wp.levels[8], ProfileLevel::Isobaric(250.0));

    // points have to be inside the requested subregion (-121.0,39.5 .. -120.8,39.7) plus about one cell margin
    assert!(wp.points.iter().all(|p| p.lon > -121.1 && p.lon < -120.7 && p.lat > 39.4 && p.lat < 39.8));

    // grid relative winds have to be rotated: the raw (grid relative) 500mb wind of p0 would be from ~234°, the earth
    // relative direction is ~219° (cross checked with Open-Meteo ncep_hrrr_conus data for the same time)
    let s500 = wp.sample(0, 0, 6).unwrap();
    assert!((s500.direction() - 219.0).abs() < 3.0, "{}", s500.direction());

    for pi in 0..wp.n_points() {
        let prof = wp.profile(0, pi).unwrap();
        // heights have to be (estimated) for all isobaric levels and increase monotonically
        let z: Vec<f32> = prof[2..].iter().map(|s| s.z).collect();
        assert!(z.iter().all(|z| z.is_finite()), "{z:?}");
        assert!(z.windows(2).all(|w| w[0] < w[1]), "{z:?}");
        // 925mb is between 1000 and 850mb, 250mb roughly at 10-11km
        assert!(z[6] > 9500.0 && z[6] < 11500.0, "{z:?}");
        // no temperature above 500mb
        assert!(prof[7].t.is_nan() && prof[3].t.is_finite());
        assert!(prof[4].rh > 0.0 && prof[4].rh <= 1.0);
    }
    Ok(())
}

/// the HRRR Lambert conformal grid x-axis is rotated counter-clockwise from true east by n*(lon0 - lon)
/// (n = sin(38.5°), lon0 = -97.5°), i.e. ~15° in California and 0° along the central meridian
#[test]
fn test_grid_rotation() -> Result<()> {
    use odin_hrrr::{grid_rotation_at, rotate_to_earth_relative};

    let info = odin_gdal::read_raster_info("resources/hrrr-wind-profile.grib2").unwrap();
    let crs = info.grid.crs.expect("no CRS in HRRR GRIB file");
    let lonlats = [(-122.0, 37.5), (-97.5, 38.5), (-75.0, 40.0)];
    let angles = grid_rotation_at(&crs, &lonlats, 300.0)?;

    let n = 38.5f64.to_radians().sin();
    for (&(lon, lat), &(sin_a, cos_a)) in lonlats.iter().zip(angles.iter()) {
        let a = (sin_a as f64).atan2(cos_a as f64).to_degrees();
        let expected = n * (-97.5 - lon);
        println!("lon={lon:7.1} lat={lat:5.1}: grid rotation {a:6.2}° (expected {expected:6.2}°)");
        assert!((a - expected).abs() < 0.1);
    }

    // flow along the grid x-axis in California is towards ENE (u>0, v>0)
    let (sin_a, cos_a) = angles[0];
    let (u, v) = rotate_to_earth_relative(10.0, 0.0, sin_a, cos_a);
    println!("grid (10,0) -> earth ({u:.2},{v:.2})");
    assert!((u - 9.65).abs() < 0.05 && (v - 2.63).abs() < 0.05);
    assert!(((u * u + v * v).sqrt() - 10.0).abs() < 1e-4);
    Ok(())
}
