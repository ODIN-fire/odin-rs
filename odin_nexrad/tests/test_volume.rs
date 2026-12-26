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

//! tests for volumetric reflectivity grids with synthetic sweeps

use chrono::{TimeZone, Utc};
use nexrad::model::data::{GateStatus, SweepField};
use odin_common::fname::FilenameParser;
use odin_nexrad::{*, product::station_coordinate_system, volume::*};

fn station (id: &str, lat: f64, lon: f64)->Station {
    Station { id: id.to_string(), name: id.to_string(), kind: RadarKind::Wsr88d, latitude: lat, longitude: lon, elevation_m: Some(0.0) }
}

/// test config with 1km cells and 500m layers up to 10km
fn test_config ()->VolumeConfig {
    VolumeConfig { resolution_m: 1000.0, layer_height_m: 500.0, max_height_m: 10_000.0, beam_width_deg: 1.0,
                   max_interpolation_gap_deg: 2.0, max_cells: 1_000_000, max_stations: 2, max_station_range_km: 100.0,
                   ..VolumeConfig::default() }
}

/// a full circle sweep with 1° radials and 1km gates up to 100km with constant value
fn sweep (elevation: f32, dbz: f32, status: GateStatus)->SweepField {
    let mut f = SweepField::builder( "REF", "dBZ")
        .azimuth_angles_degrees( (0..360).map( |i| i as f32 + 0.5).collect())
        .azimuth_spacing_degrees( 1.0)
        .elevation_angle_degrees( elevation)
        .first_gate_range_km( 0.5)
        .gate_interval_km( 1.0)
        .gate_count( 100)
        .build().unwrap();
    for az in 0..360 { for g in 0..100 { f.set( az, g, dbz, status).unwrap(); } }
    f
}

#[test]
fn test_beam_geometry () {
    let st = station( "KMUX", 37.155, -121.898);
    let cs = station_coordinate_system( &st).unwrap();
    let h0 = cs.antenna_height_meters();

    // beam_elevation_range has to be the inverse of the nexrad crate beam propagation model
    for (range_km, elev) in [(20.0, 0.5), (80.0, 1.5), (150.0, 4.0), (50.0, 19.5)] {
        let h = cs.beam_height_meters( range_km, elev);
        let s = cs.ground_range_km( range_km, elev) * 1000.0;
        let (e, r) = beam_elevation_range( s, h, h0);
        assert!( (e - elev).abs() < 1e-6, "elevation {e} != {elev}");
        assert!( (r - range_km).abs() < 1e-6, "range {r} != {range_km}");
    }

    let (az, d) = azimuth_distance( 37.0, -122.0, 38.0, -122.0);
    assert!( az.abs() < 1e-9 && (d - 111_195.0).abs() < 10.0, "{az} {d}");
}

#[test]
fn test_grid () {
    let cfg = test_config();
    let grid = VolumeGrid::for_bbox( &[-122.0, 37.0, -121.0, 37.5], &cfg).unwrap();
    assert_eq!( grid.nz, 20);
    assert_eq!( grid.ny, 56); // 0.5° = 55.6km
    assert!( grid.nx >= 88 && grid.nx <= 89, "{}", grid.nx); // 1° lon at 37.25° = 88.5km
    assert!( grid.east() >= -121.0 && grid.north() >= 37.5);
    assert_eq!( grid.layer_center(0), 250.0);
    assert_eq!( grid.index( 1, 0, 0), 1);
    assert_eq!( grid.index( 0, 1, 0), grid.nx);
    assert_eq!( grid.index( 0, 0, 1), grid.nx * grid.ny);

    assert!( VolumeGrid::for_bbox( &[-121.0, 37.0, -122.0, 37.5], &cfg).is_err()); // west > east
    let small = VolumeConfig { max_cells: 1000, ..test_config() };
    assert!( VolumeGrid::for_bbox( &[-122.0, 37.0, -121.0, 37.5], &small).is_err()); // too many cells

    // merge priorities: valid > below threshold > no data
    let mut g = VolumeGrid::for_bbox( &[-122.0, 37.0, -121.9, 37.1], &cfg).unwrap();
    let n = g.len();
    let mut other = vec![VOL_BELOW_THRESHOLD; n];
    other[0] = dbz_to_code( 30.0);
    g.codes[0] = dbz_to_code( 20.0);
    g.codes[1] = dbz_to_code( 20.0);
    g.merge_max( &other);
    assert_eq!( g.codes[0], dbz_to_code( 30.0));
    assert_eq!( g.codes[1], dbz_to_code( 20.0));
    assert_eq!( g.codes[2], VOL_BELOW_THRESHOLD);
    let (n_valid, n_observed, max) = g.stats();
    assert_eq!( (n_valid, n_observed, max), (2, n, Some(30.0)));
}

#[test]
fn test_select_stations () {
    let cfg = test_config(); // 100km, max 2 stations
    let bbox = [-122.0, 37.0, -121.5, 37.5];
    let catalog = vec![
        station( "AAAA", 37.2, -121.7),  // inside
        station( "BBBB", 37.2, -122.5),  // ~44km west
        station( "CCCC", 38.0, -121.7),  // ~55km north
        station( "DDDD", 40.0, -121.7),  // ~277km north
        Station { kind: RadarKind::Tdwr, ..station( "TEEE", 37.2, -121.8) }, // inside but TDWR
    ];
    assert_eq!( bbox_distance_km( &catalog[0], &bbox), 0.0);
    let d = bbox_distance_km( &catalog[1], &bbox);
    assert!( d > 40.0 && d < 50.0, "{d}");

    let ids: Vec<String> = select_stations( &catalog, &bbox, &cfg).into_iter().map( |s| s.id).collect();
    assert_eq!( ids, vec!["AAAA", "BBBB"]);

    let cfg = VolumeConfig { max_stations: 10, include_tdwr: true, ..test_config() };
    let ids: Vec<String> = select_stations( &catalog, &bbox, &cfg).into_iter().map( |s| s.id).collect();
    assert_eq!( ids, vec!["AAAA", "TEEE", "BBBB", "CCCC"]);
}

#[test]
fn test_sample_fields () {
    let st = station( "KMUX", 37.155, -121.898);
    let cs = station_coordinate_system( &st).unwrap();
    let cfg = test_config(); // half beam 0.5°, max gap 2°
    let fields = vec![ sweep( 0.5, 20.0, GateStatus::Valid), sweep( 2.0, 40.0, GateStatus::Valid), sweep( 6.0, 0.0, GateStatus::BelowThreshold) ];

    // grid east of the station (columns at 10..60km distance)
    let grid = VolumeGrid::for_bbox( &[-121.8, 37.1, -121.2, 37.2], &cfg).unwrap();
    let codes = sample_fields( &fields, &cs, &grid, &cfg);
    assert_eq!( codes.len(), grid.len());

    let h0 = cs.antenna_height_meters();
    let iy = grid.ny / 2;
    let mut n_checked = 0;
    for ix in 0..grid.nx {
        let (lon, lat) = grid.column_center( ix, iy);
        let (_, s) = azimuth_distance( cs.latitude(), cs.longitude(), lat, lon);
        for iz in 0..grid.nz {
            let (elev, range_km) = beam_elevation_range( s, grid.layer_center( iz), h0);
            let code = codes[ grid.index( ix, iy, iz)];
            if range_km >= 100.0 { continue } // edge of the sweep range
            let expected = if (elev - 0.5).abs() <= 0.5 && elev - 0.5 < 2.0 - elev {
                Some( dbz_to_code( 20.0))
            } else if (elev - 2.0).abs() <= 0.5 {
                Some( dbz_to_code( 40.0))
            } else if elev > 1.0 && elev < 1.5 { // interpolated between 0.5° and 2.0°
                Some( dbz_to_code( 20.0 + 20.0 * ((elev - 0.5) / 1.5) as f32))
            } else if (elev - 6.0).abs() <= 0.5 {
                Some( VOL_BELOW_THRESHOLD)
            } else if elev > 2.5 && elev < 5.5 { // 4° gap > max_interpolation_gap
                Some( VOL_NO_DATA)
            } else if elev > 6.5 || elev < 0.0 { // above highest / below lowest sweep
                Some( VOL_NO_DATA)
            } else { None };

            if let Some(expected) = expected {
                // interpolated codes can differ by one 0.5dBZ step (rounding)
                assert!( (code as i32 - expected as i32).abs() <= 1, "cell {ix},{iy},{iz} (elev {elev:.2}°): {code} != {expected}");
                n_checked += 1;
            }
        }
    }
    assert!( n_checked > 300, "{n_checked}");
}

fn test_result (name: &str, file: &str, path: &std::path::Path, grid: &VolumeGrid, sources: &[VolumeSource])->VolumeResult {
    VolumeResult {
        name: volume_name( name), file: file.to_string(), path: path.to_path_buf(),
        date: sources.iter().map( |s| s.scan_time).max().unwrap(), created: Utc::now(),
        west: grid.west, south: grid.south, east: grid.east(), north: grid.north(),
        nx: grid.nx, ny: grid.ny, nz: grid.nz, z0: grid.z0, dz: grid.dz,
        sources: sources.to_vec(), n_valid: 1, n_observed: 2, max_dbz: Some(42.5),
        compute_time: std::time::Duration::from_millis( 1234), permanent: false
    }
}

#[test]
fn test_volume_files () {
    let cfg = test_config();
    let grid = VolumeGrid::for_bbox( &[-122.0, 37.0, -121.9, 37.1], &cfg).unwrap();
    let t1 = Utc.with_ymd_and_hms( 2026, 12, 21, 1, 2, 3).unwrap();
    let t2 = Utc.with_ymd_and_hms( 2026, 12, 21, 1, 0, 0).unwrap();
    let sources = vec![ VolumeSource { station: "KMUX".into(), scan_time: t1 }, VolumeSource { station: "KDAX".into(), scan_time: t2 } ];

    // names are sanitized and truncated
    assert_eq!( volume_name( " Fire 1/east "), "Fire_1-east");
    assert_eq!( volume_name( &"x".repeat( 100)).len(), MAX_VOLUME_NAME_LEN);

    let fname = volume_file_name( "Fire 1", &grid, &sources);
    assert!( is_volume_file_name( &fname));
    assert!( !is_volume_file_name( "volume__../x.bin.gz") && !is_volume_file_name( "other__x.bin.gz"));
    let p = FilenameParser::try_new_with_ext( &fname, "bin.gz").unwrap();
    assert_eq!( p.str(0).unwrap(), "volume");
    assert_eq!( p.str(1).unwrap(), "Fire_1");
    assert_eq!( p.hmsz_dtg(2).unwrap(), t1); // newest source
    // name and date identify a volume
    assert!( fname.starts_with( &volume_id_prefix( "Fire 1", &t1)));
    assert_ne!( fname, volume_file_name( "Fire 1", &grid, &sources[1..])); // different date (sequence)
    assert_ne!( fname, volume_file_name( "other", &grid, &sources));

    let dir = std::env::temp_dir().join( format!("odin_nexrad_test_volume_{}", std::process::id()));
    let path = dir.join( &fname);
    let codes: Vec<u8> = (0..grid.len()).map( |i| (i % 256) as u8).collect();
    write_volume_file( &path, &codes).unwrap();
    assert_eq!( read_volume_file( &path, grid.len()).unwrap(), codes);
    assert!( read_volume_file( &path, grid.len() + 1).is_err());

    // metadata round trip and listing (files without metadata are not listed)
    assert!( list_volume_files( &dir, false).is_empty());
    let res = test_result( "Fire 1", &fname, &path, &grid, &sources);
    write_volume_meta( &res).unwrap();
    assert_eq!( volume_meta_path( &path).extension().unwrap(), "json");
    let list = list_volume_files( &dir, false);
    assert_eq!( list.len(), 1);
    let r = &list[0];
    assert_eq!( (r.name.as_str(), r.file.as_str(), r.path.as_path()), ("Fire_1", fname.as_str(), path.as_path()));
    assert_eq!( (r.date, r.sources.clone(), r.max_dbz, r.compute_time), (t1, sources.clone(), Some(42.5), res.compute_time));

    let v = res.json_value();
    assert_eq!( v["name"], "Fire_1");
    assert_eq!( v["date"], t1.timestamp_millis());
    assert_eq!( v["sources"][1]["date"], t2.timestamp_millis());
    assert_eq!( v["computeMillis"], 1234);
    assert_eq!( v["nValid"], 1);
    assert!( v.get("path").is_none());

    // purge keeps the newest files and removes the metadata of purged ones
    let other_name = volume_file_name( "other", &grid, &sources[1..]);
    let other = dir.join( &other_name);
    std::thread::sleep( std::time::Duration::from_millis(20));
    write_volume_file( &other, &codes).unwrap();
    write_volume_meta( &test_result( "other", &other_name, &other, &grid, &sources[1..])).unwrap();
    assert_eq!( list_volume_files( &dir, false).len(), 2);
    assert_eq!( list_volume_files( &dir, false)[0].name, "Fire_1"); // newest scan time first
    purge_volume_files( &dir, 1);
    assert!( !path.is_file() && !volume_meta_path( &path).is_file() && other.is_file());
    assert_eq!( list_volume_files( &dir, false).len(), 1);

    std::fs::remove_dir_all( &dir).unwrap();
}

/// saving moves transient grids (cache) to the permanent dir (data), removing deletes them in both
#[test]
fn test_save_remove_volume () {
    let cfg = test_config();
    let grid = VolumeGrid::for_bbox( &[-122.0, 37.0, -121.9, 37.1], &cfg).unwrap();
    let t = Utc.with_ymd_and_hms( 2026, 12, 21, 1, 2, 3).unwrap();
    let sources = vec![ VolumeSource { station: "KMUX".into(), scan_time: t } ];

    let root = std::env::temp_dir().join( format!("odin_nexrad_test_save_volume_{}", std::process::id()));
    let (cache, data) = (root.join("cache"), root.join("data"));
    let codes: Vec<u8> = (0..grid.len()).map( |i| (i % 7) as u8).collect();
    let mut files = Vec::new();
    for name in ["a", "b"] {
        let file = volume_file_name( name, &grid, &sources);
        let path = cache.join( &file);
        write_volume_file( &path, &codes).unwrap();
        write_volume_meta( &test_result( name, &file, &path, &grid, &sources)).unwrap();
        files.push( file);
    }
    let list = list_all_volume_files( &cache, &data);
    assert_eq!( list.len(), 2);
    assert!( list.iter().all( |v| !v.permanent));

    save_volume_file( &files[0], &cache, &data).unwrap();
    assert!( !cache.join( &files[0]).is_file() && !volume_meta_path( &cache.join( &files[0])).is_file());
    assert_eq!( read_volume_file( &data.join( &files[0]), grid.len()).unwrap(), codes);
    let list = list_all_volume_files( &cache, &data);
    assert_eq!( list.len(), 2);
    let saved = list.iter().find( |v| v.file == files[0]).unwrap();
    assert!( saved.permanent && saved.path == data.join( &files[0]));
    assert!( !list.iter().find( |v| v.file == files[1]).unwrap().permanent);
    assert!( save_volume_file( &files[0], &cache, &data).is_ok()); // already saved
    assert!( save_volume_file( "volume__x.bin.gz", &cache, &data).is_err());
    assert!( save_volume_file( "../x.bin.gz", &cache, &data).is_err());

    assert_eq!( find_volume_file( &files[0], &[&cache, &data]), Some( data.join( &files[0])));
    assert_eq!( find_volume_file( &files[1], &[&cache, &data]), Some( cache.join( &files[1])));
    assert_eq!( find_volume_file( "volume__../x.bin.gz", &[&cache, &data]), None);

    // lookup by name and date (permanent dir first)
    assert_eq!( find_volume_by_id( "a", &t, &[&data, &cache]), Some( data.join( &files[0])));
    assert_eq!( find_volume_by_id( "b", &t, &[&data, &cache]), Some( cache.join( &files[1])));
    assert_eq!( find_volume_by_id( "b", &(t + chrono::TimeDelta::seconds(1)), &[&data, &cache]), None);
    assert_eq!( find_volume_by_id( "c", &t, &[&data, &cache]), None);

    assert!( remove_volume_file( &files[0], &[&cache, &data]));
    assert!( remove_volume_file( &files[1], &[&cache, &data]));
    assert!( !remove_volume_file( &files[1], &[&cache, &data]));
    assert!( list_all_volume_files( &cache, &data).is_empty());

    std::fs::remove_dir_all( &root).unwrap();
}

#[test]
fn test_volume_config () {
    let cfg: VolumeConfig = ron::from_str( r#"( resolution_m: 750.0, max_age: "10m" )"#).unwrap();
    assert_eq!( cfg.resolution_m, 750.0);
    assert_eq!( cfg.max_age, std::time::Duration::from_secs( 600));
    assert_eq!( cfg.layer_height_m, VolumeConfig::default().layer_height_m); // default
    assert!( cfg.check().is_ok());

    let bad = VolumeConfig { layer_height_m: 0.0, ..VolumeConfig::default() };
    assert!( bad.check().is_err());
    let bad = VolumeConfig { max_height_m: 100.0, layer_height_m: 250.0, ..VolumeConfig::default() };
    assert!( bad.check().is_err());
}
