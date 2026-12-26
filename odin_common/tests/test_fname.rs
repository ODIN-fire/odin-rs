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

use std::time::Duration;
use chrono::{NaiveDate, TimeZone, Timelike, Utc};
use chrono_tz::America::Los_Angeles;
use uom::si::{f64::Length, length::meter};
use odin_common::{BoundingBox, datetime::EpochMillis, fname::*, geo::{GeoPoint, GeoRect}, utm::{UtmRect, UtmZone}};

#[test]
fn test_sanitize () {
    let s = |s: &str| FilenameBuilder::new().push_str( s).finish_stem();

    assert_eq!( s("fw21"), "fw21");
    assert_eq!( s("snake_case-1.5"), "snake_case-1.5");
    assert_eq!( s("Mt. Diablo (east)"), "Mt._Diablo_east");
    assert_eq!( s("a/b\\c:d"), "a-b-c-d");
    assert_eq!( s("a, b;c"), "a_b_c");
    assert_eq!( s("_a__b_"), "a_b");
    assert_eq!( s(" .hidden "), "hidden");
    assert_eq!( s("x*y"), "x-y");
    assert_eq!( s("Zürich"), "Z-rich");
    assert_eq!( s("()"), EMPTY_GROUP);
    assert_eq!( s(""), EMPTY_GROUP);

    assert!( is_valid_group( "a_b-c.d"));
    assert!( !is_valid_group( "a__b"));
    assert!( !is_valid_group( "_a"));
    assert!( !is_valid_group( "a_"));
    assert!( !is_valid_group( "a b"));
    assert!( !is_valid_group( ""));

    // sanitized groups never break group separation
    let fname = FilenameBuilder::new().push_str( "a__").push_str( "__b").push_str( "c").finish( "txt");
    assert_eq!( fname, "a__b__c.txt");
    assert_eq!( FilenameParser::try_new( &fname).unwrap().len(), 3);
}

#[test]
fn test_strings_and_numbers () {
    let fname = FilenameBuilder::new()
        .push_str( "fw21")
        .push_list( &["ca-dem", "srtm 30", ""])
        .push_tagged( "seq", "12")
        .push_float( 3.14159, 2)
        .push_float( -0.0001, 2)
        .push_float_unit( 3.5, 1, "x")
        .push_int( -42)
        .push_uint_padded( 7, 4)
        .push_length( Length::new::<meter>( 30.0), 0)
        .push_dims( 640, 480)
        .push_res( 0.0001, 0.0002, 4)
        .finish( "json");
    assert_eq!( fname, "fw21__ca_dem-srtm_30__seq_12__3.14__0.00__3.5x__-42__0007__30m__640x480__0.0001_0.0002.json");

    let p = FilenameParser::try_new( &fname).unwrap();
    assert_eq!( p.ext(), "json");
    assert_eq!( p.len(), 11);
    assert_eq!( p.str(0).unwrap(), "fw21");
    assert_eq!( p.list(1).unwrap(), vec!["ca_dem", "srtm_30"]);
    assert_eq!( p.tagged(2, "seq").unwrap(), "12");
    assert!( p.tagged(2, "foo").is_err());
    assert_eq!( p.float(3).unwrap(), 3.14);
    assert_eq!( p.float(4).unwrap(), 0.0);
    assert_eq!( p.float_unit(5, "x").unwrap(), 3.5);
    assert!( p.float_unit(5, "m").is_err());
    assert_eq!( p.int(6).unwrap(), -42);
    assert_eq!( p.uint(7).unwrap(), 7);
    assert_eq!( p.length(8).unwrap().get::<meter>(), 30.0);
    assert_eq!( p.dims(9).unwrap(), (640,480));
    assert_eq!( p.res(10).unwrap(), (0.0001,0.0002));

    assert!( p.float(0).is_err()); // wrong type
    assert!( p.str(11).is_err()); // no such group
    assert!( p.get(11).is_none());
}

#[test]
fn test_dates () {
    let d = Utc.with_ymd_and_hms( 2026, 12, 20, 20, 5, 7).unwrap().with_nanosecond( 123_000_000).unwrap();
    let local = d.with_timezone( &Los_Angeles);

    let fname = FilenameBuilder::new()
        .push_date( &d)
        .push_hm_dtg( &d.naive_utc())
        .push_hms_dtg( &d.naive_utc())
        .push_hmsf_dtg( &d.naive_utc())
        .push_local_hm_dtg( &local)
        .push_local_hms_dtg( &local)
        .push_hmz_dtg( &d)
        .push_hmsz_dtg( &d)
        .push_hmsfz_dtg( &d)
        .push_hmsz_epoch_millis( EpochMillis::new( d.timestamp_millis()))
        .finish( "csv");
    assert_eq!( fname, "2026-12-20__2026-12-20-2005__2026-12-20-200507__2026-12-20-200507123__2026-12-20-1205__2026-12-20-120507__\
                        2026-12-20-2005z__2026-12-20-200507z__2026-12-20-200507123z__2026-12-20-200507z.csv");

    let p = FilenameParser::try_new( &fname).unwrap();
    let hm = Utc.with_ymd_and_hms( 2026, 12, 20, 20, 5, 0).unwrap();
    let hms = Utc.with_ymd_and_hms( 2026, 12, 20, 20, 5, 7).unwrap();

    assert_eq!( p.date(0).unwrap(), NaiveDate::from_ymd_opt( 2026, 12, 20).unwrap());
    assert_eq!( p.utc_date(0).unwrap(), Utc.with_ymd_and_hms( 2026, 12, 20, 0, 0, 0).unwrap());
    assert_eq!( p.hm_dtg(1).unwrap(), hm.naive_utc());
    assert_eq!( p.hms_dtg(2).unwrap(), hms.naive_utc());
    assert_eq!( p.hmsf_dtg(3).unwrap(), d.naive_utc());
    assert_eq!( p.local_hm_dtg(4, &Los_Angeles).unwrap(), hm);
    assert_eq!( p.local_hms_dtg(5, &Los_Angeles).unwrap(), hms);
    assert_eq!( p.hmz_dtg(6).unwrap(), hm);
    assert_eq!( p.hmsz_dtg(7).unwrap(), hms);
    assert_eq!( p.hmsfz_dtg(8).unwrap(), d);
    assert_eq!( p.hmsz_dtg(9).unwrap(), hms);

    // resolution and time zone have to match
    assert!( p.hmz_dtg(1).is_err());  // no 'z'
    assert!( p.hm_dtg(6).is_err());   // 'z'
    assert!( p.hmz_dtg(7).is_err());  // seconds
    assert!( p.hmsz_dtg(6).is_err()); // no seconds
    assert!( p.date(1).is_err());
}

#[test]
fn test_durations () {
    let fname = FilenameBuilder::new()
        .push_secs_duration( Duration::from_secs( 90))
        .push_mins_duration( Duration::from_secs( 90*60))
        .push_hours_duration( Duration::from_secs( 6*3600))
        .push_days_duration( Duration::from_secs( 3*24*3600))
        .push_duration( Duration::from_secs( 90*60))
        .push_duration( Duration::from_secs( 2*3600))
        .push_duration( Duration::from_secs( 2*24*3600))
        .push_duration( Duration::from_secs( 25))
        .push_duration( Duration::from_millis( 1500))
        .push_duration( Duration::ZERO)
        .finish( "tif");
    assert_eq!( fname, "90s__90min__6h__3d__90min__2h__2d__25s__1500ms__0s.tif");

    let p = FilenameParser::try_new( &fname).unwrap();
    assert_eq!( p.secs_duration(0).unwrap(), Duration::from_secs( 90));
    assert_eq!( p.mins_duration(1).unwrap(), Duration::from_secs( 90*60));
    assert_eq!( p.hours_duration(2).unwrap(), Duration::from_secs( 6*3600));
    assert_eq!( p.days_duration(3).unwrap(), Duration::from_secs( 3*24*3600));
    assert_eq!( p.duration(4).unwrap(), Duration::from_secs( 90*60));
    assert_eq!( p.duration(5).unwrap(), Duration::from_secs( 2*3600));
    assert_eq!( p.duration(6).unwrap(), Duration::from_secs( 2*24*3600));
    assert_eq!( p.duration(7).unwrap(), Duration::from_secs( 25));
    assert_eq!( p.duration(8).unwrap(), Duration::from_millis( 1500));
    assert_eq!( p.duration(9).unwrap(), Duration::ZERO);

    assert!( p.secs_duration(1).is_err()); // "90min" is not seconds
    assert!( p.mins_duration(0).is_err());
    assert!( p.hours_duration(3).is_err());
}

#[test]
fn test_spatial () {
    let rect = GeoRect::from_wsen_degrees( -122.5, 37.25, -121.75, 38.0);
    let bbox = BoundingBox { west: 550000.0, south: 4180000.0, east: 560000.0, north: 4190000.0 };
    let pos = GeoPoint::from_lon_lat_degrees( -122.123, 37.456);
    let zone = UtmZone { zone: 10, band: 'S' };
    let utm_rect = UtmRect::from_wsen_meters( 550000.0, 4180000.0, 560000.0, 4190000.0, zone);

    let fname = FilenameBuilder::new()
        .push_geo_rect( &rect, 2)
        .push_bbox( &bbox, 0)
        .push_geo_point( &pos, 3)
        .push_epsg( 4326)
        .push_utm_zone( &zone)
        .push_utm_rect( &utm_rect, 0)
        .finish( "geojson.gz");
    assert_eq!( fname, "-122.50_37.25_-121.75_38.00__550000_4180000_560000_4190000__-122.123_37.456__epsg_4326__utm_10S__\
                        utm_10S_550000_4180000_560000_4190000.geojson.gz");

    let p = FilenameParser::try_new_with_ext( &fname, "geojson.gz").unwrap();
    assert_eq!( p.ext(), "geojson.gz");
    assert_eq!( p.len(), 6);

    let r = p.geo_rect(0).unwrap();
    assert_eq!( (r.west().degrees(), r.south().degrees(), r.east().degrees(), r.north().degrees()), (-122.5, 37.25, -121.75, 38.0));
    assert_eq!( p.bbox(1).unwrap(), bbox);
    let gp = p.geo_point(2).unwrap();
    assert_eq!( (gp.longitude_degrees(), gp.latitude_degrees()), (-122.123, 37.456));
    assert_eq!( p.epsg(3).unwrap(), 4326);
    assert_eq!( p.utm_zone(4).unwrap(), zone);
    let ur = p.utm_rect(5).unwrap();
    assert_eq!( (ur.bbox, ur.utm_zone), (bbox, zone));

    assert!( p.geo_point(0).is_err()); // too many elements
    assert!( p.epsg(4).is_err());
    assert!( p.utm_zone(3).is_err());

    // single part extension parse splits at last '.'
    let p = FilenameParser::try_new( &fname).unwrap();
    assert_eq!( p.ext(), "gz");

    // range checks
    let p = FilenameParser::try_new( "-122.5_37.25_190.0_38.0__0_95__epsg_99999__utm_61S.json").unwrap();
    assert!( p.geo_rect(0).is_err()); // east
    assert!( p.geo_point(1).is_err()); // lat
    assert!( p.epsg(2).is_err());
    assert!( p.utm_zone(3).is_err());
}

#[test]
fn test_hash_and_stems () {
    let params = ("bref", 42u32, "KMUX");
    let stem = FilenameBuilder::new().push_str( "wms").push_hash( &params).finish_stem();
    assert_eq!( stem.len(), "wms__".len() + 16);

    let p = FilenameParser::new_stem( &stem);
    assert_eq!( p.ext(), "");
    assert_eq!( p.str(0).unwrap(), "wms");
    assert_eq!( p.hash(1).unwrap(), fname_hash( &params));
    assert_ne!( fname_hash( &params), fname_hash( &("bref", 43u32, "KMUX")));

    assert!( FilenameParser::try_new( "no_extension").is_err());
    assert!( FilenameParser::try_new_with_ext( "foo.tif", "geojson.gz").is_err());
}
