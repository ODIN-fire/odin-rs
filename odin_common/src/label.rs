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

//! image annotations (e.g. to collect training data for AI models). Annotations of an image are stored alongside the
//! image as `<img-basename>.txt` (label rectangles in YOLO format) and `<img-basename>.yaml` (free form attributes).
//! Label rectangles use relative image coordinates in `[0,1]` with the origin at the top left image corner, which is
//! also what clients use (see `LabeledImg` in `odin_server/assets/ui_windows.js`)

use std::path::{Path,PathBuf};
use serde::{Serialize,Deserialize};

pub const LABELS_EXT: &str = "txt";
pub const ATTRIBUTES_EXT: &str = "yaml";

/// max size of attribute text (bytes) we accept from clients
pub const MAX_ATTRIBUTES_LEN: usize = 64 * 1024;

/// the (labels,attributes) file paths of an image
pub fn annotation_paths (image_path: &Path)->(PathBuf,PathBuf) {
    (image_path.with_extension( LABELS_EXT), image_path.with_extension( ATTRIBUTES_EXT))
}

/// (has_labels, has_attributes) of an image
pub fn annotation_status (image_path: &Path)->(bool,bool) {
    let (labels, attrs) = annotation_paths( image_path);
    (labels.is_file(), attrs.is_file())
}

/// the change stamp of a file: its modification time in epoch millis, 0 if it does not exist. Stamps are used to
/// detect concurrent modifications (clients send the stamp of the version they edited)
pub fn file_stamp (path: &Path)->u64 {
    std::fs::metadata( path).and_then( |m| m.modified()).ok()
        .and_then( |t| t.duration_since( std::time::UNIX_EPOCH).ok())
        .map( |d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// the change stamp of the annotation of an image: the max [`file_stamp`] of its label and attribute files (0 if it
/// has no annotation files)
pub fn annotation_stamp (image_path: &Path)->u64 {
    let (labels, attrs) = annotation_paths( image_path);
    file_stamp( &labels).max( file_stamp( &attrs))
}

/// a label rectangle with relative image coordinates in `[0,1]` (origin is the top left corner) as used by clients
#[derive(Deserialize,Serialize,Debug,Clone,PartialEq)]
pub struct LabelRect {
    pub x0: f64, pub y0: f64, pub x1: f64, pub y1: f64,
    #[serde(default)] pub cls: u32, // class id
}

/// YOLO label file content: one `<class> <x-center> <y-center> <width> <height>` line (relative coordinates) per rectangle
pub fn yolo_labels (rects: &[LabelRect])->String {
    let mut s = String::with_capacity( rects.len() * 40);
    for r in rects {
        let (x0, x1) = (r.x0.min(r.x1).clamp(0.0,1.0), r.x0.max(r.x1).clamp(0.0,1.0));
        let (y0, y1) = (r.y0.min(r.y1).clamp(0.0,1.0), r.y0.max(r.y1).clamp(0.0,1.0));
        s.push_str( &format!("{} {:.6} {:.6} {:.6} {:.6}\n", r.cls, (x0+x1)/2.0, (y0+y1)/2.0, x1-x0, y1-y0));
    }
    s
}

/// parse YOLO label file content into label rectangles (ignoring invalid lines)
pub fn parse_yolo_labels (s: &str)->Vec<LabelRect> {
    s.lines().filter_map( |line| {
        let v: Vec<&str> = line.split_whitespace().collect();
        if v.len() < 5 { return None }
        let cls = v[0].parse::<u32>().ok()?;
        let n: Vec<f64> = v[1..5].iter().filter_map( |s| s.parse::<f64>().ok()).collect();
        if n.len() < 4 { return None }
        let (cx, cy, w, h) = (n[0], n[1], n[2], n[3]);
        Some( LabelRect { x0: cx - w/2.0, y0: cy - h/2.0, x1: cx + w/2.0, y1: cy + h/2.0, cls })
    }).collect()
}

/// store the annotation files of an image. `rects` and `attributes` are optional - if they are `None` the respective
/// file is not changed, if they are empty (or whitespace only for attributes) the file is removed.
/// Returns the new (has_labels, has_attributes) status of the image
pub async fn store_annotation (image_path: &Path, rects: Option<&[LabelRect]>, attributes: Option<&str>)->std::io::Result<(bool,bool)> {
    let (labels_path, attrs_path) = annotation_paths( image_path);

    if let Some(rects) = rects {
        write_or_remove( &labels_path, &yolo_labels( rects)).await?;
    }
    if let Some(attrs) = attributes {
        store_attributes( &attrs_path, attrs).await?;
    }
    Ok( (labels_path.is_file(), attrs_path.is_file()) )
}

/// store attribute text (YAML) in `path`, or remove `path` if `attributes` is empty or whitespace only. Returns true
/// if the file exists afterwards
pub async fn store_attributes (path: &Path, attributes: &str)->std::io::Result<bool> {
    if attributes.len() > MAX_ATTRIBUTES_LEN {
        return Err( std::io::Error::new( std::io::ErrorKind::InvalidInput, "attributes too long"))
    }
    let attrs = if attributes.trim().is_empty() { "" } else { attributes };
    write_or_remove( path, attrs).await?;
    Ok( path.is_file())
}

/// write `content` to `path` or remove `path` if `content` is empty
pub async fn write_or_remove (path: &Path, content: &str)->std::io::Result<()> {
    if content.is_empty() {
        if path.is_file() { tokio::fs::remove_file( path).await?; }
        Ok(())
    } else {
        tokio::fs::write( path, content).await
    }
}
