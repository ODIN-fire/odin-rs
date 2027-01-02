/*
 * Copyright 2026 Peter Mehlitz
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *    http://apache.org
 *
 * Unless required by applicable law or agreed to in writing, software distributed under
 * the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND,
 * either express or implied. See the License for the specific language governing permissions and
 * limitations under the License.
 */

//! tests for the (network independent) parts of JPSS VIIRS true color mosaics

use uom::si::length::meter;
use chrono::{TimeZone, Utc};
use odin_gdal::truecolor::TrueColorConfig;
use odin_orbital::{
    Overpass,
    jpss_viirs::{
        VIIRS_PRODUCTS, JpssViirsMosaicSource, interpolate_scan_geo_2x, parse_sdr_file_name, platform_for_sat_id,
        sdr_hour_prefix, viirs_mosaic_name, viirs_tile_id
    },
    mosaic_actor::MosaicSource,
};

const KEY: &str = "VIIRS-I1-SDR/2026/12/26/SVI01_j01_d20261226_t2033528_e2035173_b47181_c20261226205738072000_oebc_ops.h5";

#[test]
fn test_sdr_file_names () {
    let sfn = parse_sdr_file_name( KEY).unwrap();
    assert_eq!( sfn.product, "SVI01");
    assert_eq!( sfn.platform, "j01");
    assert_eq!( sfn.granule, "d20261226_t2033528_e2035173_b47181");
    assert_eq!( sfn.start, Utc.with_ymd_and_hms( 2026, 12, 26, 20, 33, 52).unwrap() + chrono::TimeDelta::milliseconds( 800));

    // all products of a granule share the granule id (but not the creation time)
    let geo = parse_sdr_file_name( "GMTCO_j01_d20261226_t2033528_e2035173_b47181_c20261226205546758000_oebc_ops.h5").unwrap();
    assert_eq!( geo.granule, sfn.granule);
    assert_eq!( geo.product, "GMTCO");

    assert!( parse_sdr_file_name( "SVI01_j01_d20261226_t2033528.h5").is_none());
    assert!( parse_sdr_file_name( "VIIRS-I1-SDR/2026/12/26/").is_none());

    let n20 = platform_for_sat_id( 43013).unwrap();
    assert_eq!( (n20.name, n20.file_id, n20.bucket), ("N20", "j01", "noaa-nesdis-n20-pds"));
    assert_eq!( sdr_hour_prefix( VIIRS_PRODUCTS[0], n20, &sfn.start), "VIIRS-I1-SDR/2026/12/26/SVI01_j01_d20261226_t20");
    assert_eq!( sdr_hour_prefix( VIIRS_PRODUCTS[4], platform_for_sat_id( 54234).unwrap(), &sfn.start),
                "VIIRS-MOD-GEO-TC/2026/12/26/GMTCO_j02_d20261226_t20");
    assert!( platform_for_sat_id( 40697).is_none()); // S2A

    assert_eq!( viirs_tile_id( n20, &sfn), "N20__viirs__2026-12-26-203352z");
}

/// a NOAA-20 overpass with a (northbound) two point track
fn overpass (start_ms: i64, end_ms: i64, north: bool)->Overpass {
    let (z0, z1) = if north { (3600000.0, 4300000.0) } else { (4300000.0, 3600000.0) };
    let json = format!(r#"{{"satId":43013,"maxScanAngle":56.3,"meanSwathWidth":1530000,"meanHeight":830000,"meanOrbitDuration":6090.0,"meanGpDist":13421,
                   "start":{start_ms},"end":{end_ms},"timeStep":"2.000","fname":"43013__2026-12-26-2029z__8min.json",
                   "track":[{{"x":-1500000.0,"y":-4900000.0,"z":{z0}}},{{"x":-1450000.0,"y":-4500000.0,"z":{z1}}}]}}"#);
    Overpass::from_full_json( &json).unwrap()
}

#[test]
fn test_mosaic_source () {
    let start = Utc.with_ymd_and_hms( 2026, 12, 26, 20, 29, 39).unwrap().timestamp_millis();
    let op = overpass( start, start + 530_000, true); // 8min 50s
    let src = JpssViirsMosaicSource::new( TrueColorConfig::default());

    assert_eq!( viirs_mosaic_name( &op), "N20__viirs__2026-12-26-2029z");
    assert_eq!( src.mosaic_name( &op), "N20__viirs__2026-12-26-2029z");
    assert!( src.handles( 43013) && src.handles( 54234) && !src.handles( 40697));
    assert!( src.has_data( &op));                                   // daytime overpasses are ascending
    assert!( !src.has_data( &overpass( start, start + 530_000, false)));
    assert_eq!( src.expected_tiles( &op, None), Some(7));           // 530s / 85.35s = 6.2 -> 6 full granules + 1
    assert_eq!( src.res().get::<meter>(), 400.0);
}

#[test]
fn test_interpolate_scan_geo () {
    // 6x8 low resolution grid with 4 rows per scan. Scans overlap (the second scan starts 0.5 rows north of the end
    // of the first one) - interpolated rows must not mix the two scans
    let (w, h, rps) = (6, 8, 4);
    let (dlat, dlon) = (-0.01f32, 0.012f32);
    let row_lat = |j: usize| 40.0 + dlat * (j as f32 - 1.5 * (j / rps) as f32); // scan 1 rows are shifted back by 1.5 rows
    let (mut lat, mut lon) = (Vec::new(), Vec::new());
    for j in 0..h { for i in 0..w { lat.push( row_lat( j)); lon.push( -110.0 + dlon * i as f32); } }

    let (lat2, lon2) = interpolate_scan_geo_2x( &lat, &lon, w, h, rps);
    assert_eq!( (lat2.len(), lon2.len()), (4*w*h, 4*w*h));
    let w2 = 2*w;

    // high resolution pixel centers are at ±1/4 low resolution pixel
    let close = |a: f32, b: f32| (a - b).abs() < 1e-4;
    for (j2, i2) in [(0, 0), (1, 3), (5, 11), (7, 6), (8, 2), (15, 11)] {
        let scan = j2 / (2*rps);
        let fj = j2 as f32 / 2.0 - 0.25;  // fractional low resolution row
        let fi = i2 as f32 / 2.0 - 0.25;
        let exp_lat = 40.0 + dlat * (fj - 1.5 * scan as f32);
        let exp_lon = -110.0 + dlon * fi;
        let (la, lo) = (lat2[j2*w2 + i2], lon2[j2*w2 + i2]);
        assert!( close( la, exp_lat) && close( lo, exp_lon), "({j2},{i2}): {la},{lo} expected {exp_lat},{exp_lon}");
    }

    // unknown low resolution positions propagate
    let mut lat_nan = lat.clone();
    lat_nan[ 2*w + 2] = f32::NAN;
    let (lat2, _) = interpolate_scan_geo_2x( &lat_nan, &lon, w, h, rps);
    assert!( lat2[ 4*w2 + 4].is_nan());
    assert!( !lat2[ 12*w2 + 4].is_nan()); // other scan
}
