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

//! tests for GeoColor geometry, file name parsing, scan grouping and pixel computation (no data files required)

use std::path::PathBuf;
use chrono::{TimeZone, Utc};
use odin_goesr::{geo::GoesrProjection, geo_clr::*};

fn goes_east ()->GoesrProjection { GoesrProjection::new( -75.0, 35786023.0, 6378137.0, 6356752.31414) }

#[test]
fn test_projection_roundtrip () {
    let proj = goes_east();
    for (lat, lon) in [(0.0, -75.0), (37.0, -122.0), (45.5, -70.2), (-20.0, -40.0), (60.0, -100.0)] {
        let (x, y) = proj.instrument_angles_from_lat_lon( lat, lon).unwrap();
        let (lat1, lon1) = proj.lat_lon_from_instrument_angles( x, y).unwrap();
        println!("{lat},{lon} -> x={x:.6} y={y:.6} -> {lat1:.6},{lon1:.6}");
        assert!( (lat - lat1).abs() < 1e-6 && (lon - lon1).abs() < 1e-6);
    }
    assert!( proj.instrument_angles_from_lat_lon( 0.0, 100.0).is_none()); // other side of the earth
    assert!( proj.lat_lon_from_instrument_angles( 0.2, 0.0).is_none());   // space (earth radius is ~0.151 rad)

    // PUG L2+ vol 5 example: x = -0.024052, y = 0.095340 (GOES-16 at -75°) is 33.846162°N, 84.690932°W
    let (lat, lon) = proj.lat_lon_from_instrument_angles( -0.024052, 0.095340).unwrap();
    assert!( (lat - 33.846162).abs() < 1e-3 && (lon + 84.690932).abs() < 1e-3, "{lat},{lon}");
}

#[test]
fn test_view_geometry () {
    let proj = goes_east();
    let v = sat_enu( &proj.sat_ecef(), 0.0, -75.0);
    assert!( (v[2] - 1.0).abs() < 1e-9); // sub-satellite point: satellite at zenith

    let v = sat_enu( &proj.sat_ecef(), 37.0, -122.0); // California: satellite to the south east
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
}

#[test]
fn test_file_names () {
    let fi = parse_geoclr_file_name( "OR_ABI-L2-CMIPC-M6C02_G19_s20263241856182_e20263241858555_c20263241859001.nc").unwrap();
    assert_eq!( (fi.source, fi.sector, fi.band, fi.sat), (GeoClrSource::Cmip, GeoClrSector::Conus, Some(2), 19));
    assert_eq!( fi.start, Utc.with_ymd_and_hms( 2026, 11, 20, 18, 56, 18).unwrap() + chrono::TimeDelta::milliseconds(200));

    let fi = parse_geoclr_file_name( "OR_ABI-L2-MCMIPM1-M6_G18_s20263241800289_e20263241800359_c20263241800422.nc").unwrap();
    assert_eq!( (fi.source, fi.sector, fi.band, fi.sat), (GeoClrSource::Mcmip, GeoClrSector::Meso1, None, 18));

    assert!( parse_geoclr_file_name( "OR_ABI-L2-FDCC-M6_G18_s20263241800289_e20263241800359_c20263241800422.nc").is_none());

    let cfg = GeoClrConfig { sat_id: 60133, s3_region: "us-east-1".into(), bucket: "noaa-goes19".into(), sector: GeoClrSector::Meso2,
                             source: GeoClrSource::Cmip, init_scans: 1, keep_files: false, render: Default::default() };
    assert_eq!( cfg.product_dir(), "ABI-L2-CMIPM");
    assert_eq!( cfg.key_name_prefix(), "OR_ABI-L2-CMIPM2-M");
}

#[test]
fn test_scan_grouping () {
    let f = |band: u8, s: &str| PathBuf::from( format!("/tmp/OR_ABI-L2-CMIPC-M6C{band:02}_G19_s{s}_e20263241858555_c20263241859001.nc"));
    let mut paths: Vec<PathBuf> = [1,2,3,7,13].iter().map( |b| f( *b, "20263241856182")).collect();
    paths.extend( [1,2,3,7].iter().map( |b| f( *b, "20263241901182"))); // incomplete (no C13)
    paths.extend( [13,7,3,2,1].iter().map( |b| f( *b, "20263241851182")));

    let scans = GeoClrScan::from_files( 60133, &paths);
    assert_eq!( scans.len(), 2);
    assert!( scans[0].start < scans[1].start);
    assert_eq!( scans[0].files.iter().map( |(b,_)| b.unwrap()).collect::<Vec<_>>(), vec![1,2,3,7,13]);
}

#[test]
fn test_pixel () {
    let cfg = GeoClrRenderConfig::default();
    let up = [0.0, 0.0, 1.0];

    // night, cold high cloud: white
    let p = GeoClrPixel { lat: 35.0, blue: 0.0, red: 0.0, nir: 0.0, bt07: 210.0, bt13: 205.0, sun: [0.0, 0.0, -1.0], sat: up };
    let c = geoclr_rgba( &p, &cfg);
    assert!( c[0] > 0.9 && c[1] > 0.9 && c[2] > 0.9 && c[3] == 1.0, "{c:?}");

    // night, warm low cloud (BTD 4K): light blue
    let p = GeoClrPixel { bt07: 281.0, bt13: 285.0, ..p };
    let c = geoclr_rgba( &p, &cfg);
    assert!( c[2] > c[1] && c[1] > c[0] && c[2] > 0.8, "{c:?}");

    // night, clear surface: nightscape
    let p = GeoClrPixel { bt07: 290.0, bt13: 290.0, ..p };
    let c = geoclr_rgba( &p, &cfg);
    assert!( (c[0] - 0.06).abs() < 1e-3 && (c[2] - 0.13).abs() < 1e-3, "{c:?}");

    // day, vegetation (low blue/red, high NIR): green dominates
    let p = GeoClrPixel { lat: 35.0, blue: 0.04, red: 0.05, nir: 0.35, bt07: 300.0, bt13: 295.0, sun: up, sat: up };
    let c = geoclr_rgba( &p, &cfg);
    assert!( c[1] > c[0] && c[1] > c[2], "{c:?}");

    // day, bright cloud: near white
    let p = GeoClrPixel { blue: 0.9, red: 0.9, nir: 0.9, bt13: 230.0, ..p };
    let c = geoclr_rgba( &p, &cfg);
    assert!( c.iter().take(3).all( |v| *v > 0.85), "{c:?}");

    // missing data
    let p = GeoClrPixel { red: f32::NAN, ..p };
    assert_eq!( geoclr_rgba( &p, &cfg)[3], 0.0);
}

#[test]
fn test_entry_names () {
    let date = Utc.with_ymd_and_hms( 2026, 11, 20, 20, 31, 18).unwrap();
    let e = GeoClrEntry::new( "mosaic", date, std::path::Path::new("/tmp"));
    assert_eq!( e.layer_name(), "geoclr__mosaic__2026-11-20-203118z");
    assert_eq!( parse_geoclr_entry_file_name( "geoclr__mosaic__2026-11-20-203118z.tif"), Some( ("mosaic".to_string(), date)));
    assert_eq!( parse_geoclr_entry_file_name( "geoclr__G19__2026-11-20-203118z.tif"), Some( ("G19".to_string(), date)));
    assert!( parse_geoclr_entry_file_name( "geoclr__mosaic__2026-11-20-203118z.tmp.tif").is_none());
    assert!( parse_geoclr_entry_file_name( "foo.tif").is_none());
}

#[test]
fn test_geoclr_store () {
    let t = |m: u32| Utc.with_ymd_and_hms( 2026, 11, 20, 20, m, 18).unwrap();
    let dir = std::path::Path::new("/tmp");
    let mut store = GeoClrStore::new( 2);

    assert!( store.add( GeoClrEntry::new( "G19", t(31), dir)).removed.is_empty());
    assert!( store.add( GeoClrEntry::new( "G18", t(31), dir)).removed.is_empty());
    assert!( store.add( GeoClrEntry::new( "G19", t(36), dir)).removed.is_empty());
    assert!( store.add( GeoClrEntry::new( "G19", t(36), dir)).removed.is_empty()); // re-rendered: replaced, not removed

    let update = store.add( GeoClrEntry::new( "G19", t(41), dir));
    assert_eq!( update.removed.iter().map( |e| e.date).collect::<Vec<_>>(), vec![ t(31)]);
    assert_eq!( store.entries.iter().filter( |e| e.product == "G19").count(), 2);
    assert!( store.contains( "G18", &t(31)));
    assert!( store.entries.windows(2).all( |w| w[0].date <= w[1].date));

    let v = update.json_value();
    assert_eq!( v["removed"][0], "geoclr__G19__2026-11-20-203118z");
    assert_eq!( v["added"]["product"], "G19");
    assert_eq!( store.json_value()["entries"][0]["date"], t(41).timestamp_millis()); // newest first
}

#[test]
fn test_cached_geoclr_store () {
    let dir = std::env::temp_dir().join( format!("test_cached_geoclr_{}", std::process::id()));
    let _ = std::fs::remove_dir_all( &dir);
    std::fs::create_dir_all( &dir).unwrap();
    for m in [31, 36, 41, 46] { std::fs::write( dir.join( format!("geoclr__mosaic__2026-11-20-20{m}18z.tif")), "").unwrap(); }
    std::fs::write( dir.join( "geoclr__mosaic__2026-11-20-205118z.tmp.tif"), "").unwrap();
    std::fs::write( dir.join( "foo.txt"), "").unwrap();

    let store = load_cached_geoclr_store( &dir, 3);
    assert_eq!( store.entries.iter().map( |e| e.layer_name()).collect::<Vec<_>>(),
                vec!["geoclr__mosaic__2026-11-20-203618z", "geoclr__mosaic__2026-11-20-204118z", "geoclr__mosaic__2026-11-20-204618z"]);
    assert_eq!( std::fs::read_dir( &dir).unwrap().count(), 3); // dropped, tmp and unknown files are removed
    std::fs::remove_dir_all( &dir).unwrap();
}

/// round trip of the interleaved RGBA strip writer (dataset level RasterIO with a version dependent GDAL byte type)
#[test]
fn test_write_geotiff_strips () {
    use odin_gdal::gdal::{Dataset, spatial_ref::SpatialRef};

    let dir = std::env::temp_dir().join( format!("odin_test_geoclr_{}", std::process::id()));
    std::fs::create_dir_all( &dir).unwrap();
    let path = dir.join( "rgba.tif");

    let (width, height) = (300, STRIP_ROWS + 88); // two strips, the second one partial
    let target = GeoClrTarget {
        width, height,
        geo_transform: [-120.0, 0.01, 0.0, 40.0, 0.0, -0.01],
        srs_wkt: SpatialRef::from_epsg( 4326).unwrap().to_wkt().unwrap()
    };
    let px = |x: usize, y: usize| -> [u8;4] { [(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8, 255] };

    write_geotiff_strips( &path, &target, "DEFLATE", 90, |y, row| {
        for x in 0..width { row[x*4..x*4+4].copy_from_slice( &px(x, y)) }
    }).unwrap();

    let ds = Dataset::open( &path).unwrap();
    assert_eq!( ds.raster_size(), (width, height));
    assert_eq!( ds.raster_count(), 4);
    for b in 1..=4 {
        let buf = ds.rasterband( b).unwrap().read_band_as::<u8>().unwrap();
        let data = buf.data();
        for (x, y) in [(0, 0), (299, 0), (17, 511), (17, 512), (250, height-1)] {
            assert_eq!( data[y * width + x], px(x, y)[b-1], "band {b} at {x},{y}");
        }
    }
    drop(ds);
    std::fs::remove_dir_all( &dir).unwrap();
}
