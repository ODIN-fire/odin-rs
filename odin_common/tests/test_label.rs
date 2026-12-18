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

use std::path::Path;
use odin_common::{fs::{is_canonical_rel_path, sanitize_filename}, label::{annotation_paths, annotation_status, parse_yolo_labels, store_annotation, yolo_labels, LabelRect}};

#[test]
fn test_sanitize_filename () {
    assert_eq!( sanitize_filename( "alert_west"), "alert_west");
    assert_eq!( sanitize_filename( "a/b c"), "a_b_c");
    assert_eq!( sanitize_filename( "../x.jpg"), ".._x.jpg");
}

#[test]
fn test_canonical_rel_path () {
    assert!( is_canonical_rel_path( "early_incident/2026-11-09__Nimshew__fire", 2));
    assert!( is_canonical_rel_path( "sawmilllookout__2026-11-10_132203__7__346", 1));
    assert!( !is_canonical_rel_path( "a/b/c", 2)); // too deep
    for invalid in ["", "/a", "a/", "a//b", "a b", "a.jpg", "..", "._x", "a\\b", "<event>", "ä"] {
        assert!( !is_canonical_rel_path( invalid, 2), "accepted {invalid:?}");
    }
}

#[test]
fn test_annotation_paths () {
    let (labels, attrs) = annotation_paths( Path::new("cache/alert_west/mtchaul__2026-12-09_135048__1__293.jpg"));
    assert_eq!( labels.to_str().unwrap(), "cache/alert_west/mtchaul__2026-12-09_135048__1__293.txt");
    assert_eq!( attrs.to_str().unwrap(), "cache/alert_west/mtchaul__2026-12-09_135048__1__293.yaml");
}

#[test]
fn test_yolo_labels () {
    let rects = vec![
        LabelRect { x0: 0.1, y0: 0.2, x1: 0.3, y1: 0.6, cls: 0 },
        LabelRect { x0: 0.9, y0: 0.8, x1: 0.5, y1: 0.4, cls: 2 }, // unordered corners
    ];
    let s = yolo_labels( &rects);
    println!("{s}");
    assert_eq!( s, "0 0.200000 0.400000 0.200000 0.400000\n2 0.700000 0.600000 0.400000 0.400000\n");

    let parsed = parse_yolo_labels( &format!("{s}invalid line\n"));
    assert_eq!( parsed.len(), 2);
    for (p, r) in parsed.iter().zip( [(0.1,0.2,0.3,0.6,0), (0.5,0.4,0.9,0.8,2)]) {
        assert!( (p.x0 - r.0).abs() < 1e-6 && (p.y0 - r.1).abs() < 1e-6 && (p.x1 - r.2).abs() < 1e-6 && (p.y1 - r.3).abs() < 1e-6);
        assert_eq!( p.cls, r.4);
    }
}

#[tokio::test]
async fn test_store_annotation () {
    let dir = std::env::temp_dir().join( format!("odin_test_label_{}", std::process::id()));
    std::fs::create_dir_all( &dir).unwrap();
    let img = dir.join( "img.jpg");
    std::fs::write( &img, b"not really a jpeg").unwrap();

    let rects = vec![ LabelRect { x0: 0.1, y0: 0.2, x1: 0.3, y1: 0.6, cls: 1 } ];
    assert_eq!( store_annotation( &img, Some(&rects), Some("event: test\n")).await.unwrap(), (true,true));
    assert_eq!( annotation_status( &img), (true,true));
    assert_eq!( std::fs::read_to_string( dir.join("img.yaml")).unwrap(), "event: test\n");

    // None leaves files untouched, empty removes them
    assert_eq!( store_annotation( &img, None, Some("  \n")).await.unwrap(), (true,false));
    assert_eq!( store_annotation( &img, Some(&[]), None).await.unwrap(), (false,false));

    let too_long = "x".repeat( odin_common::label::MAX_ATTRIBUTES_LEN + 1);
    assert!( store_annotation( &img, None, Some(&too_long)).await.is_err());

    std::fs::remove_dir_all( &dir).unwrap();
}
