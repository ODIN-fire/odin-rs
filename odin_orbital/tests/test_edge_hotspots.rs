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

//! tests for publishing hotspots to a delta edge server and importing them with the EdgeHotspotImporter

use std::{collections::VecDeque, sync::Arc, time::Duration};
use chrono::{DateTime, TimeDelta, Utc};
use uom::si::{f64::Length, length::meter};
use odin_actor::prelude::*;
use odin_common::{angle::{Angle90, Angle180, Latitude, Longitude}, cartesian3::Cartesian3};
use odin_server::{ServerConfig, delta_edge::{DeltaEdgeConfig, DeltaEdgeServer, DeltaEdgeStore, UpdatePartition}};
use odin_orbital::{
    CompletedOverpass, Hotspot, HotspotConfidence, HotspotImporter, HotspotList, OrbitalSatelliteInfo, Overpass,
    edge_hotspots::{EdgeHotspotConfig, EdgeHotspotImporter, hotspot_item, hotspot_product, partition_update},
};

const PORT: u16 = 19418;

fn hotspot (dy: f64, dz: f64, date: DateTime<Utc>)->Hotspot {
    let pos = Cartesian3 { x: 6378137.0, y: dy, z: dz };
    Hotspot {
        pos: pos.clone(), lon: Longitude::from_degrees(0.0), lat: Latitude::from_degrees(0.0),
        area: [pos.clone(), pos.clone(), pos.clone(), pos],
        scan: Length::new::<meter>(20.0), track: Length::new::<meter>(20.0),
        rot: Angle180::from_degrees(0.0), dist: Length::new::<meter>(0.0),
        date, conf: Some(HotspotConfidence::Medium), temp: None, frp: None, cluster: None
    }
}

fn overpass (sat_id: u32, start: DateTime<Utc>, end: DateTime<Utc>)->Overpass {
    let mut op = Overpass::new( sat_id, Angle90::from_degrees(20.0), satkit::Duration::from_seconds(10.0), satkit::Duration::from_seconds(6000.0));
    op.start = start;
    op.end = end;
    op
}

#[test]
fn test_hotspot_item() {
    let mut h = hotspot( 20.0, 40.0, Utc::now());
    h.cluster = Some(3);
    let item = hotspot_item( &h).unwrap();
    assert_eq!( item.key, "6378137,20,40");
    assert!( !item.json.contains( "cluster")); // depends on other hotspots - recomputed by clients

    let h1: Hotspot = serde_json::from_str( &item.json).unwrap();
    assert_eq!( (h1.pos.y, h1.cluster), (20.0, None));
}

#[tokio::test]
async fn test_edge_import() {
    let sat_info: Arc<OrbitalSatelliteInfo> = OrbitalSatelliteInfo::from_filenames( &vec!["sentinel-2c_msi.ron"]).unwrap().remove(0);
    let product = hotspot_product( &sat_info);
    let dir = std::env::temp_dir().join( format!("odin_edge_hotspots_{}", std::process::id()));
    let _ = std::fs::remove_dir_all( &dir);

    let config: ServerConfig = ron::from_str( &format!( r#"ServerConfig( sock_addr: "127.0.0.1:{PORT}", tls: None, heartbeat_interval: None)"#)).unwrap();
    let store = DeltaEdgeStore::open( &dir, DeltaEdgeConfig::default(), &[product.as_str()]).unwrap();
    let mut actor_system = ActorSystem::new("test");
    let hedge = spawn_actor!( actor_system, "edge", DeltaEdgeServer::new( config, "s2_hotspots", store)).unwrap();
    actor_system.start_all().await.unwrap();
    sleep( Duration::from_millis(200)).await;

    // edge side overpass and the (slightly different) user server overpass computed from another TLE
    let now = Utc::now();
    let (start, end) = (now - TimeDelta::hours(3), now - TimeDelta::hours(3) + TimeDelta::minutes(12));
    let edge_op = overpass( sat_info.sat_id, start, end);
    let user_op = overpass( sat_info.sat_id, start + TimeDelta::seconds(5), end - TimeDelta::seconds(3));

    let publish = async |list: HotspotList| {
        let update = partition_update( &list, Some( now + TimeDelta::minutes(30))).unwrap();
        hedge.send_msg( UpdatePartition { product: product.clone(), update }).await.unwrap();
        sleep( Duration::from_millis(100)).await;
    };

    let edge_config = EdgeHotspotConfig { url: format!("http://127.0.0.1:{PORT}/s2_hotspots"), product: None, api_key: None, descending_only: false };
    let mut importer = EdgeHotspotImporter::new( edge_config, sat_info.clone(), Duration::from_secs(3600), Duration::from_secs(1800), Duration::from_secs(36000));
    let mut cops: VecDeque<CompletedOverpass<HotspotList>> = VecDeque::from( vec![ CompletedOverpass::new( Arc::new( user_op))]);

    // nothing published yet
    let retrieved = importer.import_hotspots( 1, &mut cops).await.unwrap();
    assert!( retrieved.is_empty());
    assert!( !importer.is_complete( &cops[0]));

    // first (partial) result
    let list = HotspotList::new( &edge_op, vec![ hotspot( 0.0, 0.0, start), hotspot( 20.0, 0.0, start)]).with_status( false, Some((5,Some(10))));
    publish( list).await;
    let retrieved = importer.import_hotspots( 1, &mut cops).await.unwrap();
    assert!( retrieved.contains(0));
    let hs = cops[0].data.as_ref().unwrap();
    assert_eq!( (hs.hotspots.len(), hs.complete, hs.progress), (2, false, Some((5,Some(10)))));
    assert!( hs.hotspots.iter().all( |h| h.cluster == Some(2)));
    assert_eq!( hs.start, cops[0].overpass.start); // lists are for the local overpass
    assert!( !importer.is_complete( &cops[0]));

    // unchanged
    let retrieved = importer.import_hotspots( 1, &mut cops).await.unwrap();
    assert!( retrieved.is_empty());

    // complete result with an additional pixel (delta) that joins the cluster
    let list = HotspotList::new( &edge_op, vec![ hotspot( 0.0, 0.0, start), hotspot( 20.0, 0.0, start), hotspot( 40.0, 0.0, start)]);
    publish( list).await;
    let retrieved = importer.import_hotspots( 1, &mut cops).await.unwrap();
    assert!( retrieved.contains(0));
    let hs = cops[0].data.as_ref().unwrap();
    assert_eq!( (hs.hotspots.len(), hs.complete), (3, true));
    assert!( hs.hotspots.iter().all( |h| h.cluster == Some(3)));
    assert!( importer.is_complete( &cops[0]));

    actor_system.terminate_and_wait( Duration::from_secs(2)).await.unwrap();
    let _ = std::fs::remove_dir_all( &dir);
}

#[test]
fn test_edge_config() {
    // the commented `edge` entry of the default config has to be valid
    let path = concat!( env!("CARGO_MANIFEST_DIR"), "/configs/sentinel-2_hotspots.ron");
    let src = std::fs::read_to_string( path).unwrap();
    let config: odin_orbital::sentinel2_hotspots::Sentinel2HotspotConfig = ron::from_str( &src).unwrap();
    assert!( config.edge.is_none());

    let config: odin_orbital::sentinel2_hotspots::Sentinel2HotspotConfig = ron::from_str( &src.replace( "//edge:", "edge:")).unwrap();
    let edge = config.edge.unwrap();
    assert_eq!( (edge.url.as_str(), edge.descending_only, edge.product), ("http://127.0.0.1:9010/s2_hotspots", true, None));
}

#[test]
fn test_edge_server_config() {
    // the default edge server config is unprotected, the commented `access` entry has to be valid
    let path = concat!( env!("CARGO_MANIFEST_DIR"), "/configs/s2_edge_server.ron");
    let src = std::fs::read_to_string( path).unwrap();
    let config: ServerConfig = ron::from_str( &src).unwrap();
    assert!( config.access.is_none());

    let config: ServerConfig = ron::from_str( &src.replace( "//access:", "access:")).unwrap();
    assert_eq!( config.access.unwrap().keys, "s2_edge_keys.ron");
}
