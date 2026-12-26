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

//! tests for reading GLM-L2-LCFA files and computing flash extent density (uses the sample file in resources/)

use chrono::{TimeZone, Utc};
use odin_common::geo::GeoRect;
use odin_goesr::glm::*;

const SAMPLE: &str = "resources/OR_GLM-L2-LCFA_G19_s20262331900400_e20262331901000_c20262331901023.nc";

fn conus ()->GeoRect { GeoRect::from_wsen_degrees( -128.0, 22.0, -64.0, 52.0) }

#[test]
fn test_read_glm_file () {
    let data = read_glm_file( SAMPLE).unwrap();

    assert_eq!( data.platform, "G19");
    assert_eq!( data.start, Utc.with_ymd_and_hms( 2026, 8, 21, 19, 0, 40).unwrap());
    assert_eq!( data.end, Utc.with_ymd_and_hms( 2026, 8, 21, 19, 1, 0).unwrap());
    assert!( (data.sub_lon + 75.2).abs() < 1e-3);

    // values from ncdump
    assert_eq!( data.flashes.len(), 522);
    assert_eq!( data.n_groups, 5873);
    assert_eq!( data.events.len(), 12371); // all events have a parent flash

    for f in &data.flashes {
        assert!( f.lat > -57.6 && f.lat < 57.6 && f.lon > -139.4 && f.lon < -11.0, "flash outside of field of view: {f:?}");
        assert!( f.start <= f.end);
        assert!( f.start >= data.start - chrono::TimeDelta::seconds(5) && f.end <= data.end, "flash time out of range: {f:?}");
        assert!( f.area_km2 > 0.0 && f.energy_fj > 0.0);
    }
    // flashes are reported in the file in which they end, i.e. they can start before the file start time
    let first = data.flashes.iter().map( |f| f.start).min().unwrap();
    assert!( first < data.start && first > data.start - chrono::TimeDelta::seconds(1));

    // event coordinates (ncdump: lat -32.969..51.151, lon -128.190..-35.822)
    let (lat_min, lat_max) = data.events.lat.iter().fold( (f32::MAX, f32::MIN), |(a,b),x| (a.min(*x), b.max(*x)));
    let (lon_min, lon_max) = data.events.lon.iter().fold( (f32::MAX, f32::MIN), |(a,b),x| (a.min(*x), b.max(*x)));
    println!("event lat: {lat_min}..{lat_max}, lon: {lon_min}..{lon_max}");
    assert!( (lat_min + 32.969).abs() < 0.01 && (lat_max - 51.151).abs() < 0.01);
    assert!( (lon_min + 128.190).abs() < 0.01 && (lon_max + 35.822).abs() < 0.01);

    // events of a flash are close to the flash centroid
    for i in 0..data.events.len() {
        let f = &data.flashes[ data.events.flash_idx[i] as usize];
        assert!( (data.events.lat[i] - f.lat).abs() < 3.0 && (data.events.lon[i] - f.lon).abs() < 3.0);
    }
}

#[test]
fn test_read_glm_bytes () {
    let bytes = std::fs::read( SAMPLE).unwrap();
    let data = read_glm_bytes( "glm_test.nc", bytes).unwrap();
    assert_eq!( data.flashes.len(), 522);
    assert_eq!( data.events.len(), 12371);
}

#[test]
fn test_filter () {
    let data = read_glm_file( SAMPLE).unwrap();
    let bbox = conus();
    let sel = data.filtered_by( Some(&bbox), true);
    println!("{} of {} flashes in CONUS", sel.flashes.len(), data.flashes.len());

    assert!( sel.flashes.len() > 0 && sel.flashes.len() < data.flashes.len());
    assert!( sel.flashes.iter().all( |f| f.is_good() && f.lon >= -128.0 && f.lon <= -64.0 && f.lat >= 22.0 && f.lat <= 52.0));
    assert!( sel.events.flash_idx.iter().all( |i| (*i as usize) < sel.flashes.len()));

    let all = data.filtered_by( None, false);
    assert_eq!( all.flashes.len(), data.flashes.len());
    assert_eq!( all.events.len(), data.events.len());
}

#[test]
fn test_pixel_size () {
    let nadir = glm_pixel_size_km( 0.0, -75.0, -75.0, GLM_NADIR_PIXEL_KM);
    let conus = glm_pixel_size_km( 40.0, -100.0, -75.0, GLM_NADIR_PIXEL_KM);
    let edge = glm_pixel_size_km( 54.0, -130.0, -75.0, GLM_NADIR_PIXEL_KM);
    println!("pixel size nadir: {nadir:.1}km, CONUS: {conus:.1}km, edge: {edge:.1}km");
    assert!( (nadir - 8.0).abs() < 0.01);
    assert!( conus > nadir && edge > conus && edge <= 14.0 + 1e-9);
}

#[test]
fn test_fed_grid () {
    let bbox = GeoRect::from_wsen_degrees( -1.0, -1.0, 1.0, 1.0);
    let mut fed = FedGrid::new( &bbox, 0.02);
    assert_eq!( (fed.width, fed.height), (100, 100));

    // two events of the same flash at the same location count once, a second flash adds one
    let t = Utc.with_ymd_and_hms( 2026, 8, 21, 19, 0, 40).unwrap();
    let flash = |id| GlmFlash { id, start: t, end: t, lat: 0.0, lon: 0.0, area_km2: 64.0, energy_fj: 1.0, quality: 0 };
    let data = GlmData {
        platform: "G19".into(), start: t, end: t, sub_lon: 0.0, n_groups: 3,
        flashes: vec![ flash(1), flash(2)],
        events: GlmEvents { lat: vec![0.0, 0.0, 0.0], lon: vec![0.0, 0.01, 0.0], flash_idx: vec![0, 0, 1] },
    };
    fed.add_glm_data( &data, GLM_NADIR_PIXEL_KM);

    assert_eq!( fed.n_flashes, 2);
    assert_eq!( fed.max_count(), 2);
    let cells = fed.sparse_cells();
    // 8km footprint at nadir is ~0.072° -> 3..4 cells per dimension
    println!("{} non-zero cells", cells.len());
    assert!( cells.len() >= 9 && cells.len() <= 25);
    let center = 50 * fed.width + 50;
    assert_eq!( fed.counts[center], 2);

    // window accumulation
    let mut acc = FedGrid::new( &bbox, 0.02);
    acc.add_sparse( &cells);
    acc.add_sparse( &cells);
    assert_eq!( acc.max_count(), 4);
    acc.sub_sparse( &cells);
    assert_eq!( acc.counts, fed.counts);
}

#[test]
fn test_fed_sample () {
    let data = read_glm_file( SAMPLE).unwrap();
    let bbox = conus();
    let mut fed = FedGrid::new( &bbox, DEFAULT_FED_CELL_DEG);
    let sel = data.filtered_by( Some(&bbox), true);
    fed.add_glm_data( &sel, GLM_NADIR_PIXEL_KM);

    let cells = fed.sparse_cells();
    println!("{} flashes, {} non-zero cells, max {}", fed.n_flashes, cells.len(), fed.max_count());
    assert_eq!( fed.n_flashes, sel.flashes.len()); // all selected flashes have events inside the grid
    assert!( cells.len() > 0 && fed.max_count() > 1);
    assert!( fed.max_count() as usize <= fed.n_flashes);
}

#[test]
fn test_glm_keys () {
    let key = "GLM-L2-LCFA/2026/336/03/OR_GLM-L2-LCFA_G19_s20263360357000_e20263360357200_c20263360357221.nc";
    let t = glm_start_time( key).unwrap();
    assert_eq!( t, Utc.with_ymd_and_hms( 2026, 12, 2, 3, 57, 0).unwrap());
    assert_eq!( glm_hour_prefix( &t), "GLM-L2-LCFA/2026/336/03/");

    let sat = GlmSatConfig { sat_id: 60133, s3_region: "us-east-1".into(), bucket: "noaa-goes19".into() };
    assert_eq!( sat.name(), "G19");
}

#[test]
fn test_actor_config () {
    let cfg: GoesrGlmActorConfig = ron::from_str( &std::fs::read_to_string( "configs/goesr_glm.ron").unwrap()).unwrap();
    assert_eq!( cfg.satellites.len(), 2);
    assert_eq!( cfg.fed_window.as_secs(), 300);
    assert_eq!( cfg.fed_update_interval.as_secs(), 120);
    assert_eq!( cfg.bbox.to_wsen_degrees(), [-128.0, 22.0, -64.0, 52.0]);
}

#[test]
fn test_process_glm_bytes () {
    let bytes = std::fs::read( SAMPLE).unwrap();
    let bbox = conus();
    let mut grid = FedGrid::new( &bbox, DEFAULT_FED_CELL_DEG);
    let file = process_glm_bytes( "glm_test2.nc", bytes, &bbox, true, GLM_NADIR_PIXEL_KM, &mut grid).unwrap();
    assert_eq!( file.flashes.len(), 339);
    assert_eq!( file.fed_cells.len(), 20154);

    // the accumulated grid of a single file is the same as its contribution
    let mut acc = FedGrid::new( &bbox, DEFAULT_FED_CELL_DEG);
    acc.add_sparse( &file.fed_cells);
    assert_eq!( acc.counts, grid.counts);

    // flash batch JSON can be parsed and has the right number of flashes
    let json = flash_batch_json( 60133, "G19", &file.start, &file.end, file.flashes.iter());
    let v: serde_json::Value = serde_json::from_str( &json).unwrap();
    assert_eq!( v["satId"], 60133);
    assert_eq!( v["date"], file.end.timestamp_millis());
    let fs = v["flashes"].as_array().unwrap();
    assert_eq!( fs.len(), 339);
    assert_eq!( fs[0].as_array().unwrap().len(), 6);
}

#[test]
fn test_fed_png () {
    let bytes = std::fs::read( SAMPLE).unwrap();
    let bbox = conus();
    let mut grid = FedGrid::new( &bbox, DEFAULT_FED_CELL_DEG);
    process_glm_bytes( "glm_test3.nc", bytes, &bbox, true, GLM_NADIR_PIXEL_KM, &mut grid).unwrap();

    let path = std::env::temp_dir().join( format!("odin_glm_test_fed_{}.png", std::process::id()));
    save_u8_png( &path, grid.width, grid.height, grid.to_smoothed_sqrt_u8( DEFAULT_FED_SMOOTH_KM)).unwrap();
    let ds = odin_gdal::gdal::Dataset::open( &path).unwrap();
    assert_eq!( ds.raster_size(), (grid.width, grid.height));
    let size = std::fs::metadata( &path).unwrap().len();
    println!("FED PNG size: {size} bytes");
    assert!( size < 100_000);
    let _ = std::fs::remove_file( &path);
}

#[test]
fn test_smoothed_u8 () {
    let bbox = GeoRect::from_wsen_degrees( -1.0, -1.0, 1.0, 1.0);
    let mut grid = FedGrid::new( &bbox, 0.02);

    // no data
    assert!( grid.to_smoothed_u8( 2.5).iter().all( |v| *v == 0));

    // a single block of 5x5 cells with 100 flashes each
    for r in 48..53 { for c in 48..53 { grid.counts[r * grid.width + c] = 100; } }

    // no smoothing is the same as to_u8
    assert_eq!( grid.to_smoothed_u8( 0.0), grid.to_u8());

    let s = grid.to_smoothed_u8( 2.5);
    let raw_sum: u32 = grid.to_u8().iter().map( |v| *v as u32).sum();
    let sum: u32 = s.iter().map( |v| *v as u32).sum();
    let nz = s.iter().filter( |v| **v > 0).count();
    println!("raw: sum {raw_sum}, 25 cells; smoothed: sum {sum}, {nz} cells, center {}", s[50 * grid.width + 50]);

    assert!( nz > 25);                                               // spread out
    assert!( (sum as f64 - raw_sum as f64).abs() < 0.05 * raw_sum as f64); // (approximately) mass preserving
    let center = s[50 * grid.width + 50];
    assert!( center < 100 && center > 30);                           // peak reduced
    assert_eq!( s[50 * grid.width + 45], s[50 * grid.width + 55]);  // symmetric (lon)
    assert_eq!( s[45 * grid.width + 50], s[55 * grid.width + 50]);  // symmetric (lat)
    assert_eq!( s[0], 0);                                            // far away cells are not touched

    // sqrt encoding
    let e = grid.to_smoothed_sqrt_u8( 2.5);
    assert_eq!( e[0], 0);
    assert_eq!( e[50 * grid.width + 45], e[50 * grid.width + 55]);
    assert!( (fed_sqrt_decode( e[50 * grid.width + 50]) - center as f32).abs() < 3.0);
}

#[test]
fn test_fed_sqrt_encoding () {
    assert_eq!( fed_sqrt_encode( 0.0), 0);
    assert_eq!( fed_sqrt_encode( 0.2), 0);
    assert_eq!( fed_sqrt_encode( 1.0), 16);
    assert_eq!( fed_sqrt_encode( 4.0), 32);
    assert_eq!( fed_sqrt_encode( 1000.0), 255);
    assert!( fed_sqrt_decode( 255) > 250.0);
    for c in [0.5f32, 1.0, 2.0, 7.3, 64.0, 200.0] {
        let d = fed_sqrt_decode( fed_sqrt_encode( c));
        assert!( (d - c).abs() <= 0.1 * c.max(1.0), "{c} -> {d}");
    }
}

#[test]
fn test_store () {
    let t0 = Utc.with_ymd_and_hms( 2026, 12, 2, 3, 0, 0).unwrap();
    let frame = |sat_id: u32, min: i64| {
        let date = t0 + chrono::TimeDelta::minutes(min);
        GlmFedFrame { sat_id, sat: format!("S{sat_id}"), date, window: 300, n_flashes: 1, max_count: 1, encoding: FED_ENCODING_SQRT16.into(), bbox: [0.0,0.0,1.0,1.0],
                      file: fed_frame_file_name( &format!("S{sat_id}"), &date), path: Default::default() }
    };
    let batch = |sat_id: u32, min: i64| {
        let date = t0 + chrono::TimeDelta::minutes(min);
        GlmFlashBatch { sat_id, sat: format!("S{sat_id}"), start: date, date, n_flashes: 1,
                        file: flash_batch_file_name( &format!("S{sat_id}"), &date), path: Default::default() }
    };

    let mut store = GlmStore::default();
    for m in 0..4 { store.add_fed_frame( frame(1, m*2), 3); }
    let update = store.add_fed_frame( frame(2, 0), 3);
    assert!( matches!( &update, GlmUpdate::Fed{removed,..} if removed.is_empty()));
    let update = store.add_fed_frame( frame(1, 8), 3);
    match &update { GlmUpdate::Fed{removed,..} => { assert_eq!( removed.len(), 1); assert_eq!( removed[0].date, t0 + chrono::TimeDelta::minutes(2)); } _ => panic!() }
    assert_eq!( store.fed_frames.iter().filter( |f| f.sat_id == 1).count(), 3);
    assert_eq!( store.fed_frames.iter().filter( |f| f.sat_id == 2).count(), 1);

    let history = std::time::Duration::from_secs( 600);
    for m in 0..10 { store.add_flash_batch( batch(1, m), history); }
    let update = store.add_flash_batch( batch(1, 12), history);
    match &update { GlmUpdate::Flashes{removed,..} => assert_eq!( removed.len(), 2), _ => panic!() } // 0 and 1 are older than 12-10
    assert_eq!( update.msg_type(), "glmFlashBatch");
    let v = update.json_value();
    assert_eq!( v["removed"].as_array().unwrap().len(), 2);
    assert_eq!( v["added"]["satId"], 1);

    let update = store.add_fed_frame( frame(1, 20), 3);
    let v = update.json_value();
    assert_eq!( v["added"]["encoding"], FED_ENCODING_SQRT16);
}
