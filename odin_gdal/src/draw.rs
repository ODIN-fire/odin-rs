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

//! functions to draw (rasterize) 2D geometric primitives from [odin_common::geo] into [Raster] values.
//!
//! Primitives are given in geographic (lon/lat degree) coordinates. They are converted into OGR geometries, transformed
//! into the CRS of the target raster grid (grids without CRS are assumed to use lon/lat coordinates)
//! and then burned into all bands of the raster with the provided pixel value, using GDAL's rasterizer
//! (`GDALRasterizeGeometries`). This means the geo transform of the grid determines where primitives are drawn, and
//! parts outside of the grid bounds are clipped.
//!
//! Lines and outlines (`draw_..` functions) set the pixels selected by Bresenham's algorithm, filled shapes
//! (`fill_..` functions) set all pixels whose center is inside of the shape.
//!
//! Note that straight lines in lon/lat coordinates become curves in projected SRS (e.g. UTM) - we densify geometries
//! before transforming them to account for that

use std::fmt::Write;
use gdal::{
    vector::Geometry,
    spatial_ref::{AxisMappingStrategy, CoordTransform, SpatialRef},
    raster::{rasterize, RasterizeOptions}
};
use odin_common::geo::{GeoCircle, GeoEllipse, GeoLine, GeoLineString, GeoPoint, GeoPolygon, GeoRect, lat_degrees_per_meter, lon_degrees_per_meter};
use crate::{GeoGrid, Pixel, Raster, errors::{Result, misc_error}};

/// max segment length in degrees for geometries that are transformed into a projected SRS (~100m)
const MAX_SEGMENT_DEG: f64 = 0.001;

/// number of vertices we use to approximate circles
const N_CIRCLE_VERTICES: usize = 72;

// each primitive has two variants:
//  - `draw_../fill_..(ds, primitive, value)` sets the pixels in all bands of `ds` to `value`
//  - `draw_.._bands/fill_.._bands(ds, primitive, band_values)` sets the pixels of each band in `band_values` (list of
//    (1-based band number, pixel value) tuples) to the respective value, e.g. to draw with RGBA colors

//--- points and lines

/// set the pixel that contains `p`
pub fn draw_geo_point<T: Pixel> (ds: &mut Raster<T>, p: &GeoPoint, value: f64)->Result<()> {
    draw_geo_point_bands( ds, p, &all_bands( ds, value))
}

pub fn draw_geo_point_bands<T: Pixel> (ds: &mut Raster<T>, p: &GeoPoint, band_values: &[(usize,f64)])->Result<()> {
    draw_wkt( ds, &point_wkt(p), band_values)
}

pub fn draw_geo_line<T: Pixel> (ds: &mut Raster<T>, line: &GeoLine, value: f64)->Result<()> {
    draw_geo_line_bands( ds, line, &all_bands( ds, value))
}

pub fn draw_geo_line_bands<T: Pixel> (ds: &mut Raster<T>, line: &GeoLine, band_values: &[(usize,f64)])->Result<()> {
    draw_wkt( ds, &line_string_wkt( "LINESTRING", &[line.start(), line.end()]), band_values)
}

pub fn draw_geo_line_string<T: Pixel> (ds: &mut Raster<T>, line_string: &GeoLineString, value: f64)->Result<()> {
    draw_geo_line_string_bands( ds, line_string, &all_bands( ds, value))
}

pub fn draw_geo_line_string_bands<T: Pixel> (ds: &mut Raster<T>, line_string: &GeoLineString, band_values: &[(usize,f64)])->Result<()> {
    let ps = line_string.as_geo_points();
    if ps.len() < 2 { return Err( misc_error("line string needs at least 2 points".into())) }
    draw_wkt( ds, &line_string_wkt( "LINESTRING", &ps), band_values)
}

//--- rectangles

/// draw the outline of `rect`
pub fn draw_geo_rect<T: Pixel> (ds: &mut Raster<T>, rect: &GeoRect, value: f64)->Result<()> {
    draw_geo_rect_bands( ds, rect, &all_bands( ds, value))
}

pub fn draw_geo_rect_bands<T: Pixel> (ds: &mut Raster<T>, rect: &GeoRect, band_values: &[(usize,f64)])->Result<()> {
    draw_wkt( ds, &line_string_wkt( "LINESTRING", &rect_ring(rect)), band_values)
}

/// fill `rect`
pub fn fill_geo_rect<T: Pixel> (ds: &mut Raster<T>, rect: &GeoRect, value: f64)->Result<()> {
    fill_geo_rect_bands( ds, rect, &all_bands( ds, value))
}

pub fn fill_geo_rect_bands<T: Pixel> (ds: &mut Raster<T>, rect: &GeoRect, band_values: &[(usize,f64)])->Result<()> {
    draw_wkt( ds, &polygon_wkt( &rect_ring(rect), &[]), band_values)
}

//--- polygons

/// draw the exterior and interior rings of `polygon`
pub fn draw_geo_polygon<T: Pixel> (ds: &mut Raster<T>, polygon: &GeoPolygon, value: f64)->Result<()> {
    draw_geo_polygon_bands( ds, polygon, &all_bands( ds, value))
}

pub fn draw_geo_polygon_bands<T: Pixel> (ds: &mut Raster<T>, polygon: &GeoPolygon, band_values: &[(usize,f64)])->Result<()> {
    let mut wkt = String::from("MULTILINESTRING (");
    push_ring( &mut wkt, &closed( polygon.as_exterior_geo_points()));
    for ring in polygon.as_interior_geo_points() {
        wkt.push(',');
        push_ring( &mut wkt, &closed(ring));
    }
    wkt.push(')');
    draw_wkt( ds, &wkt, band_values)
}

/// fill `polygon` (pixels inside of interior rings are not set)
pub fn fill_geo_polygon<T: Pixel> (ds: &mut Raster<T>, polygon: &GeoPolygon, value: f64)->Result<()> {
    fill_geo_polygon_bands( ds, polygon, &all_bands( ds, value))
}

pub fn fill_geo_polygon_bands<T: Pixel> (ds: &mut Raster<T>, polygon: &GeoPolygon, band_values: &[(usize,f64)])->Result<()> {
    let interiors: Vec<Vec<GeoPoint>> = polygon.as_interior_geo_points().into_iter().map( |ring| closed(ring)).collect();
    draw_wkt( ds, &polygon_wkt( &closed( polygon.as_exterior_geo_points()), &interiors), band_values)
}

//--- circles

/// draw the outline of `circle`. Note that circles are approximated by polygons (using the local degrees per meter at
/// the circle center), which is adequate for radii that are small compared to the earth radius
pub fn draw_geo_circle<T: Pixel> (ds: &mut Raster<T>, circle: &GeoCircle, value: f64)->Result<()> {
    draw_geo_circle_bands( ds, circle, &all_bands( ds, value))
}

pub fn draw_geo_circle_bands<T: Pixel> (ds: &mut Raster<T>, circle: &GeoCircle, band_values: &[(usize,f64)])->Result<()> {
    draw_wkt( ds, &line_string_wkt( "LINESTRING", &circle_ring(circle)), band_values)
}

/// fill `circle` (see [draw_geo_circle] for approximation)
pub fn fill_geo_circle<T: Pixel> (ds: &mut Raster<T>, circle: &GeoCircle, value: f64)->Result<()> {
    fill_geo_circle_bands( ds, circle, &all_bands( ds, value))
}

pub fn fill_geo_circle_bands<T: Pixel> (ds: &mut Raster<T>, circle: &GeoCircle, band_values: &[(usize,f64)])->Result<()> {
    draw_wkt( ds, &polygon_wkt( &circle_ring(circle), &[]), band_values)
}

//--- buffered lines
//
// these functions use the area within `width/2` of a line string (i.e. a line with a physical width), which is computed
// in the SRS of the target dataset. The width is given in dataset SRS units, i.e. this requires a projected SRS such
// as UTM (meters)

/// set all pixels that are touched by the buffered line string. The result is gap free, i.e. the pixels form a
/// 4-connected path without diagonal-only connections (even for widths that are smaller than the pixel size)
pub fn draw_geo_line_string_buffer<T: Pixel> (ds: &mut Raster<T>, ps: &[GeoPoint], width: f64, value: f64)->Result<()> {
    let geom = line_string_buffer( &ds.grid, ps, width)?;
    burn( ds, &geom, &all_bands( ds, value), true)
}

/// set all pixels whose center is inside of the buffered line string
pub fn fill_geo_line_string_buffer<T: Pixel> (ds: &mut Raster<T>, ps: &[GeoPoint], width: f64, value: f64)->Result<()> {
    let geom = line_string_buffer( &ds.grid, ps, width)?;
    burn( ds, &geom, &all_bands( ds, value), false)
}

/// compute the fraction (0..1] of each pixel that is covered by the buffered line string (i.e. an anti-aliased
/// rendering). Returns (column, row, coverage) tuples for all pixels that are (partially) covered
pub fn geo_line_string_coverage (grid: &GeoGrid, ps: &[GeoPoint], width: f64)->Result<Vec<(usize,usize,f64)>> {
    let geom = line_string_buffer( grid, ps, width)?;
    geometry_coverage( grid, &geom)
}

/// number of vertices we use to approximate ellipses
const N_ELLIPSE_VERTICES: usize = 64;

/// compute the fraction (0..1] of each pixel that is covered by `ellipse` (see [geo_line_string_coverage])
pub fn geo_ellipse_coverage (grid: &GeoGrid, ellipse: &GeoEllipse)->Result<Vec<(usize,usize,f64)>> {
    let wkt = polygon_wkt( &ellipse.outline_points( N_ELLIPSE_VERTICES), &[]);
    let geom = to_grid_srs( grid, &Geometry::from_wkt( &wkt)?)?;
    geometry_coverage( grid, &geom)
}

/// fill `ellipse` (all pixels whose center is inside)
pub fn fill_geo_ellipse<T: Pixel> (ds: &mut Raster<T>, ellipse: &GeoEllipse, value: f64)->Result<()> {
    let wkt = polygon_wkt( &ellipse.outline_points( N_ELLIPSE_VERTICES), &[]);
    draw_wkt( ds, &wkt, &all_bands( ds, value))
}

/// pixel coverage for a polygonal geometry that is already in the SRS of grid
fn geometry_coverage (grid: &GeoGrid, geom: &Geometry)->Result<Vec<(usize,usize,f64)>> {
    let gt = grid.geo_transform;
    if gt[2] != 0.0 || gt[4] != 0.0 { return Err( misc_error("rotated grids not supported".into())) }

    let (n_cols, n_rows) = (grid.width, grid.height);
    let (dx, dy) = (gt[1], gt[5]); // dy is negative for north-up datasets
    let cell_area = (dx * dy).abs();

    // pixel index range of the buffer envelope
    let env = geom.envelope();
    let c0 = ((env.MinX - gt[0]) / dx).floor().max(0.0) as usize;
    let c1 = (((env.MaxX - gt[0]) / dx).floor().max(0.0) as usize).min( n_cols.saturating_sub(1));
    let (ra, rb) = ((env.MaxY - gt[3]) / dy, (env.MinY - gt[3]) / dy);
    let r0 = ra.min(rb).floor().max(0.0) as usize;
    let r1 = (ra.max(rb).floor().max(0.0) as usize).min( n_rows.saturating_sub(1));

    let mut coverage: Vec<(usize,usize,f64)> = Vec::new();
    for row in r0..=r1 {
        for col in c0..=c1 {
            let x0 = gt[0] + col as f64 * dx;
            let y0 = gt[3] + row as f64 * dy;
            let (x1, y1) = (x0 + dx, y0 + dy);
            let cell = Geometry::from_wkt( &format!("POLYGON (({x0} {y0},{x1} {y0},{x1} {y1},{x0} {y1},{x0} {y0}))"))?;

            if let Some(isect) = geom.intersection( &cell) {
                let a = isect.area() / cell_area;
                if a > 0.0 { coverage.push( (col, row, a.min(1.0))); }
            }
        }
    }
    Ok(coverage)
}

/// the area within width/2 of the line string, in the SRS of grid
fn line_string_buffer (grid: &GeoGrid, ps: &[GeoPoint], width: f64)->Result<Geometry> {
    if ps.len() < 2 { return Err( misc_error("line string needs at least 2 points".into())) }
    let geom = to_grid_srs( grid, &Geometry::from_wkt( &line_string_wkt( "LINESTRING", ps))?)?;
    Ok( geom.buffer( width / 2.0, 8)?)
}

//--- generic geometry drawing

/// draw `wkt` (geographic coordinates) into the bands of `band_values` (list of (1-based band number, pixel value) tuples)
fn draw_wkt<T: Pixel> (ds: &mut Raster<T>, wkt: &str, band_values: &[(usize,f64)])->Result<()> {
    if band_values.is_empty() { return Ok(()) }
    let geom = to_grid_srs( &ds.grid, &Geometry::from_wkt( wkt)?)?;
    burn( ds, &geom, band_values, false)
}

/// rasterize `geom` (in the SRS of the raster grid) into a pixel mask and set the masked pixels of each band in
/// `band_values` to its value. This only rasterizes once for all bands and does not copy raster data
fn burn<T: Pixel> (ds: &mut Raster<T>, geom: &Geometry, band_values: &[(usize,f64)], all_touched: bool)->Result<()> {
    let n_bands = ds.n_bands();
    if let Some((b,_)) = band_values.iter().find( |(b,_)| *b < 1 || *b > n_bands) {
        return Err( misc_error( format!("invalid band number {b} for raster with {n_bands} bands")))
    }
    if band_values.is_empty() { return Ok(()) }

    let mut mask_ds = ds.grid.create_mem_ds::<u8>( 1)?;
    let opts = RasterizeOptions { all_touched, ..RasterizeOptions::default() };
    rasterize( &mut mask_ds, &[1], &[geom.clone()], &[1.0], Some(opts))?;
    let (w, h) = (ds.grid.width, ds.grid.height);
    let mask = mask_ds.rasterband(1)?.read_as::<u8>( (0,0), (w,h), (w,h), None)?.into_shape_and_vec().1;

    for (b, value) in band_values {
        let v = T::from_f64( *value);
        let band = &mut ds.bands[b-1];
        for (px, m) in band.iter_mut().zip( mask.iter()) {
            if *m != 0 { *px = v }
        }
    }
    Ok(())
}

/// the band values for setting all bands of `ds` to `value`
fn all_bands<T: Pixel> (ds: &Raster<T>, value: f64)->Vec<(usize,f64)> {
    (1..=ds.n_bands()).map( |band| (band,value)).collect()
}

/// transform a lon/lat `geometry` into the CRS of `grid` (densifying it if the target CRS is projected)
fn to_grid_srs (grid: &GeoGrid, geometry: &Geometry)->Result<Geometry> {
    let mut geom = geometry.clone();

    if let Some(crs) = &grid.crs {
        let mut tgt_srs = crs.to_spatial_ref()?;
        let mut src_srs = SpatialRef::from_epsg(4326)?;
        src_srs.set_axis_mapping_strategy( AxisMappingStrategy::TraditionalGisOrder); // lon,lat
        tgt_srs.set_axis_mapping_strategy( AxisMappingStrategy::TraditionalGisOrder); // the geo transform uses x,y order

        if !tgt_srs.is_geographic() {
            unsafe { gdal_sys::OGR_G_Segmentize( geom.c_geometry(), MAX_SEGMENT_DEG); }
        }

        let ct = CoordTransform::new( &src_srs, &tgt_srs)?;
        geom.transform_inplace( &ct)?;
    }

    Ok(geom)
}

//--- WKT helpers

fn point_wkt (p: &GeoPoint)->String {
    let (lon,lat) = p.lon_lat_degrees();
    format!("POINT ({} {})", lon, lat)
}

/// polygon WKT from (closed) exterior and interior rings
fn polygon_wkt (exterior: &[GeoPoint], interiors: &[Vec<GeoPoint>])->String {
    let mut wkt = String::from("POLYGON (");
    push_ring( &mut wkt, exterior);
    for ring in interiors {
        wkt.push(',');
        push_ring( &mut wkt, ring);
    }
    wkt.push(')');
    wkt
}

fn rect_ring (rect: &GeoRect)->Vec<GeoPoint> {
    let (w, s, e, n) = (rect.west(), rect.south(), rect.east(), rect.north());
    vec![ GeoPoint::from_lon_lat(w,s), GeoPoint::from_lon_lat(e,s), GeoPoint::from_lon_lat(e,n), GeoPoint::from_lon_lat(w,n), GeoPoint::from_lon_lat(w,s) ]
}

fn circle_ring (circle: &GeoCircle)->Vec<GeoPoint> {
    let lon0 = circle.lon().degrees();
    let lat0 = circle.lat().degrees();
    let r = circle.radius().value; // uom stores lengths in the SI base unit, i.e. meters
    let dlon = r * lon_degrees_per_meter( circle.lat());
    let dlat = r * lat_degrees_per_meter( circle.lat());

    let mut ps: Vec<GeoPoint> = Vec::with_capacity( N_CIRCLE_VERTICES + 1);
    for i in 0..N_CIRCLE_VERTICES {
        let a = (i as f64) * std::f64::consts::TAU / (N_CIRCLE_VERTICES as f64);
        ps.push( GeoPoint::from_lon_lat_degrees( lon0 + dlon * a.sin(), lat0 + dlat * a.cos()));
    }
    ps.push( ps[0]);
    ps
}

/// make sure ring is closed (first and last point are the same)
fn closed (mut ps: Vec<GeoPoint>)->Vec<GeoPoint> {
    if let (Some(first), Some(last)) = (ps.first(), ps.last()) {
        if first != last { ps.push( *first); }
    }
    ps
}

fn line_string_wkt (geom_type: &str, ps: &[GeoPoint])->String {
    let mut wkt = String::with_capacity( 16 + ps.len() * 24);
    wkt.push_str( geom_type);
    wkt.push(' ');
    push_ring( &mut wkt, ps);
    wkt
}

/// append "(lon lat, lon lat, ..)"
fn push_ring (wkt: &mut String, ps: &[GeoPoint]) {
    wkt.push('(');
    for (i,p) in ps.iter().enumerate() {
        if i > 0 { wkt.push(','); }
        let (lon,lat) = p.lon_lat_degrees();
        write!( wkt, "{} {}", lon, lat).unwrap();
    }
    wkt.push(')');
}
