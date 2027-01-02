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

//! offline tests for STAC search serialization, STAC item parsing and Sentinel-2 mosaic helpers

use uom::si::{f64::Length, length::meter};
use odin_common::angle::Latitude;
use chrono::{TimeZone, Utc};
use serde_json::json;
use std::fs;
use odin_orbital::{
    mosaic::{res_deg, gti_name, overview_name, find_latest_mosaic, remove_old_versions, remove_temp_files, get_tile_paths, ToneCorrection},
    mosaic_actor::{MosaicSourceKind, OrbitalMosaicConfig},
    sentinel2::{mgrs_tile, nodata_percentage, platform_for_sat_id, tci_sources},
    stac::{StacItem, StacSearch}
};

#[test]
fn test_stac_search_json() {
    let start = Utc.with_ymd_and_hms( 2026, 11, 19, 18, 6, 55).unwrap();
    let end = Utc.with_ymd_and_hms( 2026, 11, 19, 18, 18, 5).unwrap();
    let search = StacSearch::new( "sentinel-2-l2a", Some([-114.0, 31.5, -111.0, 34.5]), start, end)
        .with_property_eq( "platform", "sentinel-2b");

    let v = serde_json::to_value( &search).unwrap();
    println!("{v}");
    assert_eq!( v["collections"], json!(["sentinel-2-l2a"]));
    assert_eq!( v["bbox"], json!([-114.0, 31.5, -111.0, 34.5]));
    assert_eq!( v["datetime"], json!("2026-11-19T18:06:55Z/2026-11-19T18:18:05Z"));
    assert_eq!( v["query"], json!({"platform": {"eq": "sentinel-2b"}}));

    // no bbox and no query are omitted
    let v = serde_json::to_value( &StacSearch::new( "sentinel-2-l2a", None, start, end)).unwrap();
    assert!( v.get("bbox").is_none());
    assert!( v.get("query").is_none());
}

#[test]
fn test_stac_item() {
    let item: StacItem = serde_json::from_value( json!({
        "type": "Feature",
        "id": "S2B_12SVA_20261119_0_L2A",
        "collection": "sentinel-2-l2a",
        "bbox": [-112.1, 31.6, -110.9, 32.6],
        "properties": {
            "datetime": "2026-11-19T18:12:31.024000Z",
            "platform": "sentinel-2b",
            "grid:code": "MGRS-12SVA",
            "s2:nodata_pixel_percentage": 3.5
        },
        "assets": {
            "visual": { "href": "https://sentinel-cogs.s3.us-west-2.amazonaws.com/sentinel-s2-l2a-cogs/12/S/VA/2026/11/S2B_12SVA_20261119_0_L2A/TCI.tif",
                        "type": "image/tiff; application=geotiff; profile=cloud-optimized" },
            "thumbnail": { "href": "https://example.com/preview.jpg" }
        },
        "links": []
    })).unwrap();

    assert_eq!( item.datetime(), Some( Utc.with_ymd_and_hms( 2026, 11, 19, 18, 12, 31).unwrap() + chrono::Duration::milliseconds(24)));
    assert_eq!( item.property_str("platform"), Some("sentinel-2b"));
    assert_eq!( mgrs_tile( &item), Some("12SVA"));
    assert_eq!( nodata_percentage( &item), 3.5);

    let srcs = tci_sources( &[item]);
    assert_eq!( srcs.len(), 1);
    assert_eq!( srcs[0].id, "S2B_12SVA_20261119_0_L2A");
    assert!( srcs[0].url.ends_with("/TCI.tif"));
}

#[test]
fn test_sentinel2_helpers() {
    assert_eq!( platform_for_sat_id( 40697), Some("sentinel-2a"));
    assert_eq!( platform_for_sat_id( 42063), Some("sentinel-2b"));
    assert_eq!( platform_for_sat_id( 60989), Some("sentinel-2c"));
    assert_eq!( platform_for_sat_id( 39084), None); // Landsat-8

    let (dx, dy) = res_deg( Length::new::<meter>( 10.0), Latitude::from_degrees( 60.0));
    assert!( (dy - 10.0/111_320.0).abs() < 1e-12);
    assert!( (dx - 2.0*dy).abs() < 1e-9); // cos(60) = 0.5
}

#[test]
fn test_mosaic_versions() {
    let dir = std::env::temp_dir().join( format!("odin_test_mosaic_versions_{}", std::process::id()));
    let _ = fs::remove_dir_all( &dir);
    fs::create_dir_all( &dir).unwrap();

    assert!( find_latest_mosaic( &dir).is_none());

    let mut files: Vec<String> = ["S2B_12SVA_20261119_0_L2A.tif", "S2B_12SVB_20261119_0_L2A.tif", "S2B_12SVC_20261119_0_L2A.src.tif"] // tiles (one partial download)
        .iter().map( |s| s.to_string()).collect();
    for v in [0, 2, 10] { files.push( gti_name(v)); files.push( overview_name(v)); }
    for f in &files { fs::write( dir.join( f), b"x").unwrap(); }

    // tiles exclude partial downloads and mosaic files
    let tiles: Vec<String> = get_tile_paths( &dir).unwrap().iter().map( |p| p.file_name().unwrap().to_str().unwrap().to_string()).collect();
    assert_eq!( tiles, vec!["S2B_12SVA_20261119_0_L2A.tif", "S2B_12SVB_20261119_0_L2A.tif"]);

    // numeric (not lexical) version order
    let (v, gti) = find_latest_mosaic( &dir).unwrap();
    assert_eq!( v, 10);
    assert_eq!( gti, dir.join( "mosaic_10.gti.gpkg"));

    remove_old_versions( &dir, 10);
    assert!( !dir.join( gti_name(2)).exists());
    assert!( !dir.join( overview_name(0)).exists());
    assert!( dir.join( gti_name(10)).exists());
    assert!( dir.join( overview_name(10)).exists());
    assert_eq!( get_tile_paths( &dir).unwrap().len(), 2); // tiles are not touched

    // left over files of aborted imports are not tiles and are removed by remove_temp_files
    let temps = ["S2B_12SVD_20261119_0_L2A.tif.tmp", "S3B__olci__2026-12-26-171831z.tmp.tif", "S2B_12SVE_20261119_0_L2A.src.vrt"];
    for f in temps { fs::write( dir.join( f), b"x").unwrap(); }
    assert_eq!( get_tile_paths( &dir).unwrap().len(), 2);
    assert_eq!( remove_temp_files( &dir), 4); // including the partial download
    assert!( !dir.join( "S2B_12SVC_20261119_0_L2A.src.tif").exists());
    assert_eq!( get_tile_paths( &dir).unwrap().len(), 2);
    assert!( dir.join( gti_name(10)).exists());

    fs::remove_dir_all( &dir).unwrap();
}

#[test]
fn test_mosaic_config() {
    // the shipped configs have to parse (we don't assert their values)
    for fname in ["sentinel-2_mosaic.ron", "sentinel-3_mosaic.ron", "jpss_mosaic.ron"] {
        let path = format!("{}/configs/{fname}", env!("CARGO_MANIFEST_DIR"));
        let _config: OrbitalMosaicConfig = ron::de::from_bytes( &fs::read( &path).unwrap()).unwrap_or_else( |e| panic!("{fname}: {e}"));
    }

    let src = r#"OrbitalMosaicConfig(
        bbox: Some( GeoRect( west: -125.0, south: 32.0, east: -114.0, north: 42.5)),
        initial_delay: "2h", poll_interval: "15m", max_poll_duration: "12h", max_age: "24h",
        min_tile_fraction: 0.1, complete_tile_fraction: 0.9, quiet_polls: 2,
        quality: 85, max_jobs: 6,
        wms: ( title: "test mosaics", max_cache: 1000000, max_renders: 2, max_downsample: 64.0 ),
    )"#;
    let config: OrbitalMosaicConfig = ron::de::from_str( src).unwrap();
    assert_eq!( config.bbox.map( |r| r.to_wsen_degrees()), Some([-125.0, 32.0, -114.0, 42.5]));
    assert_eq!( config.initial_delay.as_secs(), 2 * 3600);
    assert_eq!( config.poll_interval.as_secs(), 15 * 60);
    assert_eq!( config.max_jobs, 6);
    assert_eq!( config.source, MosaicSourceKind::Sentinel2); // defaults
    assert_eq!( config.rebuild_tiles, 20);

    let config: OrbitalMosaicConfig = ron::de::from_str( &src.replace( "max_jobs: 6,", "max_jobs: 6, rebuild_tiles: 5, source: Sentinel3Olci,")).unwrap();
    assert_eq!( config.rebuild_tiles, 5);
    assert_eq!( config.source, MosaicSourceKind::Sentinel3Olci);
}

#[test]
fn test_tone_correction() {
    let tc = ToneCorrection::new( [20, 30, 60]);
    for c in 0..3 {
        let lut = tc.lut(c);
        assert_eq!( lut[0], 0);                          // nodata preserved
        assert!( lut[1..].iter().all( |v| *v >= 1));     // valid pixels never become nodata
        assert!( lut.windows(2).all( |w| w[0] <= w[1])); // monotonic
        assert_eq!( lut[255], 255);
    }
    assert_eq!( tc.lut(2)[60], 1);                       // haze is removed
    let l = tc.lut(0);
    assert!( l[200] < 255 && l[230] < 255);              // highlights are compressed, not clipped
}
