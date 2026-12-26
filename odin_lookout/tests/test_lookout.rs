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

// tests use trimmed ALERTWest responses from Dec 2026 (tests/data)

use std::{sync::Arc, fs};
use odin_common::{BoundingBox, datetime::EpochMillis, json_writer::JsonWritable};
use odin_lookout::{
    alert_west::{calibrate_fov, parse_catalog, parse_ptz_cameras, AlertWestConfig, AlertWestData},
    viewshed::dem_area, CameraInfo, CameraKind, CameraStore, CatalogQuery, LookoutConfig, SourceConfig, image_filename, split_camera_key
};

const CATALOG: &str = "tests/data/alertwest_byloc.json";
const CAMERAS: &str = "tests/data/alertwest_cameras.json";

fn aw_data ()->AlertWestData {
    let mut data = AlertWestData::new( AlertWestConfig::default(), 15000.0);
    data.set_catalog( parse_catalog( &fs::read( CATALOG).unwrap()).unwrap());
    data.set_ptz( parse_ptz_cameras( &fs::read( CAMERAS).unwrap()).unwrap());
    data
}

#[test]
fn test_parse_catalog () {
    let catalog = parse_catalog( &fs::read( CATALOG).unwrap()).unwrap();
    println!("{} catalog cameras", catalog.len());
    assert_eq!( catalog.len(), 116);

    let n_ptz = catalog.values().filter( |c| c.is_ptz).count();
    let n_offline = catalog.values().filter( |c| !c.online).count();
    println!("{n_ptz} PTZ, {} static, {n_offline} offline", catalog.len() - n_ptz);
    assert!( n_ptz > 0 && n_ptz < catalog.len());
    assert!( n_offline > 0);

    let c = &catalog["2154"]; // Mt Chual
    assert!( c.is_ptz);
    assert_eq!( c.name, "Mt Chual");
    assert_eq!( c.el, 1080.0);
    assert!( (c.lat - 37.11935).abs() < 1e-5 && (c.lon + 121.834267).abs() < 1e-5);

    // static camera image time and URL are derived from the image filename
    let s = catalog.values().find( |c| !c.is_ptz && c.img.is_some()).unwrap();
    let t = s.image_time().unwrap();
    let url = s.image_url( "https://img.cdn.prod.alertwest.com/data/img").unwrap();
    println!("static camera {} ({:?}): {} -> {url}", s.id, s.provider, t.millis());
    assert!( t.millis() > 1_700_000_000_000);
    assert!( url.starts_with( &format!("https://img.cdn.prod.alertwest.com/data/img/{}/20", s.id)));
    assert!( url.ends_with( s.img.as_ref().unwrap()));
}

#[test]
fn test_parse_ptz () {
    let cameras = parse_ptz_cameras( &fs::read( CAMERAS).unwrap()).unwrap();
    println!("{} PTZ cameras", cameras.len());
    assert_eq!( cameras.len(), 36);

    let n_no_image = cameras.iter().filter( |c| c.image.url.is_none()).count();
    assert!( n_no_image >= 2); // test data includes cameras without image

    let c = cameras.iter().find( |c| c.site.id == "2154").unwrap();
    assert_eq!( c.source, "Mt_Chual");
    assert!( c.position.pan.is_some() && c.position.tilt.is_some() && c.image.time.is_some());
}

#[test]
fn test_fov_calibration () {
    let catalog = parse_catalog( &fs::read( CATALOG).unwrap()).unwrap();
    let models = calibrate_fov( &catalog, 3);
    for (typ, m) in &models { println!("type {typ}: fov_max {:.2}, k {:.6} ({} samples)", m.fov_max, m.k, m.n); }

    let m = models.get("6").expect("no model for camera type 6");
    assert_eq!( m.fov_max, 65.33);
    assert!( m.k > 0.004 && m.k < 0.005);

    // the model has to reproduce the reported (zoom dependent) FOV of all zoomed type 6 cameras within 10%
    let mut max_err: f64 = 0.0;
    for c in catalog.values().filter( |c| c.is_ptz && c.typ == "6" && c.fov > 0.0) {
        if let Some(zoom) = c.zoom && zoom > 1.0 {
            let err = (m.fov( zoom) - c.fov).abs() / c.fov;
            max_err = max_err.max( err);
        }
    }
    println!("max relative FOV error for type 6: {:.1}%", max_err * 100.0);
    assert!( max_err < 0.10);
    assert!( (m.fov(1.0) - m.fov_max).abs() < 1e-9);
}

#[test]
fn test_cameras () {
    let data = aw_data();

    let id: Arc<str> = Arc::from("2154");
    let c = data.camera( &id).unwrap();
    println!("{c:?}");
    assert_eq!( c.kind, CameraKind::Ptz);
    assert_eq!( c.key.as_ref(), "alert_west/2154");
    assert_eq!( c.name, "Mt Chual");
    assert!( c.tilt.is_some() && c.zoom.is_some());
    assert!( c.fov_angle.degrees() > 0.0 && c.fov_angle.degrees() <= c.max_fov.degrees());

    // zoom is reported as magnification (not as raw device value), i.e. it has to be consistent with the FOVs
    let mag = (c.max_fov.degrees().to_radians()/2.0).tan() / (c.fov_angle.degrees().to_radians()/2.0).tan();
    println!("zoom factor: {:.2}, from fov: {:.2}", c.zoom.unwrap(), mag);
    assert!( (c.zoom.unwrap() - mag).abs() < 0.01 * mag);

    assert!( c.image_url.as_ref().unwrap().contains( "/2154/"));

    let infos = data.infos();
    println!("{} catalog infos", infos.len());
    assert!( infos.len() >= 116);
    let info = infos.iter().find( |i| i.id.as_ref() == "2154").unwrap();
    assert_eq!( info.kind, CameraKind::Ptz);
    let json = info.as_json();
    println!("{json}");
    assert!( json.contains( r#""key":"alert_west/2154""#) && json.contains( r#""kind":"ptz""#));

    let s = infos.iter().find( |i| i.kind == CameraKind::Static && i.online).unwrap();
    let sc = data.camera( &s.id).unwrap();
    assert_eq!( sc.kind, CameraKind::Static);
    assert!( sc.tilt.is_none() && sc.image_url.is_some());
}

#[test]
fn test_store () {
    let data = aw_data();
    let mut store = CameraStore::new( 3);
    let c0 = data.camera( &Arc::from("2154")).unwrap();

    for i in 0..5 {
        let mut c = c0.clone();
        c.last_update = EpochMillis::new( c0.last_update.millis() + i * 60_000);
        assert!( store.update( c));
    }
    assert!( !store.update( c0.clone())); // older than latest
    assert_eq!( store.history( "alert_west/2154").unwrap().len(), 3);

    let mut w = odin_common::json_writer::JsonWriter::new();
    assert!( store.write_camera_json( "alert_west/2154", &mut w, true));
    assert_eq!( w.as_str().matches( r#""fovDist""#).count(), 3);
    assert!( w.as_str().contains( r#""configured":true"#));

    store.remove( "alert_west/2154");
    assert_eq!( store.len(), 0);
}

#[test]
fn test_view_ray () {
    let data = aw_data();
    let mut c = data.camera( &Arc::from("2154")).unwrap();
    c.tilt_offset = -0.5;
    let (bearing, pitch) = c.view_ray( 0.0, 0.0, 1920.0, 1080.0).unwrap();
    assert!( (bearing - c.azimut.degrees()).abs() < 1e-9);
    assert!( (pitch - (c.tilt.unwrap().degrees() - 0.5)).abs() < 1e-9);

    let (b_right, _) = c.view_ray( 1.0, 0.0, 1920.0, 1080.0).unwrap();
    let d = (b_right - bearing + 360.0) % 360.0;
    assert!( (d - c.fov_angle.degrees() / 2.0).abs() < 1e-6);
}

#[test]
fn test_config () {
    // all values we check are set here (shipped config files can change)
    let config: LookoutConfig = ron::from_str( r#"
        LookoutConfig(
            sources: [ AlertWest( AlertWestConfig( update_interval: "30s" )) ],
            cameras: [ "2077", (key: "2154", height_above_ground: 8.0), (key: "other/42", tilt_offset: -0.5) ],
            camera_attrs: [ (key: "1784", height_above_ground: 15.0) ],
            default_height_above_ground: 10.0,
            viewshed: ( min_interval: "60s" ),
        )"#).unwrap();

    assert_eq!( config.sources.len(), 1);
    assert!( matches!( &config.sources[0], SourceConfig::AlertWest(c) if c.update_interval.as_secs() == 30));
    assert_eq!( config.cameras.len(), 3);
    assert_eq!( config.viewshed.min_interval.as_secs(), 60);

    let configured = config.configured_cameras();
    assert_eq!( configured.len(), 3);
    assert_eq!( configured[&Arc::<str>::from("alert_west/2154")].height_above_ground, 8.0);
    assert_eq!( configured[&Arc::<str>::from("alert_west/2077")].height_above_ground, 10.0); // config default
    assert_eq!( configured[&Arc::<str>::from("other/42")].tilt_offset, -0.5);

    let attrs = config.all_camera_attrs();
    assert_eq!( attrs.len(), 4);
    assert_eq!( attrs[&Arc::<str>::from("alert_west/1784")].height_above_ground, 15.0);

    assert_eq!( config.resolve_key("other/42").as_ref(), "other/42");
    assert_eq!( config.resolve_key("2154").as_ref(), "alert_west/2154");
    assert_eq!( split_camera_key("alert_west/2154"), Some(("alert_west","2154")));
}

/// the shipped configs have to parse (we don't check their values, which are user editable)
#[test]
fn test_shipped_config () {
    for path in ["configs/lookout.ron", "configs/lookout_alertca.ron", "configs/empty_lookout.ron"] {
        let config: LookoutConfig = ron::from_str( &fs::read_to_string( path).unwrap()).unwrap_or_else( |e| panic!("{path}: {e}"));
        assert!( !config.sources.is_empty(), "{path}");
    }
}

#[test]
fn test_dem_area () {
    let (max_dist, res) = (40000.0, 30.0);
    let a = dem_area( 600_100.0, 4_100_200.0, max_dist, res);
    let b = dem_area( 609_000.0, 4_091_000.0, max_dist, res); // same 20km cell
    assert_eq!( a, b);

    // all positions within the cell have their max_dist range inside the area
    for (x,y) in [(600_100.0, 4_100_200.0), (609_000.0, 4_091_000.0)] {
        assert!( x - max_dist >= a.west && x + max_dist <= a.east && y - max_dist >= a.south && y + max_dist <= a.north);
    }
}

#[test]
fn test_filenames () {
    // image names follow the normalize_files convention <camera>__<YYYY-mm-dd-HHMMSS>__<zoom>x__<azimut>deg (Pacific Time)
    let camera = aw_data().camera( &Arc::from("2154")).unwrap(); // Axis-MtChaul, 2026-12-09T21:50:48Z, pan 292.83, zoom 1
    let fname = image_filename( &camera);
    println!("{fname}");
    assert_eq!( fname, "mtchaul__2026-12-09-135048__1x__293deg.jpg");
}


fn info (id: &str, name: &str, lon: f64, lat: f64)->CameraInfo {
    let source: Arc<str> = Arc::from("test");
    CameraInfo {
        key: Arc::from( format!("test/{id}")), source, id: Arc::from(id), kind: CameraKind::Ptz,
        name: name.to_string(), provider: None, lon, lat, alt: 0.0, online: true, azimut: None, max_fov: 0.0,
        last_update: EpochMillis::new(0)
    }
}

#[test]
fn test_catalog_query () {
    let a = info( "axn-ridge-1", "Ridge Peak 1", -122.0, 37.0);
    let b = info( "bxn-valley", "Valley View", -120.0, 39.0);

    let q = CatalogQuery::new( None, None).unwrap(); // no constraints
    assert!( q.matches( &a) && q.matches( &b));

    let q = CatalogQuery::new( None, Some("*ridge*")).unwrap(); // case insensitive name match
    assert!( q.matches( &a) && !q.matches( &b));

    let q = CatalogQuery::new( None, Some("test/bxn-*")).unwrap(); // key match
    assert!( !q.matches( &a) && q.matches( &b));

    let q = CatalogQuery::new( None, Some("*{peak,view}*")).unwrap(); // alternatives
    assert!( q.matches( &a) && q.matches( &b));

    let q = CatalogQuery::new( None, Some("  ")).unwrap(); // blank pattern is no pattern
    assert!( q.pattern.is_none());

    let bbox = BoundingBox::new( -123.0, 36.0, -121.0, 38.0);
    let q = CatalogQuery::new( Some(bbox), None).unwrap();
    assert!( q.matches( &a) && !q.matches( &b));

    let q = CatalogQuery::new( Some(bbox), Some("*valley*")).unwrap(); // both have to match
    assert!( !q.matches( &a) && !q.matches( &b));

    assert!( CatalogQuery::new( None, Some("*{ridge")).is_err()); // unclosed alternatives
}
