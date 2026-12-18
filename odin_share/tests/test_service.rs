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

use std::{fs, net::SocketAddr, path::PathBuf, time::Duration};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use odin_share::{share_service::*, store::*};

struct TempDir(PathBuf);

impl TempDir {
    fn new (name: &str)->Self {
        let dir = std::env::temp_dir().join( format!("odin_share_svc_test_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all( &dir);
        fs::create_dir_all( &dir).unwrap();
        TempDir(dir)
    }
    fn path (&self, name: &str)->PathBuf { self.0.join(name) }
}

impl Drop for TempDir {
    fn drop (&mut self) { let _ = fs::remove_dir_all( &self.0); }
}

async fn open_store (dir: &TempDir)->SharedStore {
    let config = SharedStoreConfig {
        db: dir.path("items.db"), import: None,
        change_poll_interval: Duration::from_millis(50), max_change_age: Duration::from_secs(60), change_queue: 64
    };
    SharedStore::open( &config).await.unwrap()
}

fn addr (port: u16)->SocketAddr { format!("127.0.0.1:{port}").parse().unwrap() }

/// parse a ws message into (msg_type, payload)
fn parse (ws_msg: &str)->(String,Value) {
    let v: Value = serde_json::from_str( ws_msg).unwrap();
    assert_eq!( v["mod"], MOD_PATH);
    let (k,p) = v.as_object().unwrap().iter().find( |(k,_)| *k != "mod").unwrap();
    (k.clone(), p.clone())
}

async fn request (h: &SharedItemHandler, from: SocketAddr, user: Option<&str>, msg_type: &str, payload: Value)->(String,Value) {
    let res = h.handle_request( from, user, msg_type, &payload.to_string()).await.expect("no response");
    parse( &res)
}

async fn next_change_msgs (h: &SharedItemHandler, rx: &mut broadcast::Receiver<Change>)->Vec<(Vec<SocketAddr>,(String,Value))> {
    let change = tokio::time::timeout( Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
    h.change_msgs( &change).await.into_iter().map( |(addrs,m)| (addrs, parse(&m))).collect()
}

#[tokio::test]
async fn test_requests () {
    let dir = TempDir::new("requests");
    let h = SharedItemHandler::new( open_store( &dir).await);
    let a = addr(1);

    let (t,p) = request( &h, a, None, "setShared", json!({"id":"1", "key":"incident/czu/origin", "type":"GeoPoint", "data":{"lon":-122.28,"lat":37.13}, "comment":"x"})).await;
    assert_eq!( (t.as_str(), &p["ok"], &p["id"]), ("setResult", &json!(true), &json!("1")));
    request( &h, a, None, "setShared", json!({"key":"incident/czu/cause", "type":"String", "data":"lightning"})).await;
    request( &h, a, None, "setShared", json!({"key":"view/bay_area", "type":"GeoPoint3", "data":{"lon":-122.6,"lat":38.1,"alt":8e5}})).await;

    // create semantics
    let (_,p) = request( &h, a, None, "setShared", json!({"id":"2", "key":"view/bay_area", "type":"GeoPoint3", "data":{"lon":0,"lat":0,"alt":0}, "overwrite":false})).await;
    assert_eq!( p["ok"], json!(false));
    assert!( p["error"].as_str().unwrap().contains("key exists"));

    // invalid value
    let (_,p) = request( &h, a, None, "setShared", json!({"key":"x", "type":"GeoPoint", "data":{"foo":1}})).await;
    assert_eq!( p["ok"], json!(false));

    // query
    let (t,p) = request( &h, a, None, "queryShared", json!({"id":"q", "query": {"key":"incident/**", "types":["GeoPoint"]}})).await;
    assert_eq!( t, "queryResult");
    let items = p["items"].as_array().unwrap();
    assert_eq!( items.len(), 1);
    assert_eq!( items[0]["key"], "incident/czu/origin");
    assert_eq!( items[0]["comment"], "x");
    assert_eq!( items[0]["data"]["lat"], json!(37.13));

    // children
    let (t,p) = request( &h, a, None, "childrenShared", json!({"id":"c", "prefix":""})).await;
    assert_eq!( t, "childrenResult");
    assert_eq!( p["nodes"].as_array().unwrap().iter().map( |n| n["name"].as_str().unwrap()).collect::<Vec<_>>(), vec!["incident","view"]);

    // remove
    let (t,p) = request( &h, a, None, "removeShared", json!({"id":"r", "key":"incident/czu/cause"})).await;
    assert_eq!( (t.as_str(), &p["ok"], &p["removed"]), ("removeResult", &json!(true), &json!(true)));

    // malformed requests
    let (t,p) = request( &h, a, None, "queryShared", json!({"id":"bad", "query": {"key":"{a,b"}})).await;
    assert_eq!( (t.as_str(), &p["id"]), ("requestFailed", &json!("bad")));
    let (t,_) = request( &h, a, None, "setShared", json!({"id":"bad2"})).await;
    assert_eq!( t, "requestFailed");
    assert!( h.handle_request( a, None, "unknown", "{}").await.is_none());
}

#[tokio::test]
async fn test_owner () {
    let dir = TempDir::new("owner");
    let h = SharedItemHandler::new( open_store( &dir).await);
    let a = addr(1);

    let (_,p) = request( &h, a, Some("alice"), "setShared", json!({"key":"k", "type":"I64", "data":1})).await;
    assert_eq!( p["ok"], json!(true));
    assert_eq!( h.store().get_raw("k").await.unwrap().unwrap().owner.as_deref(), Some("alice")); // owner set by server

    let (_,p) = request( &h, a, Some("bob"), "setShared", json!({"key":"k", "type":"I64", "data":2})).await;
    assert_eq!( p["ok"], json!(false));
    let (_,p) = request( &h, a, None, "removeShared", json!({"key":"k"})).await;
    assert_eq!( p["ok"], json!(false));

    let (_,p) = request( &h, a, Some("alice"), "removeShared", json!({"key":"k"})).await;
    assert_eq!( (&p["ok"], &p["removed"]), (&json!(true), &json!(true)));
}

#[tokio::test]
async fn test_watch () {
    let dir = TempDir::new("watch");
    let store = open_store( &dir).await;
    let h = SharedItemHandler::new( store.clone());
    let mut rx = store.subscribe();
    let (a, b) = (addr(1), addr(2));

    store.set( "view/x", &1i64, ItemMeta::default()).await.unwrap();
    next_change_msgs( &h, &mut rx).await; // no watches yet
    assert!( h.change_msgs( &Change { seq: 0, key: "view/x".into(), item_type: "I64".into(), op: ChangeOp::Set, time: 0 }).await.is_empty());

    // initial result
    let (t,p) = request( &h, a, None, "watchShared", json!({"id":"w1", "query": {"key":"view/*"}})).await;
    assert_eq!( (t.as_str(), p["items"].as_array().unwrap().len()), ("queryResult", 1));
    request( &h, b, None, "watchShared", json!({"id":"w2", "query": {"types":["GeoRect"], "bbox":{"west":-123,"south":37,"east":-122,"north":38}}})).await;
    request( &h, b, None, "watchShared", json!({"id":"w3", "query": {"key":"**"}})).await;
    assert_eq!( h.n_watches(), 3);

    // set within view/ -> a(w1) and b(w3)
    store.set( "view/y", &2i64, ItemMeta::default()).await.unwrap();
    let mut msgs = next_change_msgs( &h, &mut rx).await;
    msgs.sort_by_key( |(addrs,_)| addrs[0]);
    assert_eq!( msgs.len(), 2);
    assert_eq!( msgs[0].0, vec![a]);
    let (t,p) = &msgs[0].1;
    assert_eq!( (t.as_str(), &p["ids"], &p["op"], &p["key"]), ("sharedChanged", &json!(["w1"]), &json!("set"), &json!("view/y")));
    assert_eq!( p["item"]["data"], json!(2));
    assert_eq!( msgs[1].1.1["ids"], json!(["w3"]));

    // GeoRect inside bbox -> b gets w2 and w3 in one message
    store.set_raw( "area/in", "GeoRect", json!({"west":-122.5,"south":37.2,"east":-122.2,"north":37.5}), ItemMeta::default(), true).await.unwrap();
    let msgs = next_change_msgs( &h, &mut rx).await;
    assert_eq!( msgs.len(), 1);
    let mut ids: Vec<String> = serde_json::from_value( msgs[0].1.1["ids"].clone()).unwrap();
    ids.sort();
    assert_eq!( ids, vec!["w2","w3"]);

    // moved out of bbox -> remove for w2, set for w3
    store.set_raw( "area/in", "GeoRect", json!({"west":10,"south":10,"east":11,"north":11}), ItemMeta::default(), true).await.unwrap();
    let msgs = next_change_msgs( &h, &mut rx).await;
    let ops: Vec<(Value,Value)> = msgs.iter().map( |(_,(_,p))| (p["ids"].clone(), p["op"].clone())).collect();
    assert!( ops.contains( &(json!(["w2"]), json!("remove"))));
    assert!( ops.contains( &(json!(["w3"]), json!("set"))));

    // remove
    store.remove( "view/y").await.unwrap();
    let msgs = next_change_msgs( &h, &mut rx).await;
    assert_eq!( msgs.len(), 2);
    assert!( msgs.iter().all( |(_,(_,p))| p["op"] == "remove" && p.get("item").is_none()));

    // reset msgs go to all watching connections
    assert_eq!( h.reset_msgs().len(), 2);

    // unwatch and connection removal
    assert!( h.handle_request( a, None, "unwatchShared", r#"{"id":"w1"}"#).await.is_none());
    assert_eq!( h.n_watches(), 2);
    h.remove_connection( &b);
    assert_eq!( h.n_watches(), 0);
    store.set( "view/z", &3i64, ItemMeta::default()).await.unwrap();
    assert!( next_change_msgs( &h, &mut rx).await.is_empty());
}

#[test]
fn test_message_log () {
    let dir = TempDir::new("msglog");
    let log = MessageLog::new( dir.path("logs"));
    log.log( "ops", Some("alice"), "fire spotted", Some("near ridge\nmoving east")).unwrap();
    log.log( "ops", None, "update", None).unwrap();

    let text = fs::read_to_string( log.current_file()).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!( lines.len(), 4);
    assert!( lines[0].ends_with( "[ops] (alice) fire spotted"));
    assert_eq!( lines[1], "    near ridge");
    assert_eq!( lines[2], "    moving east");
    assert!( lines[3].ends_with( "[ops] update"));
}
