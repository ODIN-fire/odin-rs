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

// tests for the GetPaths support (directory choices of ui_dialogs.savePath)

use std::{fs, path::PathBuf};
use axum::http::StatusCode;
use odin_common::label::{annotation_stamp, file_stamp, LabelRect};
use odin_server::{
    list_subdirs, get_paths_response, snapshot_file, is_snapshot_file, is_snapshot_file_with_ext, list_snapshot_files,
    dir_attribute_stamps, paths_payload, store_dir_attributes, store_snapshot_annotation, check_new_snapshot, DIR_ATTRIBUTES_FILE
};

fn test_root (name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join( format!("odin_test_paths_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all( &dir);
    for p in ["a/b/c/d", "a/x", "b", ".hidden/y"] { fs::create_dir_all( dir.join(p)).unwrap(); }
    fs::write( dir.join("a/file.txt"), "not a dir").unwrap();
    dir
}

#[test]
fn test_list_subdirs () {
    let dir = test_root("list");

    let paths = list_subdirs( &dir, 3);
    println!("{paths:?}");
    assert_eq!( paths, vec!["a", "a/b", "a/b/c", "a/x", "b"]); // depth limited, sorted, no hidden dirs or files

    assert_eq!( list_subdirs( &dir, 1), vec!["a", "b"]);
    assert!( list_subdirs( &dir.join("nonexisting"), 3).is_empty());

    fs::remove_dir_all( &dir).unwrap();
}

#[test]
fn test_get_paths_response () {
    let dir = test_root("response");
    let roots = [("data", dir.as_path())];

    assert_eq!( get_paths_response( roots, "data", 3).status(), StatusCode::OK);
    assert_eq!( get_paths_response( roots, "other", 3).status(), StatusCode::NOT_FOUND);

    fs::remove_dir_all( &dir).unwrap();
}

#[tokio::test]
async fn test_add_path () {
    let dir = test_root("add");

    assert!( odin_server::add_path( &dir, "x/y", 2).await.is_ok());
    assert!( dir.join("x/y").is_dir());
    assert!( odin_server::add_path( &dir, "x/y", 2).await.is_ok()); // existing paths are not an error

    for invalid in ["x/y/z", "../x", "x/.y", "a b", "/x", ""] {
        let res = odin_server::add_path( &dir, invalid, 2).await;
        assert_eq!( res.err().map( |(status,_)| status), Some(StatusCode::BAD_REQUEST), "accepted {invalid:?}");
    }
    assert_eq!( list_subdirs( &dir, 2), vec!["a", "a/b", "a/x", "b", "x", "x/y"]);

    let msg = odin_server::paths_ws_msg( "test::Service", "data", &dir, 1);
    let v: serde_json::Value = serde_json::from_str( &msg).unwrap();
    assert_eq!( v["mod"], "test::Service");
    assert_eq!( v["paths"]["root"], "data");
    assert_eq!( v["paths"]["maxDepth"], 1);
    assert_eq!( v["paths"]["paths"], serde_json::json!(["a", "b", "x"]));

    fs::remove_dir_all( &dir).unwrap();
}

#[test]
fn test_snapshot_file () {
    let name = "BlackButte__2026-12-16T1808Z__S2A";
    assert_eq!( snapshot_file( "smoke/2026-12-16__BlackButte__fire", name, 2).as_deref(), Some("smoke/2026-12-16__BlackButte__fire/BlackButte__2026-12-16T1808Z__S2A"));
    assert_eq!( snapshot_file( "smoke", name, 1).as_deref(), Some("smoke/BlackButte__2026-12-16T1808Z__S2A"));
    assert!( snapshot_file( "smoke", "_dir", 2).is_none()); // reserved for directory attributes

    assert!( snapshot_file( "a/b/c", name, 2).is_none()); // too deep
    assert!( snapshot_file( "", name, 2).is_none());
    assert!( snapshot_file( "smoke", "a/b", 2).is_none()); // filename with path
    for invalid in ["x.jpg", "black butte", "..", "._x", "a\\b", "<event>"] {
        assert!( snapshot_file( "smoke", invalid, 2).is_none(), "accepted filename {invalid:?}");
        assert!( snapshot_file( invalid, name, 2).is_none(), "accepted path {invalid:?}");
    }

    assert!( is_snapshot_file( "a/b/c", 2));
    assert!( !is_snapshot_file( "c", 2)); // no path
    assert!( !is_snapshot_file( "a/b/c/d", 2));
}

#[test]
fn test_list_snapshot_files () {
    let dir = std::env::temp_dir().join( format!("odin_test_snapshot_files_{}", std::process::id()));
    let _ = fs::remove_dir_all( &dir);
    for p in ["ds/ev", "ds/ev/too_deep", "other"] { fs::create_dir_all( dir.join(p)).unwrap(); }
    for f in ["top.jpg", "ds/a.jpg", "ds/a.txt", "ds/._a.jpg", "ds/b c.jpg", "ds/x.y.jpg", "ds/ev/b.png", "ds/ev/too_deep/c.jpg", "other/d.json"] {
        fs::write( dir.join(f), "").unwrap();
    }

    let files = list_snapshot_files( &dir, 2, &["jpg", "png"]);
    println!("{files:?}");
    assert_eq!( files, vec![ ("ds/a".to_string(), "jpg".to_string()), ("ds/ev/b".to_string(), "png".to_string()) ]);
    assert_eq!( list_snapshot_files( &dir, 1, &["jpg", "png"]), vec![ ("ds/a".to_string(), "jpg".to_string()) ]);

    assert!( is_snapshot_file_with_ext( "ds/a.jpg", 2, &["jpg"]));
    assert!( !is_snapshot_file_with_ext( "ds/a.jpg", 2, &["png"]));
    assert!( !is_snapshot_file_with_ext( "ds/a", 2, &["jpg"]));
    assert!( !is_snapshot_file_with_ext( "../a.jpg", 2, &["jpg"]));

    fs::remove_dir_all( &dir).unwrap();
}

#[tokio::test]
async fn test_annotation_stamps () {
    let dir = std::env::temp_dir().join( format!("odin_test_stamps_{}", std::process::id()));
    let _ = fs::remove_dir_all( &dir);
    fs::create_dir_all( dir.join("ds")).unwrap();
    let img = dir.join("ds/a.jpg");
    fs::write( &img, "").unwrap();
    let rects = vec![ LabelRect{ x0: 0.1, y0: 0.1, x1: 0.3, y1: 0.4, cls: 0 } ];

    assert_eq!( annotation_stamp( &img), 0); // no annotation files yet
    let s1 = store_snapshot_annotation( &img, Some(&rects), None, Some(0), "a").await.ok().unwrap();
    assert!( s1 > 0);
    assert_eq!( s1, annotation_stamp( &img));

    // a client that still has the stamp of the old (non-existing) annotation is rejected with the current stamp
    let resp = store_snapshot_annotation( &img, Some(&[]), None, Some(0), "a").await.err().unwrap();
    assert_eq!( resp.status(), StatusCode::CONFLICT);
    assert!( dir.join("ds/a.txt").is_file());

    // updates with the current stamp or without stamp check succeed. Removing all annotation files resets the stamp
    std::thread::sleep( std::time::Duration::from_millis(5)); // stamps are millis
    let s2 = store_snapshot_annotation( &img, None, Some("event: test\n"), Some(s1), "a").await.ok().unwrap();
    assert!( s2 >= s1);
    let s3 = store_snapshot_annotation( &img, Some(&[]), Some(""), None, "a").await.ok().unwrap();
    assert_eq!( s3, 0);

    // directory attributes
    let ds = dir.join("ds");
    assert!( dir_attribute_stamps( &dir, 2).is_empty());
    let d1 = store_dir_attributes( &ds, "event: Five7\n", Some(0), "ds").await.ok().unwrap();
    assert_eq!( d1, file_stamp( &ds.join( DIR_ATTRIBUTES_FILE)));
    assert_eq!( dir_attribute_stamps( &dir, 2).get("ds").and_then( |v| v.as_u64()), Some(d1));
    let payload = paths_payload( "snapshot", &dir, 2);
    println!("{payload}");
    assert_eq!( payload["attributes"]["ds"].as_u64(), Some(d1));
    assert_eq!( payload["paths"][0].as_str(), Some("ds"));

    assert_eq!( store_dir_attributes( &ds, "x: 1\n", Some(0), "ds").await.err().unwrap().status(), StatusCode::CONFLICT);
    assert_eq!( store_dir_attributes( &ds, "  ", Some(d1), "ds").await.ok().unwrap(), 0); // empty attributes remove the file
    assert!( !ds.join( DIR_ATTRIBUTES_FILE).exists());

    // `_dir.yaml` is not a snapshot file
    fs::write( ds.join( DIR_ATTRIBUTES_FILE), "x: 1").unwrap();
    assert!( list_snapshot_files( &dir, 2, &["yaml"]).is_empty());

    fs::remove_dir_all( &dir).unwrap();
}

#[test]
fn test_check_new_snapshot () {
    let dir = std::env::temp_dir().join( format!("odin_test_new_snapshot_{}", std::process::id()));
    let _ = fs::remove_dir_all( &dir);
    fs::create_dir_all( dir.join("ds")).unwrap();
    fs::write( dir.join("ds/a.png"), "").unwrap();
    fs::write( dir.join("ds/b.txt"), "").unwrap(); // stray annotation file also blocks the name

    assert_eq!( check_new_snapshot( &dir, "ds/a").err().unwrap().0, StatusCode::CONFLICT); // any extension
    assert_eq!( check_new_snapshot( &dir, "ds/b").err().unwrap().0, StatusCode::CONFLICT);
    assert!( check_new_snapshot( &dir, "ds/c").is_ok());
    assert!( check_new_snapshot( &dir, "other/a").is_ok()); // non-existing path (checked separately by services)
    assert_eq!( check_new_snapshot( &dir, "a").err().unwrap().0, StatusCode::BAD_REQUEST);

    fs::remove_dir_all( &dir).unwrap();
}
