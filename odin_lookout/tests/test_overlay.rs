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

//! tests for reading camera values from ALERTWest (AlertCalifornia) image overlays

use chrono::{TimeZone, Utc};
use odin_lookout::overlay::{canonical_image_name, overlay_camera_name, parse_canonical_image_name, parse_image_overlay, parse_overlay_date};

#[test]
fn test_parse_overlay () {
    // PST (UTC-8)
    let date = Utc.with_ymd_and_hms( 2026, 11, 3, 21, 38, 53).unwrap() + chrono::Duration::milliseconds(520);

    let ov = parse_image_overlay( "axis-blackmtscc elev:2812' X:-54.88 Y:-1.78 Z:1.0 .ALERT OPS.slyon.10-30T14:11 © ALERTCalifornia 2026/11/03 13:38:53.52").unwrap();
    assert_eq!( ov.camera, "blackmtscc");
    assert_eq!( ov.date, date);
    assert!( (ov.azimut - 305.12).abs() < 1e-9);
    assert_eq!( (ov.elev_ft, ov.tilt, ov.zoom), (2812.0, -1.78, 1.0));

    // OCR occasionally misses spaces
    let ov = parse_image_overlay( "axis-blackmtsccelev:2812'X:-54.88Y:-1.78Z:1.0.ALERT OPS.slyon.10-30T14:11©ALERTCalifornia2026/11/0313:38:53.52").unwrap();
    assert_eq!( ov.camera, "blackmtscc");
    assert_eq!( ov.date, date);
    assert!( (ov.azimut - 305.12).abs() < 1e-9);

    // OCR occasionally reads decimal points as commas
    let ov = parse_image_overlay( "axis-antelopeyreka2 elev:5853'X:+108,68 Y:-8.55 Z:1.0.ALERT OPS.ipalmer,03-24T11:40 ©ALERTCalifornia2026/03/26 08:23:59.64").unwrap();
    assert_eq!( (ov.camera.as_str(), ov.azimut, ov.tilt), ("antelopeyreka2", 108.68, -8.55));

    // positive pan, explicit plus sign, no "axis-" prefix, PDT (UTC-7)
    let ov = parse_image_overlay( "sodaridge1 elev:2316' X:179.40 Y:+2.5 Z:12.0 .ALERT 2026/07/10 12:25:06").unwrap();
    assert_eq!( ov.camera, "sodaridge1");
    assert_eq!( ov.date, Utc.with_ymd_and_hms( 2026, 7, 10, 19, 25, 6).unwrap());
    assert_eq!( (ov.azimut, ov.tilt, ov.zoom), (179.4, 2.5, 12.0));

    assert!( parse_image_overlay( "ALERTCalifornia 2026/11/03 13:38:53.52").is_none());
    assert!( parse_image_overlay( "axis-blackmtscc elev:2812' X:-54.88 Y:-1.78 Z:1.0 .ALERT").is_none()); // no date

    // ambiguous local time at end of daylight saving time maps to the earlier (PDT) instant
    assert_eq!( parse_overlay_date( "2026/11/01 01:30:00.00"), Some( Utc.with_ymd_and_hms( 2026, 11, 1, 8, 30, 0).unwrap()));
}

#[cfg(feature="ocr")]
#[test]
fn test_ocr_overlay () {
    use odin_lookout::overlay::read_image_overlay;
    use odin_image::ocr::{create_default_ocr_engine, default_ocr_model_dir};

    // needs the OCR models (which are not part of the repository)
    if !default_ocr_model_dir().is_dir() {
        eprintln!("skipping OCR test - no models in {:?}", default_ocr_model_dir());
        return;
    }

    let engine = create_default_ocr_engine().unwrap();
    let t0 = std::time::Instant::now();
    let ov = read_image_overlay( &engine, "tests/data/blackmtscc-overlay.png").unwrap(); // bottom line of a 1920x1080 image
    println!("{ov:?} in {:?}", t0.elapsed());

    assert_eq!( ov.camera, "blackmtscc");
    assert_eq!( ov.elev_ft, 2812.0);
    assert!( (ov.azimut - 305.12).abs() < 1e-9);
    assert_eq!( ov.tilt, -1.78);
    assert_eq!( ov.zoom, 1.0);
}

#[test]
fn test_canonical_name () {
    assert_eq!( overlay_camera_name( "Axis-MtChaul"), "mtchaul");
    assert_eq!( overlay_camera_name( "Briones Tabletop"), "brionestabletop");

    let date = Utc.with_ymd_and_hms( 2026, 11, 3, 21, 38, 53).unwrap(); // 13:38:53 PST
    assert_eq!( canonical_image_name( "blackmtscc", &date, 12.6, 359.6), "blackmtscc__2026-11-03-133853__13x__0deg");
    assert_eq!( parse_canonical_image_name( "blackmtscc__2026-11-03-133853__13x__0deg"), Some( ("blackmtscc".to_string(), date, 13.0, 0.0)));
    assert!( parse_canonical_image_name( "blackmtscc__2026-11-03_133853__13__0").is_none()); // old format
}
