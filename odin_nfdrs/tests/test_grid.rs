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
use odin_nfdrs::grid::NfdrsRequest;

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
