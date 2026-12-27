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

use chrono::{TimeZone, Utc};
use odin_common::{BoundingBox, fname::FilenameParser};
use odin_nfdrs::grid::{NfdrsField, NfdrsRequest, get_color_anchors, interpolate_rgba};

#[test]
fn test_request_id () {
    let bbox = BoundingBox::new( -122.302, 37.227, -122.093, 37.368);
    let date = Utc.with_ymd_and_hms( 2026, 10, 15, 20, 0, 0).unwrap();

    let id = NfdrsRequest::get_id( "bbox/Big Sur: north_side", &bbox, &date, 6, 3000.0);
    assert_eq!( id, "bbox-Big_Sur-_north_side__2026-10-15-2000z__-122.302_37.227_-122.093_37.368__3000m__6h");

    let p = FilenameParser::new_stem( &id);
    assert_eq!( p.hmz_dtg(1).unwrap(), date);
    assert_eq!( p.bbox(2).unwrap(), bbox);
    assert_eq!( p.float_unit(3, "m").unwrap(), 3000.0);
    assert_eq!( p.hours_duration(4).unwrap().as_secs(), 6*3600);

    assert!( NfdrsRequest::get_id( "  //  ", &bbox, &date, 6, 3000.0).starts_with( "area__"));
    assert!( NfdrsRequest::get_id( " () ", &bbox, &date, 6, 3000.0).starts_with( "area__"));
    assert!( NfdrsRequest::get_id( "Chimney Fire 2026.10", &bbox, &date, 6, 3000.0).starts_with( "Chimney_Fire_2026.10__"));
}

#[test]
fn test_color_interpolation () {
    let field = NfdrsField::Erc; // thresholds 10,20,..70
    let anchors = get_color_anchors( field);
    let cmap = field.color_map();
    assert_eq!( anchors.len(), cmap.len());
    assert_eq!( anchors[0].0, 5.0);
    assert_eq!( anchors[1].0, 15.0);
    assert_eq!( anchors[7].0, 75.0);

    // class centers have exact class colors, values beyond first/last anchors are clamped
    for (i,(v,_)) in anchors.iter().enumerate() {
        assert_eq!( interpolate_rgba( *v, &anchors), cmap[i].rgba);
    }
    assert_eq!( interpolate_rgba( -100.0, &anchors), cmap[0].rgba);
    assert_eq!( interpolate_rgba( 1000.0, &anchors), cmap[7].rgba);

    // threshold value is the midpoint between the two adjacent class colors
    let c = interpolate_rgba( 10.0, &anchors);
    let (c0, c1) = (cmap[0].rgba, cmap[1].rgba);
    for shift in [24u32, 16, 8, 0] {
        let (a, b, m) = ((c0 >> shift) & 0xff, (c1 >> shift) & 0xff, (c >> shift) & 0xff);
        assert!( m.abs_diff( (a + b + 1) / 2) <= 1, "channel {shift}: {a} {b} -> {m}");
    }
}
