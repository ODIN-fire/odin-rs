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

//! offline tests for Sentinel-2 L1C tile helpers and active fire detection criteria

use chrono::{NaiveDate, TimeZone, Utc};
use odin_orbital::{
    biome::{biome, biome_name},
    sentinel2_fire::{afd_s2_criteria, is_lost, is_water, schroeder_candidate, schroeder_unambiguous, screen_floor, SCHROEDER_SCREEN_FLOOR},
    sentinel2_l1c::{AwsL1cSource, L1cSource, L1cTile, aggregate, band, l1c_product_prefix, normalize_tile_id, processing_baseline, product_tile_id, split_tile_id},
};

const PRODUCT: &str = "S2C_MSIL1C_20261126T184721_N0513_R070_T11SKR_20261126T202556";

fn tile (product_name: &str)->L1cTile {
    L1cTile {
        tile_id: "11SKR".to_string(), date: NaiveDate::from_ymd_opt( 2026, 11, 26).unwrap(), seq: 1,
        timestamp: Utc.with_ymd_and_hms( 2026, 11, 26, 18, 55, 22).unwrap(), data_coverage: 55.8, cloud_coverage: 0.1,
        product_name: product_name.to_string(), path: "tiles/11/S/KR/2026/11/26/1".to_string()
    }
}

#[test]
fn test_tile_ids() {
    assert_eq!( split_tile_id( "11SKR"), Some((11, 'S', "KR")));
    assert_eq!( split_tile_id( "01CCV"), Some((1, 'C', "CV")));
    assert_eq!( split_tile_id( "1CCV"), Some((1, 'C', "CV")));
    assert_eq!( split_tile_id( "11SK"), None);
    assert_eq!( normalize_tile_id( "1CCV"), "01CCV");

    assert_eq!( product_tile_id( PRODUCT), Some("11SKR"));
    assert_eq!( processing_baseline( PRODUCT), Some(513));
    assert_eq!( l1c_product_prefix( 60989).as_deref(), Some("S2C_MSIL1C_"));
    assert_eq!( l1c_product_prefix( 40697).as_deref(), Some("S2A_MSIL1C_"));
    assert_eq!( l1c_product_prefix( 39084), None);

    assert_eq!( AwsL1cSource::date_prefix( "11SKR", &NaiveDate::from_ymd_opt( 2026, 1, 5).unwrap()).as_deref(), Some("tiles/11/S/KR/2026/1/5/"));
    assert_eq!( AwsL1cSource::date_prefix( "01CCV", &NaiveDate::from_ymd_opt( 2026, 1, 5).unwrap()).as_deref(), Some("tiles/1/C/CV/2026/1/5/"));
}

#[test]
fn test_l1c_tile() {
    let t = tile( PRODUCT);
    assert_eq!( t.id(), "S2C_11SKR_20261126_1");

    // baseline >= 04.00 has a -1000 DN offset
    assert_eq!( t.radio_offset(), -1000.0);
    assert_eq!( t.reflectance( 0), None);
    assert!( (t.reflectance( 3000).unwrap() - 0.2).abs() < 1e-6);

    let old = tile( "S2A_MSIL1C_20190701T184921_N0207_R113_T11SKR_20190701T203550");
    assert_eq!( old.radio_offset(), 0.0);
    assert!( (old.reflectance( 3000).unwrap() - 0.3).abs() < 1e-6);

    let src = AwsL1cSource::new().unwrap();
    assert_eq!( src.band_path( &t, band::B12), "/vsis3/sentinel-s2-l1c/tiles/11/S/KR/2026/11/26/1/B12.jp2");
}

#[test]
fn test_screen_floors() {
    // C1 with ρ4 = 0: ρ12 >= -b/a
    assert!( (screen_floor( biome::TROPICAL_MOIST_BROADLEAF_FORESTS) - 0.071/1.045).abs() < 1e-6);
    assert!( (screen_floor( biome::TEMPERATE_CONIFER_FORESTS) - 0.198/0.504).abs() < 1e-6);
    // Mediterranean C2 (ρ12 >= 0.355) is stronger than C1
    assert!( (screen_floor( biome::MEDITERRANEAN_FORESTS_WOODLANDS_SCRUB) - 0.355).abs() < 1e-6);
    // biomes not covered by AFD-S2 use Schroeder
    assert!( afd_s2_criteria( biome::DESERTS_XERIC_SHRUBLANDS).is_none());
    assert_eq!( screen_floor( biome::DESERTS_XERIC_SHRUBLANDS), SCHROEDER_SCREEN_FLOOR);
    assert_eq!( screen_floor( biome::NONE), SCHROEDER_SCREEN_FLOOR);
    assert_eq!( biome_name( biome::BOREAL_FORESTS_TAIGA), "Boreal Forests/Taiga");
}

#[test]
fn test_afd_s2() {
    let med = afd_s2_criteria( biome::MEDITERRANEAN_FORESTS_WOODLANDS_SCRUB).unwrap();
    assert!( med.test( 0.10, 0.60, 0.90));   // flaming fire: low red, high SWIR2 > SWIR1
    assert!( !med.test( 0.25, 0.51, 0.45));  // bright soil/sand: ρ12 < ρ11
    assert!( !med.test( 0.10, 0.30, 0.40));  // fails C3 (ρ11 < 0.475 and ρ12 < 1.0)
    assert!( med.test( 0.10, 0.30, 1.20));   // .. unless ρ12 >= 1.0 (C3 OR)
    assert!( !med.test( 0.30, 0.50, 0.40));  // fails C1

    let savanna = afd_s2_criteria( biome::TROPICAL_GRASSLANDS_SAVANNAS_SHRUBLANDS).unwrap();
    assert!( !savanna.test( 0.19, 0.375, 0.392)); // bright urban surface (Houston): passes C1 but ρ12/ρ11 ~1.05
    assert!( savanna.test( 0.19, 0.20, 0.50));    // fire: ρ12/ρ11 = 2.5

    let conifer = afd_s2_criteria( biome::TEMPERATE_CONIFER_FORESTS).unwrap();
    assert!( conifer.test( 0.05, 0.3, 0.6));
    assert!( !conifer.test( 0.05, 0.3, 0.35)); // below C1 floor
}

#[test]
fn test_schroeder() {
    assert!( schroeder_unambiguous( 0.15, 0.8));   // R75 5.3, diff 0.65
    assert!( !schroeder_unambiguous( 0.3, 0.6));   // R75 2.0
    assert!( schroeder_unambiguous( 0.0, 6.5));    // saturated B12 with dark NIR
    assert!( schroeder_candidate( 0.15, 0.35));    // R75 2.3, diff 0.2
    assert!( !schroeder_candidate( 0.30, 0.35));   // bright soil
    assert!( is_water( 0.05, 0.03, 0.02, 0.01));
    assert!( !is_water( 0.05, 0.30, 0.20, 0.10));  // vegetation

    // lost/degraded packets are filled with radiometric zero (DN ~1000, i.e. ρ ~0), not with nodata
    assert!( is_lost( -0.0035));
    assert!( is_lost( 0.006));
    assert!( is_lost( f32::NAN));
    assert!( !is_lost( 0.05));
}

#[test]
fn test_aggregate() {
    // 4x2 -> 2x1 with 2x2 means, cells containing nodata (0) become nodata
    let data: Vec<u16> = vec![ 1000, 2000, 5, 7,
                               3000, 4000, 0, 9 ];
    assert_eq!( aggregate( &data, 4, 2, 2), vec![2500, 0]);
    // odd sizes drop the incomplete last row/column
    let data: Vec<u16> = vec![ 4, 4, 9,
                               4, 4, 9,
                               9, 9, 9 ];
    assert_eq!( aggregate( &data, 3, 3, 2), vec![4]);
}

#[test]
fn test_hotspot_config() {
    let path = concat!( env!("CARGO_MANIFEST_DIR"), "/configs/sentinel-2_hotspots.ron");
    let config: odin_orbital::sentinel2_hotspots::Sentinel2HotspotConfig = ron::de::from_bytes( &std::fs::read( path).unwrap()).unwrap();
    assert!( config.bbox.is_none());
    assert_eq!( config.initial_delay.as_secs(), 2*3600 + 1800);
    assert!( config.max_poll_duration > config.initial_delay);
    assert!( !config.use_cloud_mask);
    assert!( config.persistence);
}
