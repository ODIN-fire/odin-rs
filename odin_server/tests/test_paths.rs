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
use odin_server::{list_subdirs, get_paths_response};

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
