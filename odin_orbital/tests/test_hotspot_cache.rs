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

//! tests for storing and restoring cached hotspot lists (HotspotList::save_to / load_from)

use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use uom::si::{f64::{Length, Power}, length::meter, power::megawatt};
use odin_common::{angle::{Angle90, Angle180, Latitude, Longitude}, cartesian3::Cartesian3};
use odin_orbital::{Hotspot, HotspotConfidence, HotspotList, Overpass};

fn hotspot (y: f64, date: DateTime<Utc>, conf: Option<HotspotConfidence>, frp: Option<f64>)->Hotspot {
    let pos = Cartesian3 { x: -1553100.0, y, z: 2928724.0 };
    Hotspot {
        pos: pos.clone(), lon: Longitude::from_degrees(-105.92372), lat: Latitude::from_degrees(27.51276),
        area: [pos.clone(), pos.clone(), pos.clone(), pos],
        scan: Length::new::<meter>(20.0), track: Length::new::<meter>(21.0),
        rot: Angle180::from_degrees(13.0), dist: Length::new::<meter>(1234.0),
        date, conf, temp: None, frp: frp.map( |p| Power::new::<megawatt>(p)), cluster: None
    }
}

fn overpass (sat_id: u32, start: DateTime<Utc>)->Overpass {
    let mut op = Overpass::new( sat_id, Angle90::from_degrees(10.3), satkit::Duration::from_seconds(2.0), satkit::Duration::from_seconds(6038.0));
    op.start = start;
    op.end = start + TimeDelta::minutes(7);
    op
}

fn temp_dir (name: &str)->std::path::PathBuf {
    let dir = std::env::temp_dir().join( format!("odin_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all( &dir);
    std::fs::create_dir_all( &dir).unwrap();
    dir
}

#[test]
fn test_save_load_hotspots() {
    let dir = temp_dir("hotspot_cache");
    let start = Utc.with_ymd_and_hms( 2026, 12, 15, 17, 38, 45).unwrap();
    let op = overpass( 60989, start);

    let hs = vec![
        hotspot( -5443646.0, start + TimeDelta::seconds(10), Some(HotspotConfidence::High), Some(42.0)),
        hotspot( -5443000.0, start + TimeDelta::seconds(20), Some(HotspotConfidence::Low), None),
    ];
    let list = HotspotList::new( &op, hs).with_status( false, Some((3, Some(5))));
    list.save_to( &dir).unwrap();

    let restored = HotspotList::load_from( &dir, &op).unwrap().expect("no restored hotspot list");
    assert_eq!( (restored.sat_id, restored.start, restored.end), (60989, op.start, op.end));
    assert_eq!( (restored.high, restored.nominal, restored.low), (1, 0, 1));
    assert_eq!( restored.fname, list.fname);
    assert_eq!( (restored.complete, restored.progress), (false, Some((3, Some(5)))));
    assert_eq!( restored.hotspots.len(), 2);

    let h = &restored.hotspots[0];
    assert_eq!( (h.pos.x, h.pos.y, h.pos.z), (-1553100.0, -5443646.0, 2928724.0));
    assert!( (h.lon.degrees() - -105.92372).abs() < 1e-5 && (h.lat.degrees() - 27.51276).abs() < 1e-5);
    assert_eq!( (h.scan.get::<meter>(), h.track.get::<meter>(), h.dist.get::<meter>()), (20.0, 21.0, 1234.0));
    assert_eq!( h.rot.degrees(), 13.0);
    assert_eq!( h.date, start + TimeDelta::seconds(10));
    assert!( matches!( h.conf, Some(HotspotConfidence::High)));
    assert_eq!( h.frp.map( |p| p.get::<megawatt>()), Some(42.0));
    assert_eq!( h.cluster, list.hotspots[0].cluster);
    assert!( restored.hotspots[1].frp.is_none());

    // a complete list without progress info
    let list = HotspotList::new( &op, Vec::new());
    list.save_to( &dir).unwrap();
    let restored = HotspotList::load_from( &dir, &op).unwrap().unwrap();
    assert_eq!( (restored.complete, restored.progress, restored.hotspots.len()), (true, None, 0));

    let _ = std::fs::remove_dir_all( &dir);
}

#[test]
fn test_load_hotspots_without_status () {
    let dir = temp_dir("hotspot_cache_nostatus");
    let start = Utc.with_ymd_and_hms( 2026, 12, 15, 15, 59, 5).unwrap();
    let op = overpass( 60989, start);

    // files stored before the import status was saved are restored as incomplete
    let json = format!( r#"{{"satId":60989,"start":{},"end":{},"high":0,"nominal":0,"low":0,"fname":"{}","hotspots":[]}}"#,
                        op.start.timestamp_millis(), op.end.timestamp_millis(), HotspotList::filename( &op));
    std::fs::write( dir.join( HotspotList::filename( &op)), json).unwrap();
    let restored = HotspotList::load_from( &dir, &op).unwrap().unwrap();
    assert!( !restored.complete);

    // overpasses re-computed with a new TLE can have slightly different start times
    let mut recomputed = overpass( 60989, start + TimeDelta::milliseconds(150));
    recomputed.end = op.end + TimeDelta::milliseconds(150);
    let restored = HotspotList::load_from( &dir, &recomputed).unwrap().unwrap();
    assert_eq!( restored.start, recomputed.start);

    // no file for this overpass
    let other = overpass( 60989, start + TimeDelta::hours(2));
    assert!( HotspotList::load_from( &dir, &other).unwrap().is_none());

    // file content does not match the overpass
    std::fs::write( dir.join( HotspotList::filename( &other)), r#"{"satId":42063,"start":0,"end":0,"high":0,"nominal":0,"low":0,"fname":"x","hotspots":[]}"#).unwrap();
    assert!( HotspotList::load_from( &dir, &other).is_err());

    let _ = std::fs::remove_dir_all( &dir);
}
