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
 * either express or implied. See the License for the specific language governing permissions
 * and limitations under the License.
 */

//! tests for the (network independent) parts of Sentinel-2 snapshots

use odin_common::{cartesian3::Cartesian3, cartographic::Cartographic};
use odin_orbital::{
    Overpass,
    sentinel2_snapshot::{Sentinel2SnapshotConfig, SnapshotGrid, snapshot_hotspots},
};

// WSEN area in UTM zone 12N. Reference values are from `gdaltransform -s_srs EPSG:4326 -t_srs EPSG:32612`, the UTM
// envelope of the area is spanned by the west edge midpoint (easting), the south west corner (northing min), the east
// edge midpoint (easting) and the north east corner (northing max)
const BBOX: [f64;4] = [-109.183, 34.0, -109.088, 34.056];

#[test]
fn test_snapshot_grid () {
    let grid = SnapshotGrid::for_bbox( &BBOX, 10.0).unwrap();
    println!("{grid:?}");
    assert_eq!( grid.zone.zone, 12);
    assert_eq!( grid.epsg(), 32612);
    assert_eq!( (grid.west, grid.north), (667690.0, 3770020.0));
    assert_eq!( (grid.east(), grid.south()), (676590.0, 3763640.0));
    assert_eq!( (grid.width, grid.height), (890, 638));
    assert_eq!( grid.geo_transform(), [667690.0, 10.0, 0.0, 3770020.0, 0.0, -10.0]);

    // the image corners enclose the requested area
    let c = grid.corners();
    println!("{c:?}");
    assert!( c[0][0] < BBOX[0] && c[0][1] > BBOX[3]); // top left
    assert!( c[2][0] > BBOX[2] && c[2][1] < BBOX[1]); // bottom right

    // relative image positions
    let p = grid.relative_pos( c[0][0], c[0][1]).unwrap();
    assert!( p[0].abs() < 1e-4 && p[1].abs() < 1e-4);
    let p = grid.relative_pos( c[2][0], c[2][1]).unwrap();
    assert!( (p[0] - 1.0).abs() < 1e-4 && (p[1] - 1.0).abs() < 1e-4);

    assert!( SnapshotGrid::for_bbox( &[-109.0, 34.0, -109.1, 34.1], 10.0).is_err()); // west > east
    assert!( SnapshotGrid::for_bbox( &[-109.0, 84.5, -108.0, 85.0], 10.0).is_err()); // outside of UTM
}

fn ecef (lon: f64, lat: f64)->Cartesian3 {
    Cartesian3::from( Cartographic { longitude: lon.to_radians(), latitude: lat.to_radians(), height: 0.0 })
}

fn json_pos (p: &Cartesian3)->String { format!("{{\"x\":{},\"y\":{},\"z\":{}}}", p.x, p.y, p.z) }

#[test]
fn test_snapshot_hotspots () {
    let grid = SnapshotGrid::for_bbox( &BBOX, 10.0).unwrap();
    let (lon, lat) = (-109.1375, 34.0288);
    let d = 0.0001;
    let area: Vec<String> = [(lon-d,lat+d),(lon+d,lat+d),(lon+d,lat-d),(lon-d,lat-d)].iter().map( |(x,y)| json_pos( &ecef(*x,*y))).collect();

    let json = format!(r#"{{"satId":40697,"hotspots":[
        {{"lon":{lon},"lat":{lat},"conf":2,"area":[{}]}},
        {{"lon":-109.10,"lat":34.01,"conf":1}},
        {{"lon":-110.0,"lat":35.0,"conf":2}}
    ]}}"#, area.join(","));

    let hs = snapshot_hotspots( &json, &grid).unwrap();
    println!("{hs:?}");
    assert_eq!( hs.len(), 2); // the third hotspot is outside of the image
    assert_eq!( hs[0].conf, 2);
    assert_eq!( hs[0].footprint.len(), 4);
    let p0 = grid.relative_pos( lon, lat).unwrap();
    for p in &hs[0].footprint {
        assert!( (p[0] - p0[0]).abs() < 0.005 && (p[1] - p0[1]).abs() < 0.005);
    }
    assert!( hs[0].footprint[0][1] < hs[0].footprint[3][1]); // north is up (smaller y)
    assert!( hs[1].footprint.is_empty());
}

#[test]
fn test_overpass_json () {
    let json = r#"{"satId":40697,"maxScanAngle":10.3,"meanSwathWidth":144737,"meanHeight":794723,"meanOrbitDuration":6038.470,"meanGpDist":13421,
                   "start":1797444533211,"end":1797444963211,"timeStep":"2.000","fname":"40697_2026-12-16_1808_7.json",
                   "track":[{"x":-807462.4,"y":-3621019.1,"z":5170750.9},{"x":-813569.2,"y":-3630344.8,"z":5163299.4}]}"#;
    let op = Overpass::from_full_json( json).unwrap();
    assert_eq!( op.sat_id, 40697);
    assert_eq!( op.start.timestamp_millis(), 1797444533211);
    assert_eq!( op.fname, "40697_2026-12-16_1808_7.json");
    assert_eq!( op.track.len(), 2);
    assert!( op.is_descending());

    // and it round trips
    let op2 = Overpass::from_full_json( &op.to_full_json()).unwrap();
    assert_eq!( op2.end, op.end);
    assert_eq!( op2.track.len(), 2);

    assert!( Overpass::from_full_json( r#"{"satId":1}"#).is_err());
}

#[test]
fn test_snapshot_config () { // the shipped config has to parse
    let src = std::fs::read_to_string( format!("{}/configs/sentinel2_snapshot.ron", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let _config: Sentinel2SnapshotConfig = ron::from_str( &src).unwrap();
}
