/*
 * Copyright 2026 Peter Mehlitz
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *     http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

//! tests for Sentinel-3 SLSTR FRP hotspot import. The netCDF files in `tests/data` are the fire arrays of the
//! S3A NRT FRP granule `S3A_SL_2_FRP____20261209T025625_20261209T025925_20261209T034937_0179_147_118______MAR_O_NR_003`
//! (Haiti/Cuba, night), without the 2-dim image grids

use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use uom::si::{length::meter, power::megawatt, thermodynamic_temperature::kelvin};
use odin_common::{angle::Angle90, cartesian3::Cartesian3, cartographic::Cartographic};
use odin_orbital::{
    HotspotConfidence, Overpass,
    cdse::{CdseConfig, CdseProduct, odata_datetime},
    sentinel3::{granules_cover, platform_for_sat_id, product_name_prefix, SLSTR_FRP, OLCI_EFR},
    sentinel3_hotspots::{filter_frp_pixels, frp_to_hotspot, read_frp_file, FrpDetection, FrpPixel, Sentinel3HotspotConfig},
};

const GRANULE: &str = "S3A_SL_2_FRP____20261209T025625_20261209T025925_20261209T034937_0179_147_118______MAR_O_NR_003.SEN3";

fn data_path (name: &str)->String { format!("{}/tests/data/S3A_20261209T025625_{name}", env!("CARGO_MANIFEST_DIR")) }

fn mwir_pixels ()->Vec<FrpPixel> { read_frp_file( data_path("FRP_MWIR1km_standard.nc"), FrpDetection::Mwir1km).unwrap() }
fn swir_pixels ()->Vec<FrpPixel> { read_frp_file( data_path("FRP_SWIR500m.nc"), FrpDetection::Swir500m).unwrap() }

fn utc (s: &str)->DateTime<Utc> { DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc) }

#[test]
fn test_read_mwir () {
    let px = mwir_pixels();
    for p in &px { println!("{p:?}") }
    assert_eq!( px.len(), 3); // same values as in FRP_MWIR1km_standard.csv of the product

    let p = &px[0];
    assert!( (p.lat - 18.817265).abs() < 1e-5 && (p.lon + 72.355990).abs() < 1e-5);
    assert!( (p.frp - 9.038081).abs() < 1e-5);
    assert!( matches!( p.conf, Some(HotspotConfidence::High)));
    assert!( (p.bt.unwrap() - 302.5).abs() < 1e-3); // scaled short
    assert_eq!( p.class, 1); // vegetation fire
    assert!( (p.scan - 1.303591).abs() < 1e-5 && (p.track - 1.650884).abs() < 1e-5);
    assert_eq!( p.date.format("%Y-%m-%dT%H:%M:%S").to_string(), "2026-12-09T02:58:57");
}

#[test]
fn test_read_swir () {
    let px = swir_pixels();
    for p in &px { println!("{p:?}") }
    assert_eq!( px.len(), 4);

    let p = &px[3];
    assert!( (p.lat - 21.153683).abs() < 1e-5 && (p.lon + 76.867071).abs() < 1e-5);
    assert!( (p.frp - 1.492356).abs() < 1e-5);
    assert!( p.conf.is_none() && p.bt.is_none());
    assert_eq!( p.saa, Some(0.0));
    assert!( (p.scan - 0.55).abs() < 0.01);
}

#[test]
fn test_filter () {
    let all: Vec<FrpPixel> = mwir_pixels().into_iter().chain( swir_pixels()).collect();
    assert_eq!( filter_frp_pixels( all.clone(), 0, 50.0).len(), 7);

    // mark the first MWIR pixel as gas flare - this also removes the SWIR pixels within its footprint
    let mut flare = all.clone();
    flare[0].class = 2;
    let res = filter_frp_pixels( flare, 2 | 4, 50.0);
    for p in &res { println!("{:?} {:.5},{:.5}", p.detection, p.lat, p.lon) }
    assert_eq!( res.iter().filter( |p| p.detection == FrpDetection::Mwir1km).count(), 2);
    assert_eq!( res.iter().filter( |p| p.detection == FrpDetection::Swir500m).count(), 1); // only the one near Cuba is left

    // SAA artifacts
    let mut saa = all;
    saa[6].saa = Some(100.0);
    assert_eq!( filter_frp_pixels( saa, 0, 50.0).len(), 6);
}

#[test]
fn test_hotspot () {
    // a (night, ascending) ground track west of the hotspots
    let mut op = Overpass::new( 41335, Angle90::from_degrees(39.6), satkit::Duration::from_seconds(2.0), satkit::Duration::from_seconds(6059.0));
    op.start = utc("2026-12-09T02:57:00Z");
    op.end = utc("2026-12-09T03:00:00Z");
    op.track = vec![ Cartesian3::from( &Cartographic::from_degrees( -76.0, 15.0, 814500.0)), Cartesian3::from( &Cartographic::from_degrees( -78.0, 25.0, 814500.0)) ];

    let p = &mwir_pixels()[0];
    let h = frp_to_hotspot( p, &op);
    println!("{h}");
    assert!( (h.scan.get::<meter>() - 1303.6).abs() < 1.0 && (h.track.get::<meter>() - 1650.9).abs() < 1.0);
    assert!( (h.frp.unwrap().get::<megawatt>() - 9.038).abs() < 1e-3);
    assert!( (h.temp.unwrap().get::<kelvin>() - 302.5).abs() < 1e-3);
    assert!( h.dist.get::<meter>() > 100_000.0); // the track is ~400km away
    assert!( matches!( h.conf, Some(HotspotConfidence::High)));

    let h = frp_to_hotspot( &swir_pixels()[0], &op);
    assert!( matches!( h.conf, Some(HotspotConfidence::Medium))); // SWIR detections have no confidence class
}

#[test]
fn test_product_names () {
    assert_eq!( platform_for_sat_id( 41335), Some("S3A"));
    assert_eq!( platform_for_sat_id( 43437), Some("S3B"));
    assert_eq!( platform_for_sat_id( 100690), Some("S3C"));
    assert_eq!( platform_for_sat_id( 40697), None); // S2A

    let prefix = product_name_prefix( 41335, SLSTR_FRP).unwrap();
    assert_eq!( prefix, "S3A_SL_2_FRP____");
    assert!( GRANULE.starts_with( &prefix));
    assert_eq!( product_name_prefix( 100690, OLCI_EFR).unwrap(), "S3C_OL_1_EFR____");
}

fn granule (start: &str, end: &str)->CdseProduct {
    // this is the format of the CDSE catalog response
    let json = format!(r#"{{"Id":"x","Name":"{GRANULE}","ContentDate":{{"Start":"{start}","End":"{end}"}},"PublicationDate":"2026-12-09T03:52:41.387752Z"}}"#);
    serde_json::from_str( &json).unwrap()
}

#[test]
fn test_granules_cover () {
    let gap = TimeDelta::seconds(10);
    let gs = vec![ granule( "2026-12-09T02:53:25.190234Z", "2026-12-09T02:56:25.190234Z"), granule( "2026-12-09T02:56:25.190234Z", "2026-12-09T02:59:25.190234Z") ];
    assert!( gs[1].publication_date.is_some());

    assert!( granules_cover( &gs, utc("2026-12-09T02:54:00Z"), utc("2026-12-09T02:59:00Z"), gap));
    assert!( !granules_cover( &gs, utc("2026-12-09T02:54:00Z"), utc("2026-12-09T03:01:00Z"), gap)); // missing granule at the end
    assert!( !granules_cover( &gs[1..], utc("2026-12-09T02:54:00Z"), utc("2026-12-09T02:59:00Z"), gap)); // missing granule at the start
    assert!( !granules_cover( &[], utc("2026-12-09T02:54:00Z"), utc("2026-12-09T02:59:00Z"), gap));

    assert_eq!( odata_datetime( &Utc.with_ymd_and_hms( 2026, 12, 9, 2, 56, 25).unwrap()), "2026-12-09T02:56:25.000Z");
}

#[test]
fn test_config () {
    let src = std::fs::read_to_string( format!("{}/configs/sentinel3_hotspots.ron", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let config: Sentinel3HotspotConfig = ron::from_str( &src).unwrap();
    assert!( config.bbox.is_none() && config.dem.is_none());
    assert_eq!( config.detections, vec![ FrpDetection::Mwir1km, FrpDetection::Swir500m]);
    assert_eq!( config.excluded_class_mask().unwrap(), 2 | 4 | 16 | 32);

    let config: Sentinel3HotspotConfig = ron::from_str( &src.replace( "\"industrial\"", "\"factory\"")).unwrap();
    assert!( config.excluded_class_mask().is_err());
}

#[test]
fn test_cdse_config () {
    let config: CdseConfig = ron::from_str( r#"CdseConfig( credentials: CdseCredentials( identity: "me@x.org", password: "secret"))"#).unwrap();
    assert!( config.catalog_url.starts_with( "https://catalogue.dataspace.copernicus.eu"));
    assert_eq!( config.client_id, "cdse-public");
    assert_eq!( config.max_attempts, 3);

    let dbg = format!("{config:?}");
    assert!( !dbg.contains( "secret") && !dbg.contains( "me@x.org")); // never show credentials
}
