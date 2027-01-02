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

//! tests for Sentinel-3 OLCI true color mosaic sources and the multi source mosaic configuration (no network access
//! or data files required - rendering is covered by the odin_gdal truecolor tests)

use uom::si::length::meter;
use odin_common::geo::GeoRect;
use std::{fs, sync::Arc};
use chrono::{DateTime, Utc};
use odin_common::angle::Angle90;
use odin_gdal::truecolor::TrueColorConfig;
use odin_orbital::{
    Overpass,
    cdse::{CdseClient, CdseConfig, CdseProduct},
    mosaic_actor::{MosaicInfo, MosaicSource, MosaicSourceKind, MosaicStore, OrbitalMosaicConfig},
    sentinel3_olci::*,
};

fn utc (s: &str)->DateTime<Utc> { DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc) }

fn product (name: &str, start: &str, end: &str)->CdseProduct {
    let json = format!(r#"{{"Id":"abc-123","Name":"{name}","ContentDate":{{"Start":"{start}","End":"{end}"}}}}"#);
    serde_json::from_str( &json).unwrap()
}

/// a client with dummy credentials (we don't log in or download anything)
fn cdse_client ()->Arc<CdseClient> {
    let config: CdseConfig = ron::de::from_str( r#"CdseConfig( credentials: CdseCredentials( identity: "x", password: "y" ), max_attempts: 1 )"#).unwrap();
    Arc::new( CdseClient::new( config).unwrap())
}

fn overpass (sat_id: u32, start: &str, end: &str)->Overpass {
    let mut op = Overpass::new( sat_id, Angle90::from_degrees(46.5), satkit::Duration::from_seconds(2.0), satkit::Duration::from_seconds(6059.0));
    op.start = utc( start);
    op.end = utc( end);
    op
}

#[test]
fn test_names () {
    let op = overpass( 43437, "2026-12-26T17:17:07Z", "2026-12-26T17:25:21Z");
    assert_eq!( olci_mosaic_name( &op), "S3B__olci__2026-12-26-1717z");

    // tile ids only depend on platform and sensing start, i.e. re-processed granules are not imported again
    let p1 = product( "S3B_OL_1_EFR____20261226T171831_20261226T172131_20261226T192934_0179_128_226_2160_ESA_O_NR_004.SEN3",
                      "2026-12-26T17:18:31.208Z", "2026-12-26T17:21:31.176Z");
    let p2 = product( "S3B_OL_1_EFR____20261226T171831_20261226T172131_20261226T201010_0179_128_226_2160_ESA_O_NR_004.SEN3",
                      "2026-12-26T17:18:31.208Z", "2026-12-26T17:21:31.176Z");
    assert_eq!( olci_tile_id( &p1), "S3B__olci__2026-12-26-171831z");
    assert_eq!( olci_tile_id( &p1), olci_tile_id( &p2));

    let cdse = cdse_client();
    let url = cdse.product_node_url( &p1);
    assert!( url.ends_with( &format!("/Products(abc-123)/Nodes({})", p1.name)), "{url}");
}

#[test]
fn test_files () {
    assert_eq!( radiance_file( 8), "Oa08_radiance.nc");
    let files = olci_tile_files( true);
    for f in ["Oa08_radiance.nc", "Oa06_radiance.nc", "Oa04_radiance.nc", TIE_GEOMETRIES, INSTRUMENT_DATA, QUALITY_FLAGS, GEO_COORDINATES] {
        assert!( files.iter().any( |n| n == f), "missing {f}");
    }
    assert!( !files.iter().any( |n| n == TIE_GEO_COORDINATES));

    let files = olci_tile_files( false);
    assert!( files.iter().any( |n| n == TIE_GEO_COORDINATES) && !files.iter().any( |n| n == GEO_COORDINATES));
}

#[test]
fn test_mosaic_source () {
    let source = Sentinel3OlciMosaicSource::new( cdse_client(), TrueColorConfig::default());
    assert_eq!( source.name(), "sentinel3_olci");
    assert!( source.handles( 41335) && source.handles( 43437) && source.handles( 100690));
    assert!( !source.handles( 40697)); // S2A
    assert_eq!( source.res().get::<meter>(), 300.0);

    // 8:14 min overpass: 3 full plus up to 2 partial granules
    let op = overpass( 43437, "2026-12-26T17:17:07Z", "2026-12-26T17:25:21Z");
    assert_eq!( source.expected_tiles( &op, None), Some(4));
    let op = overpass( 43437, "2026-12-26T17:17:07Z", "2026-12-26T17:17:07Z");
    assert_eq!( source.expected_tiles( &op, None), None);
}

#[test]
fn test_mosaic_configs () {
    // the shipped configs have to parse
    for f in ["sentinel-2_mosaic.ron", "sentinel-3_mosaic.ron"] {
        let path = format!("{}/configs/{f}", env!("CARGO_MANIFEST_DIR"));
        let _config: OrbitalMosaicConfig = ron::de::from_bytes( &fs::read( &path).unwrap()).unwrap_or_else( |e| panic!("{f}: {e}"));
    }

    // source defaults to Sentinel2 and true color parameters to their defaults (for existing configs)
    let config: OrbitalMosaicConfig = ron::de::from_str( r#"OrbitalMosaicConfig(
        bbox: None, initial_delay: "1h45m", poll_interval: "15m", max_poll_duration: "6h", max_age: "24h",
        min_tile_fraction: 0.5, complete_tile_fraction: 0.9, quiet_polls: 2, quality: 85, max_jobs: 2,
        wms: ( title: "test", max_cache: 1000, max_renders: 1, max_downsample: 10.0 ),
    )"#).unwrap();
    assert_eq!( config.source, MosaicSourceKind::Sentinel2);
    assert_eq!( config.initial_delay.as_secs(), 105 * 60);
    assert!( config.true_color.rayleigh && config.true_color.ozone_du > 0.0);

    let config: OrbitalMosaicConfig = ron::de::from_str( r#"OrbitalMosaicConfig(
        source: Sentinel3Olci,
        bbox: Some( GeoRect( west: -125.0, south: 32.0, east: -114.0, north: 42.5)), initial_delay: "1h", poll_interval: "15m", max_poll_duration: "6h", max_age: "24h",
        min_tile_fraction: 0.5, complete_tile_fraction: 0.9, quiet_polls: 2, quality: 85, max_jobs: 2,
        true_color: ( rayleigh: false, ozone_du: 0.0 ),
        wms: ( title: "test", max_cache: 1000, max_renders: 1, max_downsample: 10.0 ),
    )"#).unwrap();
    assert_eq!( config.source, MosaicSourceKind::Sentinel3Olci);
    assert!( !config.true_color.rayleigh && config.true_color.ozone_du == 0.0);
    assert_eq!( config.true_color.max_sza_deg, TrueColorConfig::default().max_sza_deg); // not set
}

/// mosaic snapshots carry their source so that clients can handle snapshots of several mosaic actors
#[test]
fn test_mosaic_store_json () {
    let info = MosaicInfo {
        source: "sentinel3_olci".into(), sat_id: 43437, start: 1, end: 2, layer: "S3B__olci__2026-12-26-1717z".into(),
        version: 0, n_tiles: 4, n_expected: Some(4), bounds: GeoRect::from_wsen_degrees( -120.0, 20.0, -95.0, 57.0), complete: true
    };
    let store = MosaicStore { source: "sentinel3_olci".into(), mosaics: vec![info] };
    let v: serde_json::Value = serde_json::from_str( &store.to_json()).unwrap();
    assert_eq!( v["source"], "sentinel3_olci");
    assert_eq!( v["mosaics"][0]["source"], "sentinel3_olci");
    assert_eq!( v["mosaics"][0]["satId"], 43437);
    assert_eq!( v["mosaics"][0]["layer"], "S3B__olci__2026-12-26-1717z");
    assert_eq!( v["mosaics"][0]["bounds"], serde_json::json!([-120.0, 20.0, -95.0, 57.0])); // client format
}
