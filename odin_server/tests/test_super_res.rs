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

//! tests of super resolution versions of snapshot images (`<path>/<filename>__sr-<model>.<ext>`)

use std::fs;
use odin_build::TestDir;
use odin_server::{
    SUPER_RES_TAG, is_snapshot_file, is_snapshot_file_with_ext, is_super_res_file_with_ext, list_snapshot_files,
    remove_super_res_files, snapshot_file, super_res_file
};

#[test]
fn test_super_res_names () {
    assert_eq!( super_res_file( "ds/ev/img", "x4"), format!("ds/ev/img{SUPER_RES_TAG}x4"));

    // super resolution versions are not snapshots
    assert!( snapshot_file( "ds", "img__sr-x4", 2).is_none());
    assert!( !is_snapshot_file( "ds/img__sr-x4", 2));
    assert!( !is_snapshot_file_with_ext( "ds/img__sr-x4.jpg", 2, &["jpg"]));

    assert!( is_super_res_file_with_ext( "ds/img__sr-x4.jpg", 2, &["jpg"]));
    assert!( is_super_res_file_with_ext( "ds/ev/img__sr-realesr-general-x4v3.png", 2, &["jpg", "png"]));
    assert!( !is_super_res_file_with_ext( "ds/img__sr-x4.png", 2, &["jpg"]));       // extension
    assert!( !is_super_res_file_with_ext( "ds/img.jpg", 2, &["jpg"]));              // no tag
    assert!( !is_super_res_file_with_ext( "img__sr-x4.jpg", 2, &["jpg"]));          // no dataset path
    assert!( !is_super_res_file_with_ext( "a/b/c/img__sr-x4.jpg", 2, &["jpg"]));    // too deep
    assert!( !is_super_res_file_with_ext( "ds/img__sr-.jpg", 2, &["jpg"]));         // no model
    assert!( !is_super_res_file_with_ext( "ds/img__sr-a__b.jpg", 2, &["jpg"]));     // invalid model name
    assert!( !is_super_res_file_with_ext( "ds/img__sr-x4.tmp.jpg", 2, &["jpg"]));   // temporary file
    assert!( !is_super_res_file_with_ext( "../img__sr-x4.jpg", 2, &["jpg"]));
}

#[tokio::test]
async fn test_remove_super_res_files () {
    let dir = TestDir::new("super_res_files");
    let ds = dir.join("ds");
    fs::create_dir_all( &ds).unwrap();
    for f in ["img.jpg", "img__sr-x4.jpg", "img__sr-x2.tmp.jpg", "img2.jpg", "img2__sr-x4.jpg"] { fs::write( ds.join( f), b"x").unwrap() }

    // only snapshot images are listed
    let files: Vec<String> = list_snapshot_files( dir.path(), 2, &["jpg"]).into_iter().map( |(f,_)| f).collect();
    assert_eq!( files, vec!["ds/img", "ds/img2"]);

    remove_super_res_files( dir.path(), "ds/img").await.unwrap();
    let mut left: Vec<String> = fs::read_dir( &ds).unwrap().flatten().map( |e| e.file_name().to_string_lossy().to_string()).collect();
    left.sort();
    assert_eq!( left, vec!["img.jpg", "img2.jpg", "img2__sr-x4.jpg"]);

    remove_super_res_files( dir.path(), "unknown/img").await.unwrap(); // no such path is not an error
}
