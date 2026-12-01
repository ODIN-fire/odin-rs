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

//! tests for the delta edge store, manifest semantics and client/server protocol

use std::{path::PathBuf, time::Duration};
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use odin_actor::prelude::*;
use odin_server::{ServerConfig, delta_edge::*};

const PRODUCT: &str = "test-hotspots";

fn test_dir (name: &str)->PathBuf {
    let dir = std::env::temp_dir().join( format!("odin_delta_edge_{}_{name}", std::process::id()));
    let _ = std::fs::remove_dir_all( &dir);
    dir
}

fn t (h: u32, m: u32)->DateTime<Utc> { Utc.with_ymd_and_hms( 2026, 11, 29, h, m, 0).unwrap() }

#[derive(Debug,Clone,PartialEq,Serialize,Deserialize)]
struct Item { x: i32, y: i32, v: u32 }

fn items (v: &[Item])->Vec<EdgeItem> {
    v.iter().map( |it| EdgeItem::from_serializable( format!("{},{}", it.x, it.y), it).unwrap()).collect()
}

fn it (x: i32, y: i32, v: u32)->Item { Item { x, y, v } }

fn update (id: &str, state: PartitionState, v: Option<&[Item]>, next_update: Option<DateTime<Utc>>)->PartitionUpdate {
    PartitionUpdate {
        spec: PartitionSpec { id: id.to_string(), start: t(15,39), end: t(15,41), meta: None },
        state, items: v.map( items), progress: None, next_update
    }
}

fn manifest (store: &DeltaEdgeStore, since: Option<u64>, epoch: Option<i64>, now: DateTime<Utc>)->Option<Manifest> {
    store.manifest( PRODUCT, &ManifestQuery { since, epoch, ..Default::default() }, now).unwrap()
}

#[test]
fn test_deltas_and_snapshots() {
    let dir = test_dir( "deltas");
    let mut store = DeltaEdgeStore::open( &dir, DeltaEdgeConfig::default(), &[PRODUCT]).unwrap();
    let now = t(18,0);

    // pending partition without data
    assert!( store.update( PRODUCT, update( "p1", PartitionState::Pending, None, Some(t(18,30))), now).unwrap());
    let m = manifest( &store, None, None, now).unwrap();
    let epoch = m.epoch;
    assert_eq!( m.seq, 1);
    assert_eq!( m.partitions.len(), 1);
    assert_eq!( m.partitions[0].state, PartitionState::Pending);
    assert!( m.partitions[0].chunks.is_empty());
    assert_eq!( m.retry_after, 30*60);

    // up to date client
    assert!( manifest( &store, Some(1), Some(epoch), now).is_none());

    // first data is a snapshot
    let a = [it(0,0,1), it(1,0,2)];
    assert!( store.update( PRODUCT, update( "p1", PartitionState::Partial, Some(&a), Some(t(18,30))), now).unwrap());
    let m = manifest( &store, Some(1), Some(epoch), now).unwrap();
    assert_eq!( m.seq, 2);
    let c = &m.partitions[0].chunks;
    assert_eq!( c.len(), 1);
    assert_eq!( (c[0].kind, c[0].n), (ChunkKind::Snapshot, 2));

    // re-publishing the same set does not change anything
    assert!( !store.update( PRODUCT, update( "p1", PartitionState::Partial, Some(&a), Some(t(18,30))), now).unwrap());

    // additional items produce a delta with only the new items
    let b = [it(0,0,1), it(1,0,2), it(5,5,3)];
    assert!( store.update( PRODUCT, update( "p1", PartitionState::Complete, Some(&b), None), now).unwrap());
    let m = manifest( &store, Some(2), Some(epoch), now).unwrap();
    let p = &m.partitions[0];
    assert_eq!( p.state, PartitionState::Complete);
    assert_eq!( p.chunks.len(), 1); // only chunks after the cursor
    assert_eq!( (p.chunks[0].kind, p.chunks[0].n, p.chunks[0].seq), (ChunkKind::Delta, 1, 3));
    let delta: Vec<Item> = serde_json::from_slice( &std::fs::read( dir.join(PRODUCT).join("data").join( &p.chunks[0].key)).unwrap()).unwrap();
    assert_eq!( delta, vec![ it(5,5,3)]);

    // a full query gets both chunks
    let m = manifest( &store, None, None, now).unwrap();
    assert_eq!( m.partitions[0].chunks.len(), 2);

    // a changed item produces a snapshot that replaces all previous chunks
    let c2 = [it(0,0,1), it(1,0,9), it(5,5,3)];
    assert!( store.update( PRODUCT, update( "p1", PartitionState::Complete, Some(&c2), None), now).unwrap());
    let m = manifest( &store, None, None, now).unwrap();
    let p = &m.partitions[0];
    assert_eq!( p.chunks.len(), 1);
    assert_eq!( (p.chunks[0].kind, p.chunks[0].n), (ChunkKind::Snapshot, 3));

    // a removed item also produces a snapshot
    let d = [it(0,0,1), it(5,5,3)];
    assert!( store.update( PRODUCT, update( "p1", PartitionState::Complete, Some(&d), None), now).unwrap());
    let m = manifest( &store, Some(4), Some(epoch), now).unwrap();
    assert_eq!( (m.partitions[0].chunks[0].kind, m.partitions[0].chunks[0].n), (ChunkKind::Snapshot, 2));

    // all partitions are final and there is no next partition estimate
    assert_eq!( m.retry_after, DeltaEdgeConfig::default().max_retry_after.as_secs());

    // invalid cursors
    assert!( manifest( &store, Some(99), Some(epoch), now).unwrap().reset);
    assert!( manifest( &store, Some(1), Some(epoch+1), now).unwrap().reset);

    // invalid ids
    assert!( store.update( PRODUCT, update( "../p", PartitionState::Pending, None, None), now).is_err());
    let _ = std::fs::remove_dir_all( &dir);
}

#[test]
fn test_persistence_and_pruning() {
    let dir = test_dir( "persist");
    let now = t(18,0);
    let epoch = {
        let mut store = DeltaEdgeStore::open( &dir, DeltaEdgeConfig::default(), &[PRODUCT]).unwrap();
        store.update( PRODUCT, update( "p1", PartitionState::Partial, Some(&[it(0,0,1)]), None), now).unwrap();
        store.set_next_partition( PRODUCT, Some(t(20,0))).unwrap();
        manifest( &store, None, None, now).unwrap().epoch
    };

    // a re-opened store keeps epoch, seq and published items (no new chunk for already published items)
    let mut store = DeltaEdgeStore::open( &dir, DeltaEdgeConfig::default(), &[PRODUCT]).unwrap();
    let m = manifest( &store, None, None, now).unwrap();
    assert_eq!( (m.epoch, m.seq), (epoch, 2));
    assert_eq!( m.next_partition, Some(t(20,0)));
    assert_eq!( m.retry_after, (2*3600_u64).min( DeltaEdgeConfig::default().max_retry_after.as_secs())); // clamped
    assert!( !store.update( PRODUCT, update( "p1", PartitionState::Partial, Some(&[it(0,0,1)]), None), now).unwrap());

    // interval queries
    let q = ManifestQuery { from: Some(t(16,0)), ..Default::default() };
    assert!( store.manifest( PRODUCT, &q, now).unwrap().unwrap().partitions.is_empty());

    // pruning removes partitions and their files
    let key = m.partitions[0].chunks[0].key.clone();
    assert!( dir.join(PRODUCT).join("data").join(&key).is_file());
    assert_eq!( store.prune( now + TimeDelta::days(11)).unwrap(), 1);
    assert!( !dir.join(PRODUCT).join("data").join(&key).exists());
    assert!( manifest( &store, None, None, now).unwrap().partitions.is_empty());
    let _ = std::fs::remove_dir_all( &dir);
}

#[tokio::test]
async fn test_client_server() {
    let dir = test_dir( "client_server");
    let config: ServerConfig = ron::from_str( r#"ServerConfig( sock_addr: "127.0.0.1:19417", tls: None, heartbeat_interval: None)"#).unwrap();
    let store = DeltaEdgeStore::open( &dir, DeltaEdgeConfig::default(), &[PRODUCT]).unwrap();

    let mut actor_system = ActorSystem::new("test");
    let hedge = spawn_actor!( actor_system, "edge", DeltaEdgeServer::new( config, "edge", store)).unwrap();
    actor_system.start_all().await.unwrap();
    sleep( Duration::from_millis(200)).await;

    let mut client = DeltaEdgeClient::new( reqwest::Client::new(), "http://127.0.0.1:19417/edge", PRODUCT);
    let pub_update = |u: PartitionUpdate| UpdatePartition { product: PRODUCT.to_string(), update: u };

    // nothing published yet
    let r = client.poll::<Item>( None, None).await.unwrap();
    assert!( r.partitions.is_empty());
    assert_eq!( r.retry_after, Some( DeltaEdgeConfig::default().max_retry_after));

    // unchanged
    let r = client.poll::<Item>( None, None).await.unwrap();
    assert!( r.partitions.is_empty());

    // first data
    hedge.send_msg( pub_update( update( "p1", PartitionState::Partial, Some(&[it(0,0,1), it(1,0,2)]), None))).await.unwrap();
    sleep( Duration::from_millis(100)).await;
    let r = client.poll::<Item>( None, None).await.unwrap();
    assert_eq!( r.partitions.len(), 1);
    assert!( r.partitions[0].replace);
    assert_eq!( r.partitions[0].items, vec![ it(0,0,1), it(1,0,2)]);

    // delta
    hedge.send_msg( pub_update( update( "p1", PartitionState::Complete, Some(&[it(0,0,1), it(1,0,2), it(2,0,3)]), None))).await.unwrap();
    sleep( Duration::from_millis(100)).await;
    let r = client.poll::<Item>( None, None).await.unwrap();
    assert!( !r.partitions[0].replace);
    assert_eq!( r.partitions[0].info.state, PartitionState::Complete);
    assert_eq!( r.partitions[0].items, vec![ it(2,0,3)]);

    // snapshot
    hedge.send_msg( pub_update( update( "p1", PartitionState::Complete, Some(&[it(2,0,3)]), None))).await.unwrap();
    sleep( Duration::from_millis(100)).await;
    let r = client.poll::<Item>( None, None).await.unwrap();
    assert!( r.partitions[0].replace);
    assert_eq!( r.partitions[0].items, vec![ it(2,0,3)]);

    // chunks are served as immutable static files
    let key = &r.partitions[0].info.chunks[0].key;
    let resp = reqwest::get( format!("http://127.0.0.1:19417/edge/{PRODUCT}/data/{key}")).await.unwrap();
    assert_eq!( resp.headers().get("cache-control").unwrap(), "public, max-age=31536000, immutable");

    actor_system.terminate_and_wait( Duration::from_secs(2)).await.unwrap();
    let _ = std::fs::remove_dir_all( &dir);
}

#[tokio::test]
async fn test_protected_client_server() {
    use odin_common::net::ApiKey;
    use odin_server::access::{create_key, save_key_store};

    let dir = test_dir( "protected");
    std::fs::create_dir_all( &dir).unwrap();
    let keys_path = dir.join( "edge_keys.ron");
    let (key, entry) = create_key( "user-server", None, &[]).unwrap();
    save_key_store( &keys_path, &[entry]).unwrap();

    let config: ServerConfig = ron::from_str( &format!(
        r#"ServerConfig( sock_addr: "127.0.0.1:19421", tls: None, heartbeat_interval: None, access: Some( AccessConfig( keys: "{}")))"#,
        keys_path.display())).unwrap();
    let store = DeltaEdgeStore::open( dir.join("store"), DeltaEdgeConfig::default(), &[PRODUCT]).unwrap();

    let mut actor_system = ActorSystem::new("test");
    let hedge = spawn_actor!( actor_system, "edge", DeltaEdgeServer::new( config, "edge", store)).unwrap();
    actor_system.start_all().await.unwrap();
    sleep( Duration::from_millis(200)).await;

    hedge.send_msg( UpdatePartition { product: PRODUCT.to_string(), update: update( "p1", PartitionState::Complete, Some(&[it(0,0,1)]), None) }).await.unwrap();
    sleep( Duration::from_millis(100)).await;

    let url = "http://127.0.0.1:19421/edge";
    let mut client = DeltaEdgeClient::new( reqwest::Client::new(), url, PRODUCT);
    assert!( client.poll::<Item>( None, None).await.is_err()); // no key

    let mut client = DeltaEdgeClient::new( reqwest::Client::new(), url, PRODUCT).with_api_key( Some( ApiKey::new( &key)));
    let r = client.poll::<Item>( None, None).await.unwrap(); // manifest and chunk requests carry the key
    assert_eq!( r.partitions[0].items, vec![ it(0,0,1)]);

    actor_system.terminate_and_wait( Duration::from_secs(2)).await.unwrap();
    let _ = std::fs::remove_dir_all( &dir);
}
