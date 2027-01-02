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

//! tests for the (network independent) parts of Sentinel-2, Sentinel-3 and JPSS snapshots

use odin_build::TestDir;
use uom::si::{f64::Length, length::meter};
use odin_common::{cartesian3::Cartesian3, cartographic::Cartographic, geo::{GeoPoint, GeoRect}, label::ImageRect, utm::UtmZone};
use odin_gdal::{read_raster, truecolor::{RgbaTarget, RgbaWriteOptions, write_rgba_image}};
use odin_orbital::{
    Overpass,
    mosaic::build_mosaic,
    sentinel2_snapshot::SnapshotGrid,
    mosaic_snapshot::{MosaicSnapshotSource, render_mosaic_snapshot},
    snapshot::{GeoSnapshotGrid, ImageGrid, SnapshotConfig, SnapshotInfo, SnapshotSource, geo_rect_size, snapshot_hotspots},
};

// WSEN area in UTM zone 12N. Reference values are from `gdaltransform -s_srs EPSG:4326 -t_srs EPSG:32612`, the UTM
// envelope of the area is spanned by the west edge midpoint (easting), the south west corner (northing min), the east
// edge midpoint (easting) and the north east corner (northing max)
const BBOX: [f64;4] = [-109.183, 34.0, -109.088, 34.056];

fn rect (wsen: [f64;4])->GeoRect { GeoRect::from_wsen_degrees( wsen[0], wsen[1], wsen[2], wsen[3]) }
fn m (v: f64)->Length { Length::new::<meter>(v) }
fn pt (lon: f64, lat: f64)->GeoPoint { GeoPoint::from_lon_lat_degrees( lon, lat) }

#[test]
fn test_snapshot_grid () {
    let grid = SnapshotGrid::for_bbox( &rect( BBOX), m(10.0)).unwrap();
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
    assert!( c[0].longitude_degrees() < BBOX[0] && c[0].latitude_degrees() > BBOX[3]); // top left
    assert!( c[2].longitude_degrees() > BBOX[2] && c[2].latitude_degrees() < BBOX[1]); // bottom right

    // relative image positions
    let p = grid.relative_pos( &c[0]).unwrap();
    assert!( p[0].abs() < 1e-4 && p[1].abs() < 1e-4);
    let p = grid.relative_pos( &c[2]).unwrap();
    assert!( (p[0] - 1.0).abs() < 1e-4 && (p[1] - 1.0).abs() < 1e-4);
    let (w, h) = ImageGrid::size( &grid);
    assert_eq!( (w.get::<meter>(), h.get::<meter>()), (8900.0, 6380.0));

    assert!( SnapshotGrid::for_bbox( &rect([-109.0, 84.5, -108.0, 85.0]), m(10.0)).is_err()); // outside of UTM
    assert!( SnapshotGrid::for_bbox( &rect( BBOX), m(0.0)).is_err());
}

#[test]
fn test_geo_rect_checks () { // invalid client areas are rejected when they are parsed
    assert!( GeoRect::try_from_wsen_degrees( -109.0, 34.0, -109.1, 34.1).is_err()); // west > east
    assert!( GeoRect::try_from_wsen_degrees( -109.0, 34.1, -108.0, 34.0).is_err()); // south > north
    assert!( GeoRect::try_from_wsen_degrees( -181.0, 34.0, -108.0, 34.1).is_err()); // out of range
    assert!( GeoRect::try_from_wsen_degrees( -109.0, 34.0, -108.0, f64::NAN).is_err());
    assert!( GeoRect::parse_wsen_degrees( "-109.0, 34.0, -108.0, 34.1").is_ok());
    assert!( GeoRect::parse_wsen_degrees( "-109.0, 34.0, -108.0").is_err());

    let req = r#"{"overpass":"x.json","bbox":[-109.0,34.0,-109.1,34.1],"path":"a","filename":"b"}"#;
    assert!( serde_json::from_str::<odin_orbital::snapshot_service::CaptureRequest>( req).is_err());
    let req = r#"{"overpass":"x.json","bbox":[-109.1,34.0,-109.0,34.1],"path":"a","filename":"b"}"#;
    let req: odin_orbital::snapshot_service::CaptureRequest = serde_json::from_str( req).unwrap();
    assert_eq!( req.bbox.to_wsen_degrees(), [-109.1, 34.0, -109.0, 34.1]);
}

fn ecef (lon: f64, lat: f64)->Cartesian3 {
    Cartesian3::from( Cartographic { longitude: lon.to_radians(), latitude: lat.to_radians(), height: 0.0 })
}

fn json_pos (p: &Cartesian3)->String { format!("{{\"x\":{},\"y\":{},\"z\":{}}}", p.x, p.y, p.z) }

#[test]
fn test_snapshot_hotspots () {
    let grid = SnapshotGrid::for_bbox( &rect( BBOX), m(10.0)).unwrap();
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
    let p0 = grid.relative_pos( &pt( lon, lat)).unwrap();
    assert!( (hs[0].lon.degrees() - lon).abs() < 1e-9 && (hs[0].lat.degrees() - lat).abs() < 1e-9);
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
fn test_snapshot_configs () { // the shipped configs have to parse
    for fname in ["sentinel-2_snapshot.ron", "sentinel-3_snapshot.ron", "jpss_snapshot.ron"] {
        let src = std::fs::read_to_string( format!("{}/configs/{fname}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let _config: SnapshotConfig = ron::from_str( &src).unwrap_or_else( |e| panic!("{fname}: {e}"));
    }
}

#[test]
fn test_snapshot_info_source () { // metadata files stored before there were several sources are Sentinel-2 snapshots
    let json = r#"{"file":"a/b","satId":40697,"satName":"S2A","overpassStart":1797444533211,"overpassEnd":1797444963211,
                   "captured":1797450000000,"bbox":[-109.2,34.0,-109.1,34.1],"epsg":32612,"geoTransform":[667690.0,10.0,0.0,3770020.0,0.0,-10.0],
                   "width":890,"height":638,"corners":[[0,0],[0,0],[0,0],[0,0]],"sources":[],"tone":null,"hotspots":[]}"#;
    let info: SnapshotInfo = serde_json::from_str( json).unwrap();
    assert_eq!( info.source, "sentinel2");
}

#[test]
fn test_snapshot_info_format () { // stored metadata and client messages use degree arrays
    let json = r#"{"file":"a/b","source":"sentinel3_olci","satId":43437,"satName":"S3B","overpassStart":1797444533211,"overpassEnd":1797444963211,
                   "captured":1797450000000,"bbox":[-109.2,34.0,-109.1,34.1],"epsg":4326,"geoTransform":[-109.2,0.01,0.0,34.1,0.0,-0.01],
                   "width":10,"height":10,"corners":[[-109.2,34.1],[-109.1,34.1],[-109.1,34.0],[-109.2,34.0]],"sources":[],"tone":null,
                   "hotspots":[{"conf":2,"lon":-109.15,"lat":34.05,"footprint":[[0.5,0.5]]}]}"#;
    let info: SnapshotInfo = serde_json::from_str( json).unwrap();
    assert_eq!( info.bbox.to_wsen_degrees(), [-109.2, 34.0, -109.1, 34.1]);
    assert_eq!( info.corners[2].lon_lat_degrees(), (-109.1, 34.0));
    assert_eq!( info.hotspots[0].lat.degrees(), 34.05);

    let v: serde_json::Value = serde_json::to_value( &info).unwrap();
    assert_eq!( v["bbox"], serde_json::json!([-109.2, 34.0, -109.1, 34.1]));
    assert_eq!( v["corners"][0], serde_json::json!([-109.2, 34.1]));
    assert_eq!( v["hotspots"][0]["lon"], serde_json::json!(-109.15));

    // invalid stored values are rejected
    assert!( serde_json::from_str::<SnapshotInfo>( &json.replace( "[-109.2,34.0,-109.1,34.1]", "[-109.1,34.0,-109.2,34.1]")).is_err());
    assert!( serde_json::from_str::<SnapshotInfo>( &json.replace( "[-109.2,34.1],[-109.1,34.1]", "[-209.2,34.1],[-109.1,34.1]")).is_err());
    assert!( serde_json::from_str::<SnapshotInfo>( &json.replace( "\"lat\":34.05", "\"lat\":94.05")).is_err());
}

#[test]
fn test_snapshot_config_units () {
    let c: SnapshotConfig = ron::from_str( "SnapshotConfig( max_size: 30000.0, quality: 95, max_jobs: 2)").unwrap();
    assert_eq!( c.max_size.get::<meter>(), 30000.0);
}

/* #region Sentinel-3 (EPSG:4326 mosaic) snapshots */

const GT: [f64;6] = [-120.0, 0.01, 0.0, 40.0, 0.0, -0.01]; // 100x100 cells

#[test]
fn test_geo_window () {
    let (grid, x0, y0) = GeoSnapshotGrid::window( &GT, 100, 100, &rect([-119.955, 39.5, -119.5, 39.95])).unwrap();
    println!("{grid:?} at {x0},{y0}");
    assert_eq!( (x0, y0), (4, 5));
    assert_eq!( (grid.width, grid.height), (46, 45));
    assert!( (grid.west - -119.96).abs() < 1e-9 && (grid.north - 39.95).abs() < 1e-9);
    assert!( (grid.east() - -119.5).abs() < 1e-9 && (grid.south() - 39.5).abs() < 1e-9);
    assert_eq!( grid.epsg(), 4326);
    assert_eq!( grid.geo_transform(), [grid.west, 0.01, 0.0, grid.north, 0.0, -0.01]);

    // corners and relative positions
    let c = grid.corners();
    assert_eq!( c[0].lon_lat_degrees(), (grid.west, grid.north));
    assert_eq!( c[2].lon_lat_degrees(), (grid.east(), grid.south()));
    let p = grid.relative_pos( &pt( (grid.west + grid.east())/2.0, grid.south())).unwrap();
    assert!( (p[0] - 0.5).abs() < 1e-9 && (p[1] - 1.0).abs() < 1e-9);

    // clipped to the grid
    let (grid, x0, y0) = GeoSnapshotGrid::window( &GT, 100, 100, &rect([-121.0, 39.0, -119.8, 39.5])).unwrap();
    assert_eq!( (x0, y0, grid.width, grid.height), (0, 50, 20, 50));

    // outside of the grid
    assert!( GeoSnapshotGrid::window( &GT, 100, 100, &rect([-122.0, 39.0, -121.0, 39.5])).is_none());
}

#[test]
fn test_olci_check_area () {
    let src = MosaicSnapshotSource::olci().with_mosaic_root( std::env::temp_dir()); // not accessed
    assert_eq!( src.name(), "sentinel3_olci");
    let (w, h) = geo_rect_size( &rect([-120.0, 39.0, -119.0, 40.0]));
    let (w, h) = (w.get::<meter>(), h.get::<meter>());
    assert!( (h - 111_320.0).abs() < 10.0 && w < h && w > 0.75 * h); // cos(39.5°) = 0.77

    assert!( src.check_area( &rect([-120.0, 39.0, -119.0, 40.0]), m(500_000.0)).is_ok());
    assert!( src.check_area( &rect([-120.0, 35.0, -119.0, 40.0]), m(500_000.0)).is_err()); // 556km high
    assert!( src.handles( 43437)); // S3B
    assert!( !src.handles( 40697)); // S2A
}

#[test]
fn test_viirs_source () {
    let src = MosaicSnapshotSource::viirs().with_mosaic_root( std::env::temp_dir()); // not accessed
    assert_eq!( src.name(), "jpss_viirs");
    assert!( src.handles( 43013));  // NOAA-20
    assert!( src.handles( 54234));  // NOAA-21
    assert!( !src.handles( 37849)); // Suomi-NPP (no SDRs on AWS)
    assert!( !src.handles( 43437)); // S3B
    assert!( src.check_area( &rect([-120.0, 39.0, -119.0, 40.0]), m(600_000.0)).is_ok());
    assert!( src.check_area( &rect([-120.0, 34.0, -119.0, 40.0]), m(600_000.0)).is_err()); // 668km high
}

/// a RGBA EPSG:4326 tile with 0.01° cells, filled with `rgb` (alpha 0 in the first `n_empty` columns)
fn write_tile (path: &std::path::Path, west: f64, north: f64, w: usize, h: usize, rgb: [u8;3], n_empty: usize) {
    let target = RgbaTarget { width: w, height: h, geo_transform: [west, 0.01, 0.0, north, 0.0, -0.01], crs: odin_gdal::Crs::WGS84 };
    let mut rgba = vec![0u8; w*h*4];
    for j in 0..h {
        for i in n_empty..w {
            let k = (j*w + i) * 4;
            rgba[k..k+3].copy_from_slice( &rgb);
            rgba[k+3] = 255;
        }
    }
    let opts = RgbaWriteOptions::from_name( "WEBP", 90).unwrap().with_overview_levels( &[2,4,8,16]);
    write_rgba_image( path, &target, &rgba, &opts).unwrap();
}

#[test]
fn test_mosaic_snapshot () {
    let dir = TestDir::new( "olci_mosaic_snapshot");
    let red = dir.join( "S3B__olci__2026-12-26-171800z.tif");
    let green = dir.join( "S3B__olci__2026-12-26-172100z.tif");
    write_tile( &red, -120.0, 40.0, 50, 50, [200,30,30], 0);      // [-120.0,-119.5] x [39.5,40.0]
    write_tile( &green, -119.5, 40.0, 50, 50, [30,200,30], 10);   // [-119.5,-119.0] x [39.5,40.0], left 10 columns no data
    build_mosaic( dir.path(), &[red, green], (0.01, 0.01), 90, 0).unwrap();

    let img = dir.join( "snapshot.jpg");
    let (grid, sources) = render_mosaic_snapshot( dir.path(), &rect([-119.7, 39.6, -119.3, 39.8]), 95, &img).unwrap().unwrap();
    println!("{grid:?} {sources:?}");
    assert_eq!( (grid.width, grid.height), (40, 20));
    assert_eq!( sources.len(), 2);
    assert!( !dir.join( "snapshot.jpg.aux.xml").exists());

    let raster = read_raster::<u8>( &img, &[]).unwrap();
    assert_eq!( raster.bands.len(), 3);
    let px = |i: usize, j: usize| [raster.bands[0][j*40+i], raster.bands[1][j*40+i], raster.bands[2][j*40+i]];
    let (r, nd, g) = (px( 5, 10), px( 25, 10), px( 35, 10)); // red tile, green tile without data, green tile
    println!("red: {r:?}, nodata: {nd:?}, green: {g:?}");
    assert!( r[0] > 150 && r[1] < 80);
    assert!( nd.iter().all( |v| *v < 40));
    assert!( g[1] > 150 && g[0] < 80);

    // areas outside of the mosaic
    assert!( render_mosaic_snapshot( dir.path(), &rect([-125.0, 30.0, -124.0, 31.0]), 95, &dir.join( "outside.jpg")).unwrap().is_none());
}

/* #endregion Sentinel-3 snapshots */

#[test]
fn test_geo_snapshot_cut () { // cut of an EPSG:4326 snapshot
    let json = r#"{"file":"a/b","source":"sentinel3_olci","satId":43437,"satName":"S3B","overpassStart":1797444533211,"overpassEnd":1797444963211,
                   "captured":1797450000000,"bbox":[-110.0,34.0,-109.0,35.0],"epsg":4326,"geoTransform":[-110.0,0.01,0.0,35.0,0.0,-0.01],
                   "width":100,"height":100,"corners":[[-110.0,35.0],[-109.0,35.0],[-109.0,34.0],[-110.0,34.0]],"sources":["x"],"tone":null,
                   "hotspots":[{"conf":2,"lon":-109.75,"lat":34.75,"footprint":[[0.24,0.24],[0.26,0.24],[0.26,0.26],[0.24,0.26]]},
                               {"conf":1,"lon":-109.15,"lat":34.15,"footprint":[[0.84,0.84],[0.86,0.86]]},
                               {"conf":0,"lon":-109.7,"lat":34.7,"footprint":[]}]}"#;
    let info: SnapshotInfo = serde_json::from_str( json).unwrap();
    let cut = info.cut( "a/b__1", &ImageRect { x: 20, y: 10, width: 40, height: 50 }).unwrap();
    println!("{cut:?}");

    let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
    assert_eq!( cut.file, "a/b__1");
    assert_eq!( (cut.width, cut.height, cut.epsg), (40, 50, 4326));
    let gt = cut.geo_transform;
    assert!( near( gt[0], -109.8) && near( gt[3], 34.9) && gt[1] == 0.01 && gt[5] == -0.01);
    let [w, s, e, n] = cut.bbox.to_wsen_degrees();
    assert!( near( w, -109.8) && near( s, 34.4) && near( e, -109.4) && near( n, 34.9));
    let (lon, lat) = cut.corners[2].lon_lat_degrees();
    assert!( near( lon, -109.4) && near( lat, 34.4));

    // hotspots inside of the cut with footprints relative to the cut
    assert_eq!( cut.hotspots.len(), 2);
    let fp = &cut.hotspots[0].footprint;
    assert!( near( fp[0][0], 0.1) && near( fp[0][1], 0.28)); // (24-20)/40, (24-10)/50
    assert_eq!( cut.hotspots[1].conf, 0); // no footprint - position inside

    assert_eq!( (cut.source.as_str(), cut.sat_id, cut.sources.len()), ("sentinel3_olci", 43437, 1));
    assert!( info.cut( "a/b__2", &ImageRect { x: 90, y: 0, width: 20, height: 10 }).is_err()); // not within the image
}

#[test]
fn test_utm_snapshot_cut () { // cut of a Sentinel-2 (UTM) snapshot has the geo-referencing of the cut grid
    let grid = SnapshotGrid::for_bbox( &rect( BBOX), m(10.0)).unwrap();
    assert_eq!( UtmZone::from_epsg( grid.epsg()).map( |z| (z.zone, z.is_north())), Some((12, true)));
    assert_eq!( UtmZone::from_epsg( 32733).map( |z| (z.zone, z.is_north())), Some((33, false)));
    assert!( UtmZone::from_epsg( 4326).is_none());

    let info = SnapshotInfo {
        file: "a/b".into(), source: "sentinel2".into(), sat_id: 1, sat_name: "S2A".into(),
        overpass_start: chrono::DateTime::from_timestamp_millis( 1797444533211).unwrap(), overpass_end: chrono::DateTime::from_timestamp_millis( 1797444963211).unwrap(),
        captured: chrono::DateTime::from_timestamp_millis( 1797450000000).unwrap(), bbox: rect( BBOX), epsg: grid.epsg(),
        geo_transform: grid.geo_transform(), width: grid.width, height: grid.height, corners: grid.corners(),
        sources: vec![], tone: None, hotspots: vec![]
    };
    let cut = info.cut( "a/b__1", &ImageRect { x: 100, y: 200, width: 300, height: 100 }).unwrap();
    let cut_grid = SnapshotGrid { west: grid.west + 1000.0, north: grid.north - 2000.0, width: 300, height: 100, ..grid };
    assert_eq!( cut.geo_transform, cut_grid.geo_transform());
    assert_eq!( cut.corners, cut_grid.corners());
    let [w, s, e, n] = cut.bbox.to_wsen_degrees();
    assert!( cut.corners.iter().all( |p| p.longitude_degrees() >= w && p.longitude_degrees() <= e && p.latitude_degrees() >= s && p.latitude_degrees() <= n));
}
