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

use odin_server::{cut_snapshot_file, is_cut_suffix, SnapshotCutPayload};

#[test]
fn test_cut_suffix () {
    for s in ["__1", "__smoke_1", "__a-b__2", "__x__y"] { assert!( is_cut_suffix( s), "{s}") }
    for s in ["", "_1", "__", "1", "__a__", "__a_", "__a__b_", "__a b", "__a.b", "__a/b", "__a___b"] { assert!( !is_cut_suffix( s), "{s}") }
}

#[test]
fn test_cut_snapshot_file () {
    assert_eq!( cut_snapshot_file( "ds/event/img", "__2", 2).as_deref(), Some("ds/event/img__2"));
    assert_eq!( cut_snapshot_file( "ds/img", "__sr-x", 2), None); // super resolution tag is reserved
    assert_eq!( cut_snapshot_file( "ds/img", "2", 2), None);
    assert_eq!( cut_snapshot_file( "a/b/c/img", "__2", 2), None); // invalid snapshot
}

#[test]
fn test_cut_payload () {
    let p: SnapshotCutPayload = serde_json::from_str( r#"{"file":"ds/img","suffix":"__1","rect":{"x":10,"y":20,"width":30,"height":40},
        "rects":[{"x0":0.1,"y0":0.1,"x1":0.2,"y1":0.2}],"attributes":"a: 1"}"#).unwrap();
    assert_eq!( (p.rect.x, p.rect.y, p.rect.width, p.rect.height), (10, 20, 30, 40));
    assert_eq!( p.rects.unwrap().len(), 1);

    let p: SnapshotCutPayload = serde_json::from_str( r#"{"file":"ds/img","suffix":"__1","rect":{"x":0,"y":0,"width":1,"height":1}}"#).unwrap();
    assert!( p.rects.is_none() && p.attributes.is_none());
    assert!( serde_json::from_str::<SnapshotCutPayload>( r#"{"file":"ds/img","suffix":"__1","rect":{"x":-1,"y":0,"width":1,"height":1}}"#).is_err());
}
