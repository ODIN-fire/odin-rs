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

//! tests for Elmfire ignition, datafile and WUI input generation

use std::sync::Arc;
use chrono::{DateTime,Utc};
use uom::si::{f64::Length, length::kilometer};
use odin_build::{TestDir, TestRoot};
use odin_common::{
    datetime::minutes,
    geo::{GeoPoint, GeoLineString},
    json_writer::{JsonWritable, JsonWriter},
    utm::geo_to_utm,
};
use odin_elmfire::{ElmFire, ElmfireConfig, ElmfireRun, Ignition, Wui, ignitions_to_nml};

/// test config defined here (shipped configs are only parse checked)
const CONFIG: &str = r#"ElmfireConfig (
    lf_src_name: "lf.ron", lf_res_m: 30,
    nfdrs_config_name: "nfdrs.ron", nfdrs_past_days: 6,
    wx_config_name: "openmeteo.ron", wx_res_m: 3000, wx_model: "ncep_hrrr_conus",
    bbox_size_m: 24000,
    wind_config_name: "wind.ron", wind_res_m: 150,
    hrr_ellipse_adj: 0.5,
    input_dt: Duration(secs: 3600, nanos:0),
    small_fire_cells: 8000,
    elmfire_cmd: "elmfire",
    toa_colors: [0xff000000], flin_colors: [0xff000000], vs_colors: [0xff000000], cf_colors: [0xff000000], fl_colors: [0xff000000]
)"#;

fn test_config ()->ElmfireConfig { ron::de::from_str( CONFIG).unwrap() }

#[test]
fn test_shipped_config () {
    let _: ElmfireConfig = odin_build::load_config_path( "configs/elmfire.ron").unwrap(); // parse check only
}


#[test]
fn test_ignitions_to_nml () {
    let base_date: DateTime<Utc> = DateTime::parse_from_rfc3339("2026-10-09T00:00:00Z").unwrap().to_utc();
    let ms = |s: &str| DateTime::parse_from_rfc3339(s).unwrap().timestamp_millis(); // dates are sent as epoch millis
    let json = format!( r#"[
        {{"id":1, "ignitionType":"point", "date":{}, "value":{{"lon":-121.9021,"lat":37.1682}}}},
        {{"id":2, "ignitionType":"line", "date":{},
         "value":{{"points":[{{"lon":-121.95,"lat":37.15}},{{"lon":-121.93,"lat":37.16}},{{"lon":-121.91,"lat":37.16}}]}}}},
        {{"id":3, "ignitionType":"point", "date":{}, "value":{{"lon":-121.88,"lat":37.18}}}}
    ]"#, ms("2026-10-09T00:52:00Z"), ms("2026-10-09T01:30:00Z"), ms("2026-10-09T02:00:00Z"));
    let ignitions: Vec<Ignition> = serde_json::from_str( &json).unwrap();

    let geo_center = GeoPoint::from_lon_lat_degrees( -121.9021, 37.1682);
    let nml = ignitions_to_nml( base_date, &geo_center, &ignitions).unwrap();
    println!("{nml}");

    assert!( nml.starts_with("NUM_IGNITIONS = 2\n")); // only point ignitions
    assert!( nml.contains("T_IGN(1) = 3120\n"));     // 52min
    assert!( nml.contains("X_IGN(1) = 597473\n"));
    assert!( nml.contains("Y_IGN(1) = 4114096\n"));
    assert!( nml.contains("T_IGN(2) = 7200\n"));

    // 3 point line string -> 2 line ignitions with the same time
    assert!( nml.contains("T_LINE_IGN(1) = 5400\n"));
    assert!( nml.contains("T_LINE_IGN(2) = 5400\n"));
    assert!( !nml.contains("T_LINE_IGN(3)"));

    // legs are connected: end of leg 1 is start of leg 2
    let value = |key: &str| nml.lines().find( |l| l.starts_with(key)).unwrap().split('=').nth(1).unwrap().trim().to_string();
    assert_eq!( value("X_LINE_IGN_END(1)"), value("X_LINE_IGN_START(2)"));
    assert_eq!( value("Y_LINE_IGN_END(1)"), value("Y_LINE_IGN_START(2)"));

    // JsonWritable and serde (de)serialization use the same date format (epoch millis)
    let mut w = JsonWriter::new();
    ignitions[0].write_json_to( &mut w);
    let ign: Ignition = serde_json::from_str( w.as_str()).unwrap();
    assert_eq!( ign.date(), ignitions[0].date());
    let ign: Ignition = serde_json::from_str( &serde_json::to_string( &ignitions[0]).unwrap()).unwrap();
    assert_eq!( ign.date(), ignitions[0].date());
}

#[test]
fn test_ignition_zone () {
    // -119.99 is in UTM zone 11 but the simulation center (-120.05) is in zone 10 - the ignition has to be in zone 10
    let base_date: DateTime<Utc> = DateTime::parse_from_rfc3339("2026-10-09T00:00:00Z").unwrap().to_utc();
    let date = base_date.timestamp_millis() + 600_000;
    let ignitions: Vec<Ignition> = serde_json::from_str( &format!(
        r#"[{{"id":1, "ignitionType":"point", "date":{date}, "value":{{"lon":-119.99,"lat":37.5}}}}]"#)).unwrap();

    let geo_center = GeoPoint::from_lon_lat_degrees( -120.05, 37.5);
    let nml = ignitions_to_nml( base_date, &geo_center, &ignitions).unwrap();
    println!("{nml}");

    let center = geo_to_utm( &geo_center).unwrap();
    let x: f64 = nml.lines().find( |l| l.starts_with("X_IGN(1)")).unwrap().split('=').nth(1).unwrap().trim().parse().unwrap();
    assert!( (x - center.easting).abs() < 10_000.0); // ~5km east of center in the same zone (not ~500km off)
}

#[test]
fn test_datafile_ignitions () {
    let _root = TestRoot::new(); // ElmFire run ids resolve the pkg cache dir
    let date: DateTime<Utc> = DateTime::parse_from_rfc3339("2026-10-09T00:52:00Z").unwrap().to_utc();
    let mut ef = ElmFire::from_point_ignition( "ignitionTest".to_string(), date, GeoPoint::from_lon_lat_degrees( -121.9021, 37.1682),
                                              Length::new::<kilometer>(24.0), 4, false, None, None, Vec::new()).unwrap();
    let ls = GeoLineString::from_geo_points( vec![ GeoPoint::from_lon_lat_degrees(-121.95,37.15), GeoPoint::from_lon_lat_degrees(-121.93,37.16), GeoPoint::from_lon_lat_degrees(-121.91,37.16) ]);
    ef.ignitions.push( Ignition::new_line_string( 2, date + minutes(38), ls));

    let dir = TestDir::new( "elmfire_run");
    std::fs::create_dir_all( dir.join("inputs")).unwrap();
    ef.dir = dir.path().to_path_buf();

    let config = test_config();
    let path = ef.create_datafile( &config).unwrap();
    let data = std::fs::read_to_string( &path).unwrap();

    let ign_section: Vec<&str> = data.lines().filter( |l| l.contains("IGN")).collect();
    println!("{}", ign_section.join("\n"));

    assert!( data.contains("NUM_IGNITIONS = 1\n"));
    assert!( data.contains("T_IGN(1) = 3120\n"));   // 52min after base date
    assert!( data.contains("X_IGN(1) = 597473\n"));
    assert!( data.contains("Y_IGN(1) = 4114096\n"));
    assert!( data.contains("T_LINE_IGN(1) = 5400\n")); // 52+38min
    assert!( data.contains("T_LINE_IGN(2) = 5400\n"));

    // client JSON contains the ignitions as Ignition objects
    let run = ElmfireRun{ fire: Arc::new(ef), result: None };
    let mut w = JsonWriter::new();
    run.write_json_to( &mut w);
    let json: serde_json::Value = serde_json::from_str( w.as_str()).unwrap();
    let igns = json["ignitions"].as_array().unwrap();
    assert_eq!( igns.len(), 2);
    assert_eq!( igns[0]["ignitionType"], "point");
    assert_eq!( igns[1]["value"]["points"].as_array().unwrap().len(), 3);

    // and they deserialize back into Ignitions (as sent by the client in ElmfireRequests)
    let igns1: Vec<Ignition> = serde_json::from_value( json["ignitions"].clone()).unwrap();
    assert_eq!( igns1.len(), 2);
}

#[test]
fn test_wui () {
    let _root = TestRoot::new(); // ElmFire run ids resolve the pkg cache dir
    // as sent by odin_elmfire.js getWui() (fractions already converted from percent)
    let json = r#"{"bldgArea":20, "bldgSep":10, "bldgNoBurn":0.3, "bldgFootprint":0.3, "bldgFuelModel":2,
                   "spreadModel":2, "interfaceModel":1, "hardeningFactor":1, "criticalHf":0, "bandThickness":5, "auto":true}"#;
    let wui: Wui = serde_json::from_str( json).unwrap();
    assert!( wui.check().is_ok());
    assert!( wui.auto);

    let bad: Wui = serde_json::from_str( &json.replace( r#""bldgFootprint":0.3"#, r#""bldgFootprint":30"#)).unwrap(); // unconverted percent
    assert!( bad.check().is_err());

    let date: DateTime<Utc> = DateTime::parse_from_rfc3339("2026-10-09T00:52:00Z").unwrap().to_utc();
    let mut ef = ElmFire::from_point_ignition( "wuiTest".to_string(), date, GeoPoint::from_lon_lat_degrees( -121.9021, 37.1682),
                                              Length::new::<kilometer>(24.0), 4, false, None, None, Vec::new()).unwrap();
    let dir = TestDir::new( "elmfire_run");
    std::fs::create_dir_all( dir.join("inputs")).unwrap();
    ef.dir = dir.path().to_path_buf();
    let config = test_config();

    // no &WUI group without Wui input
    let data = std::fs::read_to_string( ef.create_datafile( &config).unwrap()).unwrap();
    assert!( !data.contains("&WUI"));

    ef.wui = Some(wui);
    let data = std::fs::read_to_string( ef.create_datafile( &config).unwrap()).unwrap();
    let wui_section: Vec<&str> = data.lines().skip_while( |l| *l != "&WUI").take_while( |l| *l != "/").collect();
    println!("{}", wui_section.join("\n"));

    assert!( data.contains("USE_BLDG_SPREAD_MODEL                 = .TRUE.\n"));
    assert!( data.contains("USE_CONSTANT_BLDG_SPREAD_MODEL_PARAMS = .TRUE.\n")); // auto is not yet supported
    assert!( data.contains("BLDG_SPREAD_MODEL_TYPE                = 2\n"));
    assert!( data.contains("BLDG_NONBURNABLE_FRAC_CONSTANT        = 0.300\n"));
    assert!( data.contains("BLDG_FUEL_MODEL_CONSTANT              = 2\n"));
    assert!( data.contains("CRITICL_HF_WUI                        = 0.00\n"));
    assert!( data.contains("HRR_ELLIPSE_ADJ                       = 0.50\n"));

    // client JSON round trip
    let run = ElmfireRun{ fire: Arc::new(ef), result: None };
    let mut w = JsonWriter::new();
    run.write_json_to( &mut w);
    let json: serde_json::Value = serde_json::from_str( w.as_str()).unwrap();
    let wui1: Wui = serde_json::from_value( json["wui"].clone()).unwrap();
    assert_eq!( wui1.bldg_no_burn, 0.3);
    assert_eq!( wui1.spread_model, 2);

    // stored runs from before WUI support (no wui field) still deserialize
    let mut ef0 = run.fire.as_ref().clone();
    ef0.wui = None;
    let ron = ron::ser::to_string( &ElmfireRun{ fire: Arc::new(ef0), result: None }).unwrap().replace( ",wui:None", "");
    assert!( !ron.contains("wui:"));
    let run1: ElmfireRun = ron::de::from_str( &ron).unwrap();
    assert!( run1.fire.wui.is_none());
}
