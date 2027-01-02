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

//! tests for the sensor independent true color functions (geometry, Rayleigh correction, swath resampling, RGBA output)

use chrono::{TimeZone, Utc};
use odin_gdal::{Crs, read_raster, read_raster_info, truecolor::*};

/// ECEF position of a geostationary satellite at `lon` \[deg\]
fn geo_sat_ecef (lon: f64)->[f64;3] {
    let r = 35786023.0 + EQ_RADIUS;
    [ r * lon.to_radians().cos(), r * lon.to_radians().sin(), 0.0 ]
}

#[test]
fn test_view_geometry () {
    let sat = geo_sat_ecef( -75.0);
    let v = sat_enu( &sat, 0.0, -75.0);
    assert!( (v[2] - 1.0).abs() < 1e-9); // sub-satellite point: satellite at zenith

    let v = sat_enu( &sat, 37.0, -122.0); // California: satellite to the south east
    assert!( v[0] > 0.0 && v[1] < 0.0 && v[2] > 0.0);
    let vza = v[2].acos().to_degrees();
    assert!( vza > 55.0 && vza < 65.0, "{vza}");

    // equinox, local solar noon at the equator: sun at zenith (within declination and equation of time errors)
    let sun = SunPosition::new( Utc.with_ymd_and_hms( 2026, 3, 20, 12, 7, 0).unwrap());
    let s = sun.enu( 0.0, 0.0);
    assert!( s[2].acos().to_degrees() < 1.0, "{s:?}");

    // June solstice noon at 23.44N: sun at zenith
    let sun = SunPosition::new( Utc.with_ymd_and_hms( 2026, 6, 21, 12, 2, 0).unwrap());
    assert!( sun.enu( 23.44, 0.0)[2].acos().to_degrees() < 1.0);
    let s = sun.enu( 23.44, -90.0); // 6:00 local solar time: sun in the north east, sin(elevation) = sin²(23.44°)
    let sin2 = 23.44f64.to_radians().sin().powi(2);
    assert!( (s[2] - sin2).abs() < 0.01 && s[0] > 0.8 && s[1] > 0.0, "{s:?}");
}

#[test]
fn test_zenith_azimuth () {
    let v = enu_from_zenith_azimuth( 0.0, 123.0);
    assert!( (v[2] - 1.0).abs() < 1e-12);
    let v = enu_from_zenith_azimuth( 90.0, 90.0); // horizon, east
    assert!( (v[0] - 1.0).abs() < 1e-12 && v[1].abs() < 1e-12 && v[2].abs() < 1e-12);
    let v = enu_from_zenith_azimuth( 60.0, 180.0); // south
    assert!( v[0].abs() < 1e-12 && (v[1] + 60f64.to_radians().sin()).abs() < 1e-12 && (v[2] - 0.5).abs() < 1e-12);

    // backscatter: sun and sensor in the same direction
    let s = enu_from_zenith_azimuth( 30.0, 45.0);
    assert!( (cos_scatter( &s, &s) + 1.0).abs() < 1e-12);
}

#[test]
fn test_rayleigh () {
    let (tb, tr, tn) = (rayleigh_optical_depth( 0.47), rayleigh_optical_depth( 0.64), rayleigh_optical_depth( 0.865));
    println!("tau: {tb:.4} {tr:.4} {tn:.4}");
    assert!( (tb - 0.185).abs() < 0.005 && (tr - 0.0525).abs() < 0.002 && (tn - 0.0155).abs() < 0.001);

    // no atmosphere is the identity
    assert!( (rayleigh_correct( 0.3, 0.0, 0.7, 0.8, -0.5, 1.0) - 0.3).abs() < 1e-12);

    // a black surface only sees path reflectance, i.e. the corrected TOA path reflectance is ~0
    let (mu_s, mu_v, cos_t) = (0.6f64, 0.8f64, -0.3f64);
    let rho_r = 0.75 * (1.0 + cos_t*cos_t) / (4.0 * (mu_s + mu_v)) * (1.0 - (-tb * (1.0/mu_s + 1.0/mu_v)).exp());
    assert!( rayleigh_correct( rho_r, tb, mu_s, mu_v, cos_t, 1.0).abs() < 1e-12);

    // correction increases with path length and decreases for high clouds
    let c1 = rayleigh_correct( 0.2, tb, 0.9, 0.9, -0.8, 1.0);
    let c2 = rayleigh_correct( 0.2, tb, 0.3, 0.5, -0.8, 1.0);
    let c3 = rayleigh_correct( 0.2, tb, 0.3, 0.5, -0.8, 0.3);
    assert!( c2 < c1 && c1 < 0.2 && c3 > c2);

    // display values: log scaling end points and Rayleigh correction darkens the blue haze
    assert_eq!( log_scale( 0.001), 0.0);
    assert_eq!( log_scale( 2.0), log_scale( 1.2)); // truncated at 1.2 (normalized range ends at log10(1.5))
    let v_raw = true_color_value( 0.15, tb, 0.0, 0.7, 0.9, -0.6, false);
    let v_cor = true_color_value( 0.15, tb, 0.0, 0.7, 0.9, -0.6, true);
    assert!( v_cor < v_raw, "{v_cor} {v_raw}");

    // ozone: Chappuis band peaks around 600nm, ~0.03 optical depth at 560nm for 300DU, negligible in the blue
    let (o_b, o_g, o_r) = (ozone_optical_depth( 0.49, 300.0), ozone_optical_depth( 0.56, 300.0), ozone_optical_depth( 0.665, 300.0));
    println!("tau_oz: {o_b:.4} {o_g:.4} {o_r:.4}");
    assert!( o_b < 0.01 && (o_g - 0.031).abs() < 0.003 && o_r < o_g && o_r > o_b);
    assert_eq!( ozone_optical_depth( 0.35, 300.0), 0.0);
    assert!( true_color_value( 0.15, 0.0, o_g, 0.3, 0.9, -0.6, false) > true_color_value( 0.15, 0.0, 0.0, 0.3, 0.9, -0.6, false));
}

#[test]
fn test_aligned_target () {
    let res = (0.01, 0.005);
    let t = RgbaTarget::aligned_lat_lon( (-120.013, 35.0021, -119.5, 35.5), res);
    assert!( (t.geo_transform[0] + 120.02).abs() < 1e-9 && (t.geo_transform[3] - 35.5).abs() < 1e-9);
    assert_eq!( (t.width, t.height), (52, 100));
    let g = t.grid();
    assert!( g.geo_transform[0] <= -120.013 && g.geo_transform[3] >= 35.5);
}

/// a regular swath that is rotated by 45° against the target grid: interior target pixels are covered and colors are
/// interpolated
#[test]
fn test_resample_swath () {
    let (w, h) = (50, 40);
    let (mut lat, mut lon, mut rgba) = (Vec::new(), Vec::new(), Vec::new());
    for j in 0..h {
        for i in 0..w {
            let (u, v) = (i as f64 * 0.01, j as f64 * 0.01);
            lon.push( (-120.0 + (u - v) * 0.7071) as f32);
            lat.push( (35.0 + (u + v) * 0.7071) as f32);
            rgba.extend_from_slice( &[ (i * 5) as u8, (j * 5) as u8, 100, 255]);
        }
    }
    let swath = Swath { width: w, height: h, lat, lon, rows_per_scan: None };
    let bounds = swath.bounds( |_| true).unwrap();
    let target = RgbaTarget::aligned_lat_lon( bounds, (0.005, 0.005));
    let out = resample_swath( &swath, &rgba, &target).unwrap();

    // the swath center maps to a covered pixel with interpolated colors
    let (cu, cv) = (24.5 * 0.01, 19.5 * 0.01);
    let (clon, clat) = (-120.0 + (cu - cv) * 0.7071, 35.0 + (cu + cv) * 0.7071);
    let gt = target.geo_transform;
    let (x, y) = (((clon - gt[0]) / gt[1]) as usize, ((clat - gt[3]) / gt[5]) as usize);
    let k = (y * target.width + x) * 4;
    assert_eq!( out[k+3], 255);
    assert!( (out[k] as i32 - 122).abs() <= 4 && (out[k+1] as i32 - 97).abs() <= 4 && out[k+2] == 100, "{:?}", &out[k..k+4]);

    // the target corners are outside of the (rotated) swath
    assert_eq!( out[3], 0);
    assert_eq!( out[out.len()-1], 0);

    // roughly the swath area is covered: (49*0.01)*(39*0.01) / 0.005² = 7644 pixels
    let n = out.chunks(4).filter( |p| p[3] == 255).count();
    assert!( (n as f64 - 7644.0).abs() < 300.0, "{n}");
}

/// rows of different scans are not interpolated, invalid pixels are not rendered
#[test]
fn test_resample_scans () {
    let (w, h) = (10, 8);
    let (mut lat, mut lon) = (Vec::new(), Vec::new());
    for j in 0..h { for i in 0..w { lon.push( i as f32 * 0.01); lat.push( 10.0 - j as f32 * 0.01); } }
    let mut rgba = vec![ 200u8; w*h*4];
    for p in 0..4*w { rgba[p*4..p*4+3].copy_from_slice( &[100,100,100]) } // scan 0 is darker than scan 1
    rgba[ (2*w + 2)*4 + 3] = 0; // invalid pixel

    let target = RgbaTarget::aligned_lat_lon( (0.0, 9.93, 0.09, 10.0), (0.0025, 0.0025));
    let swath = Swath { width: w, height: h, lat: lat.clone(), lon: lon.clone(), rows_per_scan: Some(4) };
    let out = resample_swath( &swath, &rgba, &target).unwrap();
    let pixel = |lon: f64, lat: f64| {
        let gt = target.geo_transform;
        let (x, y) = (((lon - gt[0]) / gt[1]) as usize, ((lat - gt[3]) / gt[5]) as usize);
        let k = (y * target.width + x) * 4;
        (out[k], out[k+3] == 255)
    };
    assert_eq!( pixel( 0.055, 9.985), (100, true));  // inside of the first scan
    assert_eq!( pixel( 0.055, 9.945), (200, true));  // inside of the second scan
    // between row 3 (scan 0) and row 4 (scan 1): covered by the extended scan edges, but not interpolated between scans
    let (v, covered) = pixel( 0.055, 9.965);
    assert!( covered && (v == 100 || v == 200), "seam pixel {v} {covered}");
    assert!( !pixel( 0.0225, 9.9825).1); // quads around the invalid pixel
    assert!( !pixel( 0.0225, 9.995).1 || pixel( 0.0225, 9.995).0 == 100); // edge extension does not cover invalid pixels

    // scans that are further apart than one row (e.g. VIIRS near nadir) have no gaps either
    let lat_gap: Vec<f32> = (0..h).flat_map( |j| { let y = 10.0 - j as f32 * 0.01 - (j/4) as f32 * 0.004; vec![y; w] }).collect();
    let swath = Swath { width: w, height: h, lat: lat_gap, lon: lon.clone(), rows_per_scan: Some(4) };
    let out = resample_swath( &swath, &rgba, &target).unwrap();
    let gt = target.geo_transform;
    let x = ((0.055 - gt[0]) / gt[1]) as usize;
    let (y0, y1) = (((9.99 - gt[3]) / gt[5]) as usize, ((9.93 - gt[3]) / gt[5]) as usize);
    for y in y0..y1 { assert_eq!( out[ (y * target.width + x) * 4 + 3], 255, "gap at row {y}") }

    let swath = Swath { width: w, height: h, lat, lon, rows_per_scan: None };
    let out = resample_swath( &swath, &rgba, &target).unwrap();
    let gt = target.geo_transform;
    let (x, y) = (((0.055 - gt[0]) / gt[1]) as usize, ((9.965 - gt[3]) / gt[5]) as usize);
    assert_eq!( out[ (y * target.width + x) * 4 + 3], 255); // pushbroom: rows are interpolated
}

#[test]
fn test_corrected_reflectance () {
    let (tau, tau_oz) = (rayleigh_optical_depth( 0.555), ozone_optical_depth( 0.555, 300.0));
    let (mu_s, mu_v, cs) = (0.6, 0.9, -0.5);
    let rho = corrected_reflectance( 0.2, tau, tau_oz, mu_s, mu_v, cs, true);
    let rho_oz = corrected_reflectance( 0.2, tau, tau_oz, mu_s, mu_v, cs, false);
    assert!( rho_oz > 0.2);           // ozone absorption is compensated
    assert!( rho < rho_oz && rho > 0.0); // Rayleigh path radiance is removed
    assert_eq!( true_color_value( 0.2, tau, tau_oz, mu_s, mu_v, cs, true), log_scale( rho as f32));
    assert_eq!( corrected_reflectance( 0.2, tau, 0.0, mu_s, mu_v, cs, false), 0.2); // no corrections

    // ratio sharpening
    assert!( (sharpen_ratio( 0.3, 0.2) - 1.5).abs() < 1e-12);
    assert_eq!( sharpen_ratio( 0.9, 0.1), 2.0);  // clamped
    assert_eq!( sharpen_ratio( 0.01, 0.1), 0.5);
    assert_eq!( sharpen_ratio( 0.3, 0.001), 1.0); // low resolution value too small
    assert_eq!( sharpen_ratio( f64::NAN, 0.2), 1.0);
}

#[test]
fn test_clip_antimeridian () {
    let lon = vec![ 178.0f32, 179.0, 179.5, -179.5, f32::NAN, 179.9];
    let lat = vec![ 50.0f32; lon.len()];
    let mut swath = Swath { width: lon.len(), height: 1, lat, lon, rows_per_scan: None };
    assert_eq!( swath.clip_antimeridian(), 1);
    assert!( swath.lon[3].is_nan() && swath.lat[3].is_nan() && swath.lon[5] == 179.9);

    let mut swath = Swath { width: 2, height: 1, lat: vec![0.0, 0.0], lon: vec![-0.5, 0.5], rows_per_scan: None };
    assert_eq!( swath.clip_antimeridian(), 0); // prime meridian
}

/// round trip of the interleaved RGBA strip writer (dataset level RasterIO with a version dependent GDAL byte type)
#[test]
fn test_write_rgba_strips () {
    let tmp = odin_build::TestDir::new( "truecolor_strips");
    let path = tmp.join( "rgba.tif");

    let (width, height) = (300, STRIP_ROWS + 88); // two strips, the second one partial
    let target = RgbaTarget { width, height, geo_transform: [-120.0, 0.01, 0.0, 40.0, 0.0, -0.01], crs: Crs::WGS84 };
    let px = |x: usize, y: usize| -> [u8;4] { [(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8, 255] };

    write_rgba_strips( &path, &target, &RgbaWriteOptions::from_name( "DEFLATE", 90).unwrap(), |y, row| {
        for x in 0..width { row[x*4..x*4+4].copy_from_slice( &px(x, y)) }
    }).unwrap();

    let raster = read_raster::<u8>( &path, &[]).unwrap();
    assert_eq!( (raster.grid.width, raster.grid.height), (width, height));
    assert_eq!( raster.grid.crs, Some(Crs::WGS84));
    assert_eq!( raster.n_bands(), 4);
    for b in 0..4 {
        let data = &raster.bands[b];
        for (x, y) in [(0, 0), (299, 0), (17, 511), (17, 512), (250, height-1)] {
            assert_eq!( data[y * width + x], px(x, y)[b], "band {} at {x},{y}", b+1);
        }
    }
    let info = read_raster_info( &path).unwrap();
    assert_eq!( info.band_info[0].n_overviews, 6); // explicit levels 2..64

    // a complete buffer with custom overview levels
    let path = tmp.join( "rgba2.tif");
    let rgba: Vec<u8> = (0..height).flat_map( |y| (0..width).flat_map( move |x| px(x, y))).collect();
    let opts = RgbaWriteOptions::from_name( "DEFLATE", 90).unwrap().with_overview_levels( &[2, 4]);
    write_rgba_image( &path, &target, &rgba, &opts).unwrap();
    let raster = read_raster::<u8>( &path, &[]).unwrap();
    assert_eq!( raster.bands[2][ 17 * width + 42], px(42, 17)[2]);
    assert_eq!( read_raster_info( &path).unwrap().band_info[0].n_overviews, 2);
}
