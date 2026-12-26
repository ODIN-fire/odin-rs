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

// tests use a trimmed ALERTCalifornia all_cameras-v3.json response from Oct 2026 (tests/data). Its newest frame
// is from hel69b-cam01, other cameras have frames that are up to 170902s older (avalon-cam02 has none)

use std::{fs, time::Duration};
use odin_lookout::{
    alert_ca::{parse_cameras, AlertCaConfig, AlertCaData, ALERT_CA}, CameraKind, LookoutConfig, SourceConfig, image_filename
};

const CAMERAS: &str = "tests/data/alertca_cameras.json";

fn ca_data ()->AlertCaData {
    let config = AlertCaConfig { offline_age: Duration::from_secs(3600), ..AlertCaConfig::default() };
    let mut data = AlertCaData::new( config, 15000.0);
    data.set_cameras( parse_cameras( &fs::read( CAMERAS).unwrap()).unwrap());
    data
}

#[test]
fn test_parse_cameras () {
    let cameras = parse_cameras( &fs::read( CAMERAS).unwrap()).unwrap();
    assert_eq!( cameras.len(), 13);

    let c = cameras.iter().find( |c| c.id.as_ref() == "mtchual-cam01").unwrap();
    assert_eq!( c.name, "Mt. Chual");
    assert_eq!( c.stream.as_deref(), Some("Axis-MtChaul"));
    assert_eq!( c.model.as_deref(), Some("Q6055-E"));
    assert_eq!( c.sponsor.as_deref(), Some("pge"));
    assert_eq!( c.pan, Some(292.61));
    assert_eq!( c.tilt, Some(-8.79));
    assert_eq!( c.fov, Some(62.8));
}

#[test]
fn test_cameras () {
    let data = ca_data();
    assert_eq!( data.max_fovs["Q6075-E"], 65.1);
    assert_eq!( data.max_fovs["Q6055-E"], 62.8);

    // reported pan/tilt at min zoom
    let c = data.camera( "mtchual-cam01").unwrap();
    assert_eq!( c.key.as_ref(), "alert_ca/mtchual-cam01");
    assert_eq!( c.source.as_ref(), ALERT_CA);
    assert_eq!( c.kind, CameraKind::Ptz);
    assert_eq!( c.provider.as_deref(), Some("pge"));
    assert!( c.online);
    assert!( (c.azimut.degrees() - 292.61).abs() < 1e-9);
    assert!( (c.tilt.unwrap().degrees() + 8.79).abs() < 1e-9);
    assert!( (c.zoom.unwrap() - 1.0).abs() < 1e-9);
    assert_eq!( c.image_name.as_ref(), "mtchaul"); // same as ALERTWest image names
    assert!( c.image_url.as_ref().unwrap().ends_with( "/mtchual-cam01/latest-frame.jpg"));
    assert!( data.has_ptz_values( "mtchual-cam01"));

    // zoomed in: reported zoom is the magnification relative to the max fov of the camera model
    let c = data.camera( "baldeaglemtn-cam01").unwrap();
    let mag = (65.1f64.to_radians() / 2.0).tan() / (13.61f64.to_radians() / 2.0).tan();
    assert!( (c.zoom.unwrap() - mag).abs() < 1e-9);
    assert!( (c.max_fov.degrees() - 65.1).abs() < 1e-9);
    assert!( (c.fov_angle.degrees() - 13.61).abs() < 1e-9);
    let fname = image_filename( &c);
    assert!( fname.starts_with( "baldeaglemtn1__") && fname.ends_with( &format!("__{}x__151deg.jpg", mag.round() as i64)), "{fname}");

    // no reported pan/tilt: direction from fov center
    let c = data.camera( "almaden-cam02").unwrap();
    assert!( c.tilt.is_none());
    assert!( c.azimut.degrees() >= 0.0 && c.azimut.degrees() < 360.0);
    assert!( !data.has_ptz_values( "almaden-cam02"));

    // frame older than offline_age
    let c = data.camera( "cummingsmtn-cam01").unwrap();
    assert!( !c.online);

    // no frame at all (last_frame_ts: 0)
    assert!( data.camera( "avalon-cam02").is_none());
    assert!( data.camera( "unknown-cam01").is_none());

    let infos = data.infos();
    assert_eq!( infos.len(), 13);
    let i = infos.iter().find( |i| i.id.as_ref() == "avalon-cam02").unwrap();
    assert!( !i.online);
    let i = infos.iter().find( |i| i.id.as_ref() == "hel69b-cam01").unwrap();
    assert!( i.online);
    assert_eq!( i.key.as_ref(), "alert_ca/hel69b-cam01");
}

#[test]
fn test_view_ray () {
    let data = ca_data();
    let mut c = data.camera( "lomaprieta-cam01").unwrap();
    c.tilt_offset = -0.5;
    let (bearing, pitch) = c.view_ray( 0.0, 0.0, 1920.0, 1080.0).unwrap();
    assert!( (bearing - 253.44).abs() < 1e-9);
    assert!( (pitch - (-3.86 - 0.5)).abs() < 1e-9);

    assert!( data.camera( "almaden-cam02").unwrap().view_ray( 0.0, 0.0, 1920.0, 1080.0).is_none()); // no tilt
}

#[test]
fn test_config () {
    // all values we check are set here (shipped config files can change)
    let config: LookoutConfig = ron::from_str( r#"
        LookoutConfig(
            sources: [
                AlertCa( AlertCaConfig( update_interval: "2m", offline_age: "30m", ocr: true )),
                AlertWest( AlertWestConfig( update_interval: "30s" )),
            ],
            cameras: [ "alert_ca/mtchual-cam01", "2154" ],
            default_source: "alert_west",
            viewshed: ( min_interval: "60s" ),
        )"#).unwrap();

    assert_eq!( config.sources.len(), 2);
    match &config.sources[0] {
        SourceConfig::AlertCa(c) => {
            assert_eq!( c.update_interval.as_secs(), 120);
            assert_eq!( c.offline_age.as_secs(), 1800);
            assert!( c.ocr);
        }
        other => panic!("wrong source config {other:?}")
    }
    assert_eq!( config.sources[0].source_name(), ALERT_CA);

    let configured = config.configured_cameras();
    assert!( configured.contains_key( "alert_ca/mtchual-cam01"));
    assert!( configured.contains_key( "alert_west/2154"));
}
