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

use std::{fs, path::PathBuf, time::Duration};
use serde_json::{json, Value};
use odin_common::geo::{GeoPoint, GeoPoint3, GeoRect};
use odin_share::{errors::OdinShareError, rusqlite, store::*, value::GeoBounds};

/// a fresh temp dir for each test (removed when dropped)
struct TempDir(PathBuf);

impl TempDir {
    fn new (name: &str)->Self {
        let dir = std::env::temp_dir().join( format!("odin_share_test_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all( &dir);
        fs::create_dir_all( &dir).unwrap();
        TempDir(dir)
    }
    fn path (&self, name: &str)->PathBuf { self.0.join(name) }
}

impl Drop for TempDir {
    fn drop (&mut self) { let _ = fs::remove_dir_all( &self.0); }
}

fn test_config (dir: &TempDir)->SharedStoreConfig {
    SharedStoreConfig {
        db: dir.path("items.db"),
        import: None,
        change_poll_interval: Duration::from_millis(50),
        max_change_age: Duration::from_secs(60),
        change_queue: 64,
    }
}

async fn populate (store: &SharedStore) {
    store.set( "incident/czu/origin", &GeoPoint::from_lon_lat_degrees( -122.2854, 37.137), ItemMeta::comment("ignition")).await.unwrap();
    store.set( "incident/czu/bbox", &GeoRect::from_wsen_degrees( -122.5, 36.9, -122.0, 37.3), ItemMeta::default()).await.unwrap();
    store.set( "incident/czu/cause", &"dry lightning".to_string(), ItemMeta::owner("ops")).await.unwrap();
    store.set( "incident/dixie/origin", &GeoPoint::from_lon_lat_degrees( -121.39, 39.87), ItemMeta::default()).await.unwrap();
    store.set( "view/bay_area", &GeoPoint3::from_lon_lat_degrees_alt_meters( -122.678, 38.159, 800000.0), ItemMeta::default()).await.unwrap();
    store.set( "stats/count", &42i64, ItemMeta::default()).await.unwrap();
}

#[tokio::test]
async fn test_set_get () {
    let dir = TempDir::new("set_get");
    let store = SharedStore::open( &test_config(&dir)).await.unwrap();
    populate( &store).await;

    let item = store.get::<GeoPoint>( "/incident/czu/origin/").await.unwrap().unwrap(); // non-canonical key
    assert_eq!( item.key, "incident/czu/origin");
    assert_eq!( item.item_type, "GeoPoint");
    assert_eq!( item.comment.as_deref(), Some("ignition"));
    assert!( (item.data.longitude_degrees() + 122.2854).abs() < 1e-9);
    assert!( item.created > 0 && item.modified >= item.created);

    assert_eq!( store.get_value::<String>( "incident/czu/cause").await.unwrap().unwrap(), "dry lightning");
    assert_eq!( store.get_value::<i64>( "stats/count").await.unwrap(), Some(42));
    assert!( store.get::<GeoPoint>( "nope").await.unwrap().is_none());

    // wrong type
    assert!( matches!( store.get::<GeoRect>( "incident/czu/origin").await, Err(OdinShareError::InvalidValue(_))));
    // Value gets any type
    assert!( store.get::<Value>( "incident/czu/origin").await.unwrap().is_some());

    // overwrite
    store.set( "stats/count", &43i64, ItemMeta::default()).await.unwrap();
    assert_eq!( store.get_value::<i64>( "stats/count").await.unwrap(), Some(43));

    // create conflict
    assert!( matches!( store.create( "stats/count", &1i64, ItemMeta::default()).await, Err(OdinShareError::KeyExists(_))));
    store.create( "stats/other", &1i64, ItemMeta::default()).await.unwrap();

    // invalid keys and values
    assert!( matches!( store.set( "a/*", &1i64, ItemMeta::default()).await, Err(OdinShareError::InvalidKey(_))));
    assert!( matches!( store.set_raw( "x", "GeoPoint", json!({"foo": 1}), ItemMeta::default(), true).await, Err(OdinShareError::InvalidValue(_))));
    assert!( matches!( store.set_raw( "x", "I64", json!("abc"), ItemMeta::default(), true).await, Err(OdinShareError::InvalidValue(_))));

    // unknown (client) types only need valid JSON
    store.set_raw( "x", "MyClientType", json!({"a": [1,2]}), ItemMeta::default(), true).await.unwrap();
    assert_eq!( store.get_raw( "x").await.unwrap().unwrap().data, json!({"a": [1,2]}));

    // reopen
    drop( store);
    let store = SharedStore::open( &test_config(&dir)).await.unwrap();
    assert_eq!( store.count( &Query::all()).await.unwrap(), 8);
}

#[tokio::test]
async fn test_query () {
    let dir = TempDir::new("query");
    let store = SharedStore::open( &test_config(&dir)).await.unwrap();
    populate( &store).await;

    let keys = |items: Vec<RawItem>| items.into_iter().map( |i| i.key).collect::<Vec<_>>();

    assert_eq!( keys( store.query_raw( &Query::key("incident/czu/*")).await.unwrap()),
                vec!["incident/czu/bbox", "incident/czu/cause", "incident/czu/origin"]);
    assert_eq!( keys( store.query_raw( &Query::key("**/origin")).await.unwrap()),
                vec!["incident/czu/origin", "incident/dixie/origin"]);
    assert_eq!( keys( store.query_raw( &Query::key("{view,stats}/**")).await.unwrap()),
                vec!["stats/count", "view/bay_area"]);
    assert_eq!( keys( store.query_raw( &Query::all().with_type("GeoPoint").with_type("GeoPoint3")).await.unwrap()),
                vec!["incident/czu/origin", "incident/dixie/origin", "view/bay_area"]);

    // typed query sets the type constraint
    let points = store.query::<GeoPoint>( &Query::key("incident/**")).await.unwrap();
    assert_eq!( points.len(), 2);

    // bbox: only the czu items intersect
    let bbox = GeoBounds::new( -122.6, 36.8, -122.1, 37.2);
    assert_eq!( keys( store.query_raw( &Query::all().within(bbox)).await.unwrap()), vec!["incident/czu/bbox", "incident/czu/origin"]);

    // limit and count
    assert_eq!( store.query_raw( &Query::all().limit(2)).await.unwrap().len(), 2);
    assert_eq!( store.count( &Query::key("incident/**")).await.unwrap(), 4);

    // modified_after
    let t = store.get_raw("stats/count").await.unwrap().unwrap().modified;
    tokio::time::sleep( Duration::from_millis(5)).await;
    store.set( "stats/count", &1i64, ItemMeta::default()).await.unwrap();
    assert_eq!( keys( store.query_raw( &Query::all().modified_after(t)).await.unwrap()), vec!["stats/count"]);

    // children
    let root = store.children("").await.unwrap();
    assert_eq!( root.iter().map( |n| (n.name.as_str(), n.n_items)).collect::<Vec<_>>(), vec![("incident",4), ("stats",1), ("view",1)]);
    let czu = store.children("incident/czu").await.unwrap();
    assert_eq!( czu.len(), 3);
    assert_eq!( czu[2], PathNode { name: "origin".into(), path: "incident/czu/origin".into(), n_items: 1, item_type: Some("GeoPoint".into()) });
    assert!( store.children("incident")
        .await.unwrap().iter().all( |n| n.item_type.is_none()));

    // remove
    assert!( store.remove("view/bay_area").await.unwrap());
    assert!( !store.remove("view/bay_area").await.unwrap());
    assert_eq!( store.remove_matching( &Query::key("incident/czu/**")).await.unwrap(), 3);
    assert_eq!( store.count( &Query::all()).await.unwrap(), 2);
}

async fn next_change (rx: &mut tokio::sync::broadcast::Receiver<Change>)->Change {
    tokio::time::timeout( Duration::from_secs(2), rx.recv()).await.expect("no change received").unwrap()
}

#[tokio::test]
async fn test_changes () {
    let dir = TempDir::new("changes");
    let config = test_config(&dir);
    let store = SharedStore::open( &config).await.unwrap();
    let mut rx = store.subscribe();

    store.set( "a/b", &1i64, ItemMeta::default()).await.unwrap();
    let c = next_change( &mut rx).await;
    assert_eq!( (c.key.as_str(), c.item_type.as_str(), c.op), ("a/b", "I64", ChangeOp::Set));

    store.remove( "a/b").await.unwrap();
    let c = next_change( &mut rx).await;
    assert_eq!( (c.key.as_str(), c.op), ("a/b", ChangeOp::Remove));

    // external write through an independent connection is picked up by the poll task
    {
        let conn = rusqlite::Connection::open( config.db_path()).unwrap();
        conn.busy_timeout( Duration::from_secs(5)).unwrap();
        conn.execute( "insert into items (key,type,data) values ('ext/x','F64','1.5')", []).unwrap();
        conn.execute( "update items set key = 'ext/y' where key = 'ext/x'", []).unwrap();
    }
    let c = next_change( &mut rx).await;
    assert_eq!( (c.key.as_str(), c.op), ("ext/x", ChangeOp::Set));
    let c = next_change( &mut rx).await;
    assert_eq!( (c.key.as_str(), c.op), ("ext/x", ChangeOp::Remove));
    let c = next_change( &mut rx).await;
    assert_eq!( (c.key.as_str(), c.op), ("ext/y", ChangeOp::Set));
    assert_eq!( store.get_value::<f64>("ext/y").await.unwrap(), Some(1.5));

    // invalid JSON is rejected by the db
    let conn = rusqlite::Connection::open( config.db_path()).unwrap();
    assert!( conn.execute( "insert into items (key,type,data) values ('ext/z','Json','{')", []).is_err());

    // low level access through the store connection, explicitly notified
    store.connection().call( |conn| conn.execute( "delete from items where key = 'ext/y'", [])).await.unwrap();
    assert_eq!( store.notify_changes().await.unwrap(), 1);
    let c = next_change( &mut rx).await;
    assert_eq!( (c.key.as_str(), c.op), ("ext/y", ChangeOp::Remove));

    // query change matching
    let q = Query::key("a/**").with_type("I64");
    let p = q.key_pattern().unwrap();
    let change = Change { seq: 0, key: "a/b/c".into(), item_type: "I64".into(), op: ChangeOp::Set, time: 0 };
    assert!( q.matches_change( p.as_ref(), &change));
    assert!( !q.matches_change( p.as_ref(), &Change { item_type: "F64".into(), ..change.clone() }));
    assert!( !q.matches_change( p.as_ref(), &Change { key: "b".into(), ..change }));
}

#[tokio::test]
async fn test_import_export () {
    let dir = TempDir::new("import");
    let import = dir.path("items.json");
    fs::write( &import, r#"{
        "/view/bay_area": { "type": "GeoPoint3", "owner": "🔒", "data": { "lat": 38.15910, "lon": -122.67800, "alt": 800000.0 } },
        "incident/czu/ignition": { "type": "GeoPoint", "data": { "lon": -122.2854, "lat": 37.137 } },
        "incident/czu/cause": { "type": "String", "comment": "preliminary", "data": "dry lightning" },
        "legacy/count": { "type": "U64", "data": 5 },
        "legacy/json": { "type": "Json", "data": "{\"a\": 1}" },
        "bad/point": { "type": "GeoPoint", "data": { "x": 1 } }
    }"#).unwrap();

    let config = SharedStoreConfig { import: Some( import.clone()), ..test_config(&dir) };
    let store = SharedStore::open( &config).await.unwrap();
    assert_eq!( store.count( &Query::all()).await.unwrap(), 5); // bad/point skipped

    let item = store.get_raw( "view/bay_area").await.unwrap().unwrap();
    assert_eq!( item.owner.as_deref(), Some("🔒"));
    assert_eq!( store.get_value::<i64>( "legacy/count").await.unwrap(), Some(5));
    assert_eq!( store.get_value::<Value>( "legacy/json").await.unwrap(), Some( json!({"a": 1})));

    // import only happens for new dbs
    store.remove( "legacy/count").await.unwrap();
    drop( store);
    let store = SharedStore::open( &config).await.unwrap();
    assert_eq!( store.count( &Query::all()).await.unwrap(), 4);

    // export round trip
    let export = dir.path("export.json");
    assert_eq!( store.export_json( &export, &Query::all()).await.unwrap(), 4);
    let store2 = SharedStore::open_path( dir.path("items2.db")).await.unwrap();
    assert_eq!( store2.import_json( &export).await.unwrap(), 4);
    let a = store.query_raw( &Query::all()).await.unwrap();
    let b = store2.query_raw( &Query::all()).await.unwrap();
    assert_eq!( a.iter().map( |i| (&i.key, &i.item_type, &i.data, &i.comment, &i.owner)).collect::<Vec<_>>(),
                b.iter().map( |i| (&i.key, &i.item_type, &i.data, &i.comment, &i.owner)).collect::<Vec<_>>());
}

#[test]
fn test_config_parse () {
    let config: SharedStoreConfig = ron::from_str( r#"SharedStoreConfig(
        db: "my.db", import: Some("my.json"), change_poll_interval: "500ms", max_change_age: "1h", change_queue: 16
    )"#).unwrap();
    assert_eq!( config.db, PathBuf::from("my.db"));
    assert_eq!( config.change_poll_interval, Duration::from_millis(500));
    assert_eq!( config.max_change_age, Duration::from_secs(3600));
    assert_eq!( config.change_queue, 16);

    // shipped config only has to parse
    let shipped = fs::read_to_string( concat!( env!("CARGO_MANIFEST_DIR"), "/configs/shared_store.ron")).unwrap();
    ron::from_str::<SharedStoreConfig>( &shipped).unwrap();
}
