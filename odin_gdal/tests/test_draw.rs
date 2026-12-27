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

//! tests for drawing geometric primitives into rasters

use odin_common::{angle::{Latitude, Longitude}, geo::{GeoCircle, GeoLine, GeoPoint, GeoPolygon, GeoRect, lat_degrees_per_meter, lon_degrees_per_meter}};
use odin_gdal::{Crs, GeoGrid, Raster, draw::*};

const NX: usize = 200;
const NY: usize = 200;

/// 200x200 grid covering lon [-122,-121], lat [37,38] (0.005 deg pixels)
fn geo_grid ()->GeoGrid { GeoGrid::north_up( -122.0, 38.0, 0.005, 0.005, NX, NY, Crs::Epsg(4326)) }

fn geo_ds ()->Raster<u8> { Raster::filled( geo_grid(), 1, 0, None) }

/// 200x200 UTM zone 10N raster with 100m pixels (20x20km)
fn utm_ds ()->Raster<u8> {
    Raster::filled( GeoGrid::north_up( 585000.0, 4125000.0, 100.0, 100.0, NX, NY, Crs::Epsg(32610)), 1, 0, None)
}

fn count (ds: &Raster<u8>, value: u8)->usize {
    ds.bands[0].iter().filter( |v| **v == value).count()
}

#[test]
fn test_geo_primitives () {
    let mut ds = geo_ds();
    draw_geo_point( &mut ds, &GeoPoint::from_lon_lat_degrees( -121.5, 37.5), 1.0).unwrap();
    assert_eq!( count(&ds,1), 1);

    let mut ds = geo_ds(); // horizontal line across 100 pixels
    draw_geo_line( &mut ds, &GeoLine::from_geo_points( GeoPoint::from_lon_lat_degrees( -121.9, 37.5), GeoPoint::from_lon_lat_degrees( -121.4, 37.5)), 1.0).unwrap();
    let n = count(&ds,1);
    println!("line pixels: {n}");
    assert!( n >= 100 && n <= 101);

    let mut ds = geo_ds(); // 0.5 x 0.5 deg rect = 100x100 pixels
    let rect = GeoRect::from_wsen_degrees( -121.75, 37.25, -121.25, 37.75);
    fill_geo_rect( &mut ds, &rect, 1.0).unwrap();
    let n = count(&ds,1);
    println!("filled rect pixels: {n}");
    assert_eq!( n, 100*100);

    let mut ds = geo_ds(); // outline of same rect
    draw_geo_rect( &mut ds, &rect, 1.0).unwrap();
    let n = count(&ds,1);
    println!("rect outline pixels: {n}");
    assert!( n >= 396 && n <= 404);

    let mut ds = geo_ds(); // polygon with hole
    let ext = vec![ GeoPoint::from_lon_lat_degrees(-121.9,37.1), GeoPoint::from_lon_lat_degrees(-121.1,37.1), GeoPoint::from_lon_lat_degrees(-121.1,37.9), GeoPoint::from_lon_lat_degrees(-121.9,37.9) ];
    let hole = vec![ GeoPoint::from_lon_lat_degrees(-121.6,37.4), GeoPoint::from_lon_lat_degrees(-121.4,37.4), GeoPoint::from_lon_lat_degrees(-121.4,37.6), GeoPoint::from_lon_lat_degrees(-121.6,37.6) ];
    let polygon = GeoPolygon::from_geo_points( ext, vec![hole]);
    fill_geo_polygon( &mut ds, &polygon, 1.0).unwrap();
    let n = count(&ds,1);
    println!("filled polygon pixels: {n}");
    assert_eq!( n, 160*160 - 40*40);

    draw_geo_polygon( &mut ds, &polygon, 2.0).unwrap(); // outlines over the fill
    let n2 = count(&ds,2);
    println!("polygon outline pixels: {n2}");
    assert!( n2 > 4*160 && n2 < 4*160 + 4*40 + 16);

    let mut ds = geo_ds();
    let circle = GeoCircle::new( Longitude::from_degrees(-121.5), Latitude::from_degrees(37.5), uom::si::f64::Length::new::<uom::si::length::kilometer>(20.0));
    draw_geo_circle( &mut ds, &circle, 1.0).unwrap();
    let n = count(&ds,1);
    println!("circle outline pixels: {n}");
    assert!( n > 0);
}

#[test]
fn test_utm_primitives () {
    // 5x5km rect (around 37.2N, -121.9E) should roughly cover 50x50 pixels of 100m
    let mut ds = utm_ds();
    let lon_d = 5000.0 * lon_degrees_per_meter( Latitude::from_degrees(37.2));
    let lat_d = 5000.0 * lat_degrees_per_meter( Latitude::from_degrees(37.2));
    let rect = GeoRect::from_wsen_degrees( -121.9, 37.2, -121.9 + lon_d, 37.2 + lat_d);
    fill_geo_rect( &mut ds, &rect, 1.0).unwrap();
    let n = count(&ds,1);
    println!("filled UTM rect pixels: {n} (expected ~2500)");
    assert!( (n as f64 - 2500.0).abs() < 100.0);

    // circle with 3km radius ~ 2827 pixels
    let mut ds = utm_ds();
    let circle = GeoCircle::new( Longitude::from_degrees(-121.85), Latitude::from_degrees(37.2), uom::si::f64::Length::new::<uom::si::length::meter>(3000.0));
    fill_geo_circle( &mut ds, &circle, 1.0).unwrap();
    let n = count(&ds,1);
    println!("filled UTM circle pixels: {n} (expected ~2827)");
    assert!( (n as f64 - 2827.0).abs() < 100.0);
}

#[test]
fn test_band_values () {
    let mut ds: Raster<u8> = Raster::filled( geo_grid(), 4, 0, None);

    // fill 100x100 pixel rect with RGBA (255,128,0,255)
    let rect = GeoRect::from_wsen_degrees( -121.75, 37.25, -121.25, 37.75);
    let rgba = [(1,255.0), (2,128.0), (3,0.0), (4,255.0)];
    fill_geo_rect_bands( &mut ds, &rect, &rgba).unwrap();

    for (band, value) in rgba {
        let n = ds.bands[band-1].iter().filter( |v| **v == value as u8).count();
        println!("band {band} pixels with value {value}: {n}");
        if value > 0.0 { assert_eq!( n, 100*100); }
    }

    // only set band 2 (others unchanged)
    draw_geo_point_bands( &mut ds, &GeoPoint::from_lon_lat_degrees( -121.9, 37.9), &[(2, 42.0)]).unwrap();
    assert_eq!( ds.bands[1].iter().filter( |v| **v == 42).count(), 1);
    assert_eq!( ds.bands[0].iter().filter( |v| **v == 255).count(), 100*100);

    // invalid band numbers are reported as errors
    assert!( draw_geo_point_bands( &mut ds, &GeoPoint::from_lon_lat_degrees( -121.9, 37.9), &[(5, 1.0)]).is_err());
}
