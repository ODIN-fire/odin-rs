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

//! extraction of camera state values from the text overlay of AlertCalifornia images. The overlay is a single line at
//! the bottom of each image, e.g. `axis-blackmtscc elev:2812' X:-54.88 Y:-1.78 Z:1.0 .ALERT OPS.. 2026/11/03 13:38:53.52`
//! with camera name, elevation \[ft\], pan (X, [-180,180] degrees), tilt (Y, degrees), zoom factor (Z) and local
//! (Pacific Time) image date. These values are exact for the respective image, whereas the AlertCalifornia camera data
//! (`all_cameras`) is updated separately and does not include PTZ values for all cameras

use std::path::Path;
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use chrono_tz::America::Los_Angeles;
use lazy_static::lazy_static;
use regex::Regex;
use odin_image::ocr::{OcrEngine, recognize_bottom_text_in_file};
use crate::errors::{OdinAlertCaError, Result, op_failed};

/// height of the image overlay text line (in pixels of 1920x1080 images)
pub const OVERLAY_HEIGHT: u32 = 30;

lazy_static! {
    // note that OCR occasionally misses spaces and reads decimal points as commas
    static ref OVERLAY_RE: Regex = Regex::new(
        r"([A-Za-z0-9][A-Za-z0-9_\-]*?)\s*elev:\s*(\d+(?:[.,]\d+)?)'?\s*X:\s*([-+]?\d+(?:[.,]\d+)?)\s*Y:\s*([-+]?\d+(?:[.,]\d+)?)\s*Z:\s*(\d+(?:[.,]\d+)?)"
    ).unwrap();

    // local (Pacific Time) date, e.g. "2026/11/03 13:38:53.52"
    static ref DATE_RE: Regex = Regex::new(
        r"(\d{4})/(\d{2})/(\d{2})\s*(\d{2}):(\d{2}):(\d{2})(?:\.(\d{1,9}))?"
    ).unwrap();
}

/// the common prefix of camera names that is not stored in `ImageOverlay::camera`
pub const CAMERA_PREFIX: &str = "axis-";

/// the camera state values of an image overlay
#[derive(Debug, Clone, PartialEq)]
pub struct ImageOverlay {
    pub camera: String,      // camera name without the common "axis-" prefix (e.g. "sodaridge1")
    pub date: DateTime<Utc>, // image date (overlay shows Pacific Time)
    pub elev_ft: f64,
    pub azimut: f64, // [0,360) degrees (converted from pan)
    pub tilt: f64,   // degrees (negative is downwards)
    pub zoom: f64,   // zoom factor
}

/// parse the overlay values from a (recognized) overlay text
pub fn parse_image_overlay (text: &str)->Option<ImageOverlay> {
    let caps = OVERLAY_RE.captures( text)?;
    let name = caps.get(1)?.as_str();
    let camera = name.strip_prefix( CAMERA_PREFIX).unwrap_or( name).to_string();
    let num = |i: usize| caps.get(i).and_then( |m| m.as_str().replace( ',', ".").parse::<f64>().ok());
    let elev_ft = num(2)?;
    let pan = num(3)?;
    let tilt = num(4)?;
    let zoom = num(5)?;

    if camera.is_empty() || pan.abs() > 360.0 || tilt.abs() > 90.0 { return None } // OCR artifact
    let azimut = if pan < 0.0 { pan + 360.0 } else { pan }; // avoid rounding errors for positive pan angles

    let date = parse_overlay_date( &text[caps.get(0)?.end()..])?;

    Some( ImageOverlay { camera, date, elev_ft, azimut, tilt, zoom })
}

/// parse the first local (Pacific Time) date "YYYY/mm/dd HH:MM:SS[.ff]" in `text`. OCR might miss the space between
/// date and time. Ambiguous local times (end of daylight saving time) are mapped to the earlier instant
pub fn parse_overlay_date (text: &str)->Option<DateTime<Utc>> {
    let caps = DATE_RE.captures( text)?;
    let num = |i: usize| caps.get(i).and_then( |m| m.as_str().parse::<u32>().ok());

    let nanos = match caps.get(7) {
        Some(m) => format!("{:0<9}", m.as_str()).parse::<u32>().ok()?, // ".24" -> 240_000_000
        None => 0
    };
    let dt = NaiveDate::from_ymd_opt( num(1)? as i32, num(2)?, num(3)?)?
        .and_hms_nano_opt( num(4)?, num(5)?, num(6)?, nanos)?;
    Los_Angeles.from_local_datetime( &dt).earliest().map( |d| d.with_timezone( &Utc))
}

/// recognize and parse the overlay text of the image file at `path`. This is blocking (CPU intensive)
pub fn read_image_overlay (engine: &OcrEngine, path: impl AsRef<Path>)->Result<ImageOverlay> {
    let mut texts = recognize_bottom_text_in_file( engine, path.as_ref(), OVERLAY_HEIGHT)
        .map_err( |e| op_failed!("overlay OCR failed: {}", e))?;
    texts.sort_by_key( |t| t.left); // OCR might split the line into several text boxes
    let line = texts.iter().map( |t| t.text.as_str()).collect::<Vec<_>>().join(" ");

    parse_image_overlay( &line).ok_or_else( || op_failed!("no camera values in overlay text '{}'", line))
}
