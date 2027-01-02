/*
 * Copyright © 2025, United States Government, as represented by the Administrator of
 * the National Aeronautics and Space Administration. All rights reserved.
 *
 * The “ODIN” software is licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License. You may obtain a copy
 * of the License at http://www.apache.org/licenses/LICENSE-2.0.
 *
 * Unless required by applicable law or agreed to in writing, software distributed under
 * the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND,
 * either express or implied. See the License for the specific language governing permissions
 * and limitations under the License.
 */
#![allow(unused,uncommon_codepoints,non_snake_case)]


/// this module provides support for geometries on the WGS84 ellipsoid surface
/// Following odin-rs design principles we try to use existing crates, which in this domain
/// are mostly [geo](https://docs.rs/geo/latest/geo/index.html) and [nav_types](https://docs.rs/nav-types/latest/nav_types/index.html).
/// However, these crates do not directly support units-of measure (e.g. for lengths) via the [uom](https://docs.rs/uom/latest/uom/) crate,
/// and underlying value semantics such as euclidian/ellipsoid coordinate system and (normalized) angles as latitude or longitude.
/// We employ the Rust [new type](https://doc.rust-lang.org/rust-by-example/generics/new_types.html) pattern
/// to add those and still retain the capability to use algorithms of the 3rd party foundation crates with minimal cpoying overhead.

use std::{fmt::{self,Debug,Display}, hash::{Hash,DefaultHasher,Hasher}, f64::consts::{PI}, convert::{Infallible}};
use serde::{Serialize,Deserialize};

use serde::ser::{Serialize as SerializeTrait, SerializeSeq, Serializer, SerializeStruct};
use serde::de::{self, Deserialize as DeserializeTrait, Deserializer, Visitor, SeqAccess, MapAccess};
use rkyv::{
    Archive, Deserialize as RkyvDeserialize, Place, Serialize as RkyvSerialize, access, deserialize,
    rancor::Error, to_bytes, traits::NoUndef, with::{ArchiveWith, DeserializeWith, SerializeWith}
};
use bytecheck;

use geo::{Closest, Contains, Coord, CoordsIter, Distance, IsConvex, Line, LineString, Point, Polygon, Rect};
use geo::algorithm::line_measures::metric_spaces::{Haversine,Geodesic};
use geo::algorithm::geodesic_area::GeodesicArea;
use geo::algorithm::haversine_closest_point::HaversineClosestPoint;
use geo_types::PointsIter;

use nav_types::{ECEF,WGS84};

use uom::si::area::square_meter;
use uom::si::f64::{Length,Area};
use uom::si::length::{meter,foot};

use chrono::{DateTime,TimeZone,Utc};

use crate::{
    cartesian3::Cartesian3, round_to_decimals, strings::format_float, BoundingBox,
    cartographic::Cartographic, impl_deserialize_struct,
    angle::{normalize_180, normalize_90, Angle360, Latitude, Longitude},
    geo_constants::{EQUATORIAL_EARTH_RADIUS,F_EARTH},
    datetime::{Dated, EpochMillis},
    json_writer::{JsonWritable,JsonWriter,NumFormat}
};

pub type GeoCoord = Coord<f64>;

pub fn earth_radius_at_latitude (lat: Latitude)->Length {
    Length::new::<meter>(EQUATORIAL_EARTH_RADIUS * (1.0 - (F_EARTH * lat.sin()).powi(2)))
}

pub fn lon_degrees_per_meter (lat: Latitude)->f64 {
    (1.0 / (earth_radius_at_latitude(lat).get::<meter>() * lat.cos())).to_degrees()
}

pub fn lat_degrees_per_meter (lat: Latitude)->f64 {
    (1.0 / earth_radius_at_latitude(lat).get::<meter>()).to_degrees()
}

/* #region GeoPoint ***********************************************************************************************/

/// a wrapper for geo::Point that uses geodetic degrees stored as f64
#[derive(Debug,Clone,Copy,PartialEq)]
pub struct GeoPoint(Point);

impl GeoPoint {
    #[inline] pub fn from_lon_lat(lon: Longitude, lat: Latitude) -> Self {
        GeoPoint( Point::new( lon.degrees(), lat.degrees()))
    }
    #[inline] pub fn from_lon_lat_degrees (lon: f64, lat: f64) -> Self {
        GeoPoint( Point::new( normalize_180(lon), normalize_90(lat)))
    }

    /// note this is not just a conversion but clamps the ECEF point to the WGS84 ellipsoid surface
    pub fn from_ecef (ecef: ECEF<f64>) -> Self {
        let wgs84: WGS84<f64> = ecef.into();
        GeoPoint( Point::new(
            normalize_180(wgs84.longitude_degrees()),
            normalize_90(wgs84.latitude_degrees())
        )) // TODO check if nav_types does normalize
    }

    #[inline] pub fn from_point(p:Point) -> Self { GeoPoint(p) } // TODO - should this be pub?

    #[inline] pub fn longitude(&self) -> Longitude { Longitude::from_degrees( self.0.x()) }
    #[inline] pub fn longitude_degrees(&self) -> f64 { self.0.x() }

    #[inline] pub fn latitude(&self) -> Latitude { Latitude::from_degrees( self.0.y()) }
    #[inline] pub fn latitude_degrees(&self) -> f64 { self.0.y() }

    #[inline] pub fn lon_lat_degrees(&self)->(f64,f64) { (self.longitude_degrees(), self.latitude_degrees()) }

    #[inline] pub fn point<'a> (&'a self) -> &'a Point { &self.0 }
    #[inline] pub fn mut_point<'a> (&'a mut self) -> &'a mut Point { &mut self.0 }

    #[inline] pub fn coord (&self)->GeoCoord { self.0.0.clone() }

    /// non-consuming conversion to ECEF
    #[inline] pub fn as_ecef (&self)->ECEF<f64> { WGS84::from_degrees_and_meters( self.0.y(), self.0.x(), 0.0).into() }

    #[inline] pub fn to_cartographic (&self)->Cartographic {
        Cartographic::from_degrees( self.longitude_degrees(), self.latitude_degrees(), 0.0)
    }

    #[inline] pub fn to_cartesian3 (&self)->Cartesian3 {
        let cp = Cartographic::from_degrees( self.longitude_degrees(), self.latitude_degrees(), 0.0);
        Cartesian3::from( cp)
    }

    #[inline] pub fn bearing_from (&self, prev: &GeoPoint)->Angle360 {
        let cp1 = prev.to_cartographic();
        let cp2 = self.to_cartographic();
        Angle360::from_radians( cp2.bearing_from(&cp1))
    }

    pub fn from_median (gps: &[GeoPoint])->Self {
        let mut lat: f64 = 0.0;
        let mut lon: f64 = 0.0;
        let n = gps.len() as f64;

        for p in gps {
            lat += p.latitude_degrees();
            lon += p.longitude_degrees();
        }

        Self::from_lon_lat_degrees( lon/n, lat/n)
    }

    pub fn rounded (self, decimals: i32)->Self {
        Self::from_lon_lat_degrees(
            round_to_decimals( self.longitude_degrees(), decimals),
            round_to_decimals( self.latitude_degrees(), decimals)
        )
    }

    /// GeoPoint that is rounded to the given number of degree decimals
    pub fn to_gridded (&self, deg_decimals: i32)->Self {
        let d: f64 = 10.0_f64.powi(deg_decimals);
        let lat_deg = (self.latitude_degrees() * d) / d;
        let lon_deg = (self.longitude_degrees() * d) / d;

        Self::from_lon_lat_degrees( lon_deg, lat_deg)
    }

    /// build grid with this GeoPoint as center
    /// Note that we support different grid resolution for width/height so that we can approximate metric grids
    /// but if a precise metric grid is required it is preferable to first convert the center to UTM, build the grid from there
    /// and translate grid points back to geo
    pub fn grid_points_from_center (&self, width_deg: f64, height_deg: f64, w_raster_deg: f64, h_raster_deg: f64, exterior: bool)->Vec<Self> {
        let wr2 = 2.0 * w_raster_deg;
        let n = if exterior { (width_deg / wr2).ceil() } else { (width_deg / wr2).floor() } as isize;

        let hr2 = 2.0 * h_raster_deg;
        let m = if exterior { (height_deg / hr2).ceil() } else { (height_deg / hr2).floor() } as isize;

        let n2 = (2 * n) + 1;
        let m2 = (2 * m) + 1;

        let mut vs: Vec<GeoPoint> = Vec::with_capacity( (n2 * m2) as usize );

        for j in 0..m2 {
            let lat = self.latitude_degrees() + ((j-m) as f64) * h_raster_deg;
            for i in 0..n2 {
                let lon = self.longitude_degrees() + ((i-n) as f64) * w_raster_deg;
                vs.push( Self::from_lon_lat_degrees(lon, lat));
            }
        }

        vs
    }
}

impl fmt::Display for GeoPoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{},{}]", self.0.x(),self.0.y())
    }
}

impl JsonWritable for GeoPoint {
    fn write_json_to (&self, w: &mut JsonWriter) {
        w.write_object( |w| {
            w.write_f64_field("lon", self.longitude_degrees(), NumFormat::Fp5);
            w.write_f64_field("lat", self.latitude_degrees(), NumFormat::Fp5);
        })
    }
}

// we don't provide a From<Point<f64>> since that would allow to create a GeoPoint from arbitrary Points

/// Conversion to x, y, and z in meters.
/// Note we can't implement `From<ECEF>` since GeoPoints are 2 dimensional (altitude = 0)
/// Note also that `nav_types::WGS84` uses lat, lon order.
impl Into<ECEF<f64>> for GeoPoint {
    fn into (self)->ECEF<f64> { WGS84::from_degrees_and_meters( self.0.y(), self.0.x(), 0.0).into() }
}

impl SerializeTrait for GeoPoint {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error> where S: Serializer {
        let mut state = serializer.serialize_struct("GeoPoint", 2)?;
        state.serialize_field("lon", &self.longitude().degrees())?;
        state.serialize_field("lat", &self.latitude().degrees())?;
        state.end()
    }
}


// note that we support alternative input formats for our virtual fields: "lon", "longitude or "x" for longitude degrees
// and "lat", "latitude" or "y" for latitude degrees. This allows to directly deserialize from data that was
// serialized by `geo` types (which uses "x", "y"). This also means that we have to make sure the original source was
// using the same coordinate system.
impl_deserialize_struct!{ GeoPoint::from_lon_lat_degrees( lon | longitude | x, lat | latitude | y) }

/// serde adapter for arrays of [`GeoPoint`]s that are represented as `[[lon,lat],..]` degrees (e.g. in JSON that is
/// exchanged with browser clients), use as `#[serde(with="odin_common::geo::lon_lat_degrees")]` for `[GeoPoint;N]`
/// fields. Deserialization checks the coordinate ranges
pub mod lon_lat_degrees {
    use super::*;

    pub fn serialize<S: Serializer, const N: usize> (pts: &[GeoPoint;N], s: S)->Result<S::Ok,S::Error> {
        let mut seq = s.serialize_seq( Some(N))?;
        for p in pts { seq.serialize_element( &[p.longitude_degrees(), p.latitude_degrees()])?; }
        seq.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>, const N: usize> (d: D)->Result<[GeoPoint;N],D::Error> {
        let v = <Vec<[f64;2]> as DeserializeTrait>::deserialize( d)?;
        if v.len() != N { return Err( de::Error::invalid_length( v.len(), &format!("{N} [lon,lat] points").as_str())) }
        let mut pts = [GeoPoint::from_lon_lat_degrees( 0.0, 0.0); N];
        for (p, [lon, lat]) in pts.iter_mut().zip( v) {
            if !(lon.is_finite() && lat.is_finite() && (-180.0..=180.0).contains( &lon) && (-90.0..=90.0).contains( &lat)) {
                return Err( de::Error::custom( format!("geographic position out of range: [{lon},{lat}]")))
            }
            *p = GeoPoint::from_lon_lat_degrees( lon, lat);
        }
        Ok(pts)
    }
}

/* #endregion GeoPoint */


/* #region GeoLine ***********************************************************************************************/

#[derive(Debug,Clone)]
pub struct GeoLine(Line);

impl GeoLine {
    pub fn from_geo_points (start: GeoPoint, end: GeoPoint) -> Self {
        GeoLine( Line::new( *start.point(), *end.point()))
    }
    pub fn line<'a> (&'a self) -> &'a Line { &self.0 }

    pub fn start (&self)->GeoPoint { GeoPoint::from_point(self.0.start_point()) }
    pub fn end (&self)->GeoPoint { GeoPoint::from_point(self.0.end_point()) }


    pub fn haversine_distance (&self) -> Length {
        let (start,end) = self.0.points();
        let dist = Haversine.distance( start, end);
        Length::new::<meter>(dist)
    }

    pub fn geodesic_distance (&self) -> Length {
        let (start,end) = self.0.points();
        let dist = Geodesic.distance( start, end);
        Length::new::<meter>(dist)
    }

    pub fn closest_point (&self, p: &GeoPoint) -> ClosestGeoPoint {
        match self.0.haversine_closest_point( &p.0) {
            Closest::Intersection(r) => ClosestGeoPoint::Intersection(GeoPoint::from_point(r)),
            Closest::SinglePoint(r) => ClosestGeoPoint::SinglePoint(GeoPoint::from_point(r)),
            Closest::Indeterminate => ClosestGeoPoint::Indeterminate
        }
    }
}

/// result of a closest point computation
#[derive(Debug)]
pub enum ClosestGeoPoint {
    Intersection(GeoPoint),  // closest point is on reference geometry
    SinglePoint(GeoPoint),   // single, unique solution
    Indeterminate,           // no or multiple solutions
}

impl SerializeTrait for GeoLine {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error> where S: Serializer {
        let mut state = serializer.serialize_struct("GeoLine", 2)?;
        state.serialize_field("start", &self.start())?;
        state.serialize_field("end", &self.end())?;
        state.end()
    }
}

impl_deserialize_struct!{ GeoLine::from_geo_points( start, end) }

/// corresponds to main.js GeoLine: `{"start":{"lon":..,"lat":..},"end":{"lon":..,"lat":..}}`
impl JsonWritable for GeoLine {
    fn write_json_to (&self, w: &mut JsonWriter) {
        w.write_object( |w| {
            w.write_json_field("start", &self.start());
            w.write_json_field("end", &self.end());
        })
    }
}


/* #endregion GeoLine */


/* #region GeoRect ***********************************************************************************************/

#[derive(Debug,Clone,PartialEq)]
pub struct GeoRect(Rect);

impl GeoRect {
    pub fn from_min_max (sw: GeoPoint, ne: GeoPoint) -> Self {
        GeoRect( Rect::new( sw.coord(), ne.coord()))
    }

    pub fn from_wsen (west: Longitude, south: Latitude, east: Longitude, north: Latitude) -> Self {
        GeoRect( Rect::new( Point::new( west.degrees(), south.degrees()), Point::new( east.degrees(), north.degrees()) ))
    }

    pub fn from_wsen_degrees (west: f64, south: f64, east: f64, north: f64) -> Self {
        GeoRect( Rect::new( Point::new( west, south), Point::new( east, north) ) )
    }

    /// a GeoRect from \[west,south,east,north\] degrees that checks that coordinates are within their ranges
    /// (longitudes \[-180,180\], latitudes \[-90,90\]) and that the rectangle is not empty (west < east, south <
    /// north). Use this for untrusted input such as client requests (note [`GeoRect::from_wsen_degrees`] silently swaps
    /// unordered coordinates)
    pub fn try_from_wsen_degrees (west: f64, south: f64, east: f64, north: f64)->Result<Self,String> {
        let lon_ok = |v: f64| v.is_finite() && (-180.0..=180.0).contains( &v);
        let lat_ok = |v: f64| v.is_finite() && (-90.0..=90.0).contains( &v);
        if !(lon_ok(west) && lon_ok(east) && lat_ok(south) && lat_ok(north)) {
            Err( format!("geographic rectangle coordinates out of range: [{west},{south},{east},{north}]"))
        } else if !(west < east && south < north) {
            Err( format!("empty or unordered geographic rectangle: [{west},{south},{east},{north}]"))
        } else {
            Ok( GeoRect::from_wsen_degrees( west, south, east, north))
        }
    }

    /// parse a GeoRect from a `"west,south,east,north"` degrees string (e.g. a command line argument), checking the
    /// coordinates (see [`GeoRect::try_from_wsen_degrees`])
    pub fn parse_wsen_degrees (s: &str)->Result<Self,String> {
        let vs: Vec<f64> = s.split(',').map( |v| v.trim().parse::<f64>()).collect::<Result<_,_>>()
            .map_err( |e| format!("invalid geographic rectangle '{s}': {e}"))?;
        if vs.len() != 4 { return Err( format!("invalid geographic rectangle '{s}' (expected west,south,east,north)")) }
        GeoRect::try_from_wsen_degrees( vs[0], vs[1], vs[2], vs[3])
    }

    pub fn from_wsen_degree_array ( a: &[f64;4]) -> Self {
        GeoRect( Rect::new( Point::new( a[0], a[1]), Point::new( a[2], a[3]) ) )
    }

    pub fn from_bbox_degrees (bbox: &BoundingBox<f64>) -> Self {
        GeoRect( Rect::new( Point::new( bbox.west, bbox.south), Point::new( bbox.east, bbox.north) ) )
    }

    pub fn from_center (geo_center: &GeoPoint, width: Length, height: Length) -> Self {
        let lat_deg = geo_center.latitude_degrees();
        let lon_deg = geo_center.longitude_degrees();
        let lat = geo_center.latitude();
        let dlat = height.get::<meter>() * lat_degrees_per_meter( lat)/2.0;
        let dlon = width.get::<meter>() * lon_degrees_per_meter( lat)/2.0;

        GeoRect::from_wsen_degrees(
            lon_deg - dlon,
            lat_deg - dlat,
            lon_deg + dlon,
            lat_deg + dlat
        )
    }

    pub fn rounded (self, decimals: i32)->Self {
        GeoRect::from_wsen_degrees(
            round_to_decimals( self.west().degrees(), decimals),
            round_to_decimals( self.south().degrees(), decimals),
            round_to_decimals( self.east().degrees(), decimals),
            round_to_decimals( self.north().degrees(), decimals)
        )
    }

    pub fn area (&self) -> Area {
        let a = self.0.geodesic_area_unsigned();
        Area::new::<square_meter>(a)
    }

    pub fn points (&self) -> Vec<GeoPoint> {
        vec![GeoPoint::from_lon_lat(self.west(), self.north()),
            GeoPoint::from_lon_lat(self.west(), self.south()),
            GeoPoint::from_lon_lat(self.east(), self.north()),
            GeoPoint::from_lon_lat(self.east(), self.south())]
    }

    pub fn to_polygon(&self) -> Polygon {
        self.0.clone().to_polygon()
    }

    pub fn sw_point (&self)->GeoPoint {
        GeoPoint::from_lon_lat_degrees( self.west().degrees(), self.south().degrees())
    }

    pub fn ne_point (&self)->GeoPoint {
        GeoPoint::from_lon_lat_degrees( self.east().degrees(), self.north().degrees())
    }

    pub fn add_degrees (&self, dw: f64, ds: f64, de: f64, dn: f64)->GeoRect {
        GeoRect( Rect::new(
            Point::new( self.west().degrees()+dw, self.south().degrees()+ds),
            Point::new( self.east().degrees()+de, self.north().degrees()+dn)
        ))
    }

    /// extend/shrink the GeoRect by average angles computed from the given deltas in meters
    /// note this is a lossy approximation since length distances depend on latitude
    pub fn add_avg_meters (&self, dw: f64, ds: f64, de: f64, dn: f64)->GeoRect {
        let dlon_n = lon_degrees_per_meter(self.north());
        let dlon_s = lon_degrees_per_meter(self.south());
        let dlat_n = lat_degrees_per_meter(self.north());
        let dlat_s = lat_degrees_per_meter(self.south());

        let dlon = (dlon_n + dlon_s) / 2.0;
        let dlat = (dlat_n + dlat_s) / 2.0;

        GeoRect( Rect::new(
            Point::new( self.west().degrees()+(dw * dlon), self.south().degrees()+(ds*dlat)),
            Point::new( self.east().degrees()+(de * dlon), self.north().degrees()+(dn*dlat))
        ))
    }

    #[inline] pub fn west(&self)->Longitude { Longitude::from_degrees( self.0.min().x )}
    #[inline] pub fn east(&self)->Longitude { Longitude::from_degrees( self.0.max().x )}
    #[inline] pub fn south(&self)->Latitude { Latitude::from_degrees( self.0.min().y )}
    #[inline] pub fn north(&self)->Latitude { Latitude::from_degrees( self.0.max().y )}

    pub fn to_wsen_degrees (&self)->[f64;4] {
        [self.west().degrees(), self.south().degrees(), self.east().degrees(), self.north().degrees()]
    }

    pub fn contains_point (&self, p: &GeoPoint)->bool {
        let lat = p.latitude();
        let lon = p.longitude();

        lat <= self.north() && lat >= self.south() && lon >= self.west() && lon <= self.east()
    }

    #[inline] pub fn center (&self)->GeoPoint {
        GeoPoint::from_lon_lat_degrees( (self.0.min().x + self.0.max().x) / 2.0 , (self.0.min().y + self.0.max().y) / 2.0)
    }
}


impl SerializeTrait for GeoRect {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error> where S: Serializer {
        let mut state = serializer.serialize_struct("GeoRect", 4)?;
        state.serialize_field("west", &self.west())?;
        state.serialize_field("south", &self.south())?;
        state.serialize_field("east", &self.east())?;
        state.serialize_field("north", &self.north())?;
        state.end()
    }
}

impl_deserialize_struct!{ GeoRect::from_wsen(west, south, east, north) }

impl JsonWritable for GeoRect {
    fn write_json_to (&self, w: &mut JsonWriter) {
        w.write_object(|w| {
            w.write_field("west", self.west().degrees());
            w.write_field("south", self.south().degrees());
            w.write_field("east", self.east().degrees());
            w.write_field("north", self.north().degrees());
        });
    }
}

impl Hash for GeoRect {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.west().hash( state);
        self.south().hash( state);
        self.east().hash( state);
        self.north().hash( state);
    }
}

// note we cannot derive this because f64 is not Eq
impl Eq for GeoRect {}

/// serde adapter for a [`GeoRect`] that is represented as `[west,south,east,north]` degrees (e.g. in JSON that is
/// exchanged with browser clients), use as `#[serde(with="odin_common::geo::wsen_degrees")]`. Deserialization checks
/// the coordinates (see [`GeoRect::try_from_wsen_degrees`])
pub mod wsen_degrees {
    use super::*;

    pub fn serialize<S: Serializer> (r: &GeoRect, s: S)->Result<S::Ok,S::Error> {
        SerializeTrait::serialize( &r.to_wsen_degrees(), s)
    }

    pub fn deserialize<'de,D: Deserializer<'de>> (d: D)->Result<GeoRect,D::Error> {
        let [w, s, e, n] = <[f64;4] as DeserializeTrait>::deserialize( d)?;
        GeoRect::try_from_wsen_degrees( w, s, e, n).map_err( de::Error::custom)
    }
}

/* #endregion GeoRect */

/* #region GeoCircle**** ***********************************************************************************************/

#[derive(Debug,Clone, Serialize, Deserialize)]
pub struct GeoCircle {
    lon: Longitude,
    lat: Latitude,
    radius: Length
}

impl GeoCircle {
    pub fn new (lon: Longitude, lat: Latitude, radius: Length)->Self {
        GeoCircle { lon, lat, radius }
    }

    #[inline] pub fn lon (&self)->Longitude { self.lon }
    #[inline] pub fn lat (&self)->Latitude { self.lat }
    #[inline] pub fn radius (&self)->Length { self.radius }

    pub fn area (&self) -> Area {
        use std::f64::consts::PI;
        let radius = self.radius.get::<meter>();
        let a = PI * radius * radius;
        Area::new::<square_meter>(a)
    }
}

/// corresponds to main.js GeoCircle: `{"lon":..,"lat":..,"radius":..}` (degrees and meters)
impl JsonWritable for GeoCircle {
    fn write_json_to (&self, w: &mut JsonWriter) {
        w.write_object( |w| {
            w.write_f64_field("lon", self.lon.degrees(), NumFormat::Fp5);
            w.write_f64_field("lat", self.lat.degrees(), NumFormat::Fp5);
            w.write_f64_field("radius", self.radius.get::<meter>(), NumFormat::Fp1);
        })
    }
}


/* #endregion GeoCircle */

/* #region GeoEllipse ***********************************************************************************************/

/// an ellipse given by its center, semi axes and the heading (clockwise from north) of its major axis. Outlines are
/// computed in a local tangent plane, i.e. this is only intended for small ellipses (e.g. drop patterns)
#[derive(Debug,Clone, Serialize, Deserialize)]
#[serde(rename_all="camelCase")]
pub struct GeoEllipse {
    lon: Longitude,
    lat: Latitude,
    semi_major: Length,
    semi_minor: Length,
    heading: Angle360
}

impl GeoEllipse {
    pub fn new (lon: Longitude, lat: Latitude, semi_major: Length, semi_minor: Length, heading: Angle360)->Self {
        GeoEllipse { lon, lat, semi_major, semi_minor, heading }
    }

    #[inline] pub fn lon (&self)->Longitude { self.lon }
    #[inline] pub fn lat (&self)->Latitude { self.lat }
    #[inline] pub fn semi_major (&self)->Length { self.semi_major }
    #[inline] pub fn semi_minor (&self)->Length { self.semi_minor }
    #[inline] pub fn heading (&self)->Angle360 { self.heading }

    pub fn center (&self)->GeoPoint {
        GeoPoint::from_lon_lat_degrees( self.lon.degrees(), self.lat.degrees())
    }

    pub fn area (&self)->Area {
        Area::new::<square_meter>( PI * self.semi_major.get::<meter>() * self.semi_minor.get::<meter>())
    }

    /// closed outline with n_vertices distinct points
    pub fn outline_points (&self, n_vertices: usize)->Vec<GeoPoint> {
        let (a, b) = (self.semi_major.get::<meter>(), self.semi_minor.get::<meter>());
        let h = self.heading.radians();
        let (ux, uy) = (h.sin(), h.cos());   // major axis direction (east,north)
        let (vx, vy) = (h.cos(), -h.sin());  // minor axis direction
        let dlon = lon_degrees_per_meter( self.lat);
        let dlat = lat_degrees_per_meter( self.lat);

        let mut ps: Vec<GeoPoint> = Vec::with_capacity( n_vertices + 1);
        for i in 0..n_vertices {
            let t = (i as f64) * 2.0 * PI / (n_vertices as f64);
            let (ca, sb) = (a * t.cos(), b * t.sin());
            let x = ca * ux + sb * vx; // east [m]
            let y = ca * uy + sb * vy; // north [m]
            ps.push( GeoPoint::from_lon_lat_degrees( self.lon.degrees() + x * dlon, self.lat.degrees() + y * dlat));
        }
        if let Some(p0) = ps.first().cloned() { ps.push( p0); }
        ps
    }
}

/// corresponds to main.js GeoEllipse: `{"lon":..,"lat":..,"semiMajor":..,"semiMinor":..,"heading":..}` (degrees and meters)
impl JsonWritable for GeoEllipse {
    fn write_json_to (&self, w: &mut JsonWriter) {
        w.write_object( |w| {
            w.write_f64_field("lon", self.lon.degrees(), NumFormat::Fp5);
            w.write_f64_field("lat", self.lat.degrees(), NumFormat::Fp5);
            w.write_f64_field("semiMajor", self.semi_major.get::<meter>(), NumFormat::Fp1);
            w.write_f64_field("semiMinor", self.semi_minor.get::<meter>(), NumFormat::Fp1);
            w.write_f64_field("heading", self.heading.degrees(), NumFormat::Fp1);
        })
    }
}

/* #endregion GeoEllipse */


/* #region GeoLineString ***********************************************************************************************/

#[derive(Debug,Clone)]
pub struct GeoLineString(LineString);

impl GeoLineString {
    pub fn from_geo_points( ps: Vec<GeoPoint>) -> Self {
        let coords: Vec<GeoCoord> = ps.iter().map(|p| p.coord()).collect();
        GeoLineString( LineString::new(coords))
    }

    pub fn as_geo_points (&self)->Vec<GeoPoint> {
        self.0.points().map(|p| GeoPoint::from_point(p)).collect() // the inverse
    }

    pub fn coords_count(&self)->usize { self.0.coords_count() }
}

impl SerializeTrait for GeoLineString {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error> where S: Serializer {
        let mut state = serializer.serialize_struct("GeoLineString", 1)?;
        state.serialize_field("points", &self.as_geo_points())?;
        state.end()
    }
}
impl_deserialize_struct!{ GeoLineString::from_geo_points( points) }

/// corresponds to main.js GeoLineString: `{"points":[{"lon":..,"lat":..},..]}`
impl JsonWritable for GeoLineString {
    fn write_json_to (&self, w: &mut JsonWriter) {
        w.write_object( |w| {
            w.write_array_field("points", |w| {
                for p in self.0.points() { GeoPoint::from_point(p).write_json_to(w); }
            })
        })
    }
}


/* #endregion GeoLineString */


/* #region GeoPolygon **********************************************************************************************/

/// note this is closed (i.e. first and last vertex have to be the same)
#[derive(Debug,Clone)]
pub struct GeoPolygon(Polygon);

impl GeoPolygon {
    pub fn from_geo_points (external: Vec<GeoPoint>, internals: Vec<Vec<GeoPoint>>) -> Self {
        let ext_coords: Vec<GeoCoord> = external.iter().map(|p| p.coord()).collect();
        let exterior = LineString::new( ext_coords);

        let mut interiors: Vec<LineString> = Vec::with_capacity(internals.len());
        for ps in internals.iter() {
            let coords: Vec<GeoCoord>  = ps.iter().map( |p| p.coord()).collect();
            interiors.push( LineString::new( coords));
        }

        GeoPolygon( Polygon::new( exterior, interiors) )
    }

    pub fn from_exterior_geo_points( external: Vec<GeoPoint>) -> Self {
        let ext_coords: Vec<GeoCoord> = external.iter().map(|p| p.coord()).collect();
        let exterior = LineString::new( ext_coords);

        GeoPolygon( Polygon::new( exterior, Vec::with_capacity(0)))
    }

    //... and more ctors to follow

    pub fn as_exterior_geo_points (&self)->Vec<GeoPoint> {
        self.0.exterior().points().map(|p| GeoPoint::from_point(p)).collect() // the inverse
    }

    pub fn as_interior_geo_points (&self)->Vec<Vec<GeoPoint>> {
        self.0.interiors().iter().map( |ls| ls.coords().map(|p| GeoPoint( Point(p.clone()))).collect()).collect()
    }

    pub fn exterior_coords_count(&self)->usize { self.0.exterior().coords_count() }

    pub fn has_interiors(&self)->bool { self.0.interiors().len() > 0 }

    pub fn contains_point (&self, p: &GeoPoint)->bool { self.0.contains( &p.0) }

    /// low level point iterator in case we have a large number of vertices to process - use with care
    pub fn points_iter (&self)->PointsIter<'_,f64> {
        self.0.exterior().points()
    }

    pub fn bounds (&self)->GeoRect {
        let mut west: f64 = f64::MAX;
        let mut south: f64 = f64::MAX;
        let mut east: f64 = f64::MIN;
        let mut north: f64 = f64::MIN;

        for ref p in self.0.exterior().points() {
            if p.0.x < west  { west  = p.0.x }
            if p.0.x > east  { east  = p.0.x }
            if p.0.y < south { south = p.0.y }
            if p.0.y > north { north = p.0.y }
        }

        GeoRect::from_wsen(
            Longitude::from_degrees(west),
            Latitude::from_degrees(south),
            Longitude::from_degrees(east),
            Latitude::from_degrees(north)
        )
    }

    pub fn is_convex (&self)->bool {
        self.0.exterior().is_convex()
    }

    /// test if poygon vertices are ordered clockwise (see <https://en.wikipedia.org/wiki/Curve_orientation>)
    pub fn is_clockwise (&self)->bool {
        let ps = self.0.exterior();
        let imax = self.0.exterior().coords_count()-1;

        let mut b = Coord { x: f64::MIN, y: f64::MAX };
        let mut j = 0;  // index of point on hull

        //--- find point on convex hull (e.g. lowest y with largest x)
        for i in 0..=imax {
            if ps[i].y < b.y {
                if ps[i].x > b.x {
                    b = ps[i].clone();
                    j = i;
                }
            }
        }

        //--- get neighboring vertices (don't need to be on hull)
        let a = if j == 0 { ps[imax] } else { ps[j-1].clone() }; // prev
        let c = if j == imax { ps[0].clone() } else { ps[j+1].clone() }; // next

        (b.x - a.x)*(c.y - a.y) - (c.x - a.x)*(b.y - a.y) < 0.0
    }

    /// ensure our vertices are ordered clockwise
    /// TODO = also check/reverse interiors
    pub fn make_clockwise (&mut self) {
        if !self.is_clockwise() {
            let pts: Vec<Coord<f64>> = self.0.exterior().points().rev().map(|p| p.0.clone()).collect();
            let new_ext = LineString::new( pts);
            let new_poly = Polygon::new( new_ext, Vec::with_capacity(0));
            self.0 = new_poly;
        }
    }
}

impl SerializeTrait for GeoPolygon {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error> where S: Serializer {
        if self.has_interiors() {
            let mut state = serializer.serialize_struct("GeoPolygon", 2)?;
            state.serialize_field("exterior", &self.as_exterior_geo_points())?;
            state.serialize_field("interiors", &self.as_interior_geo_points())?;
            state.end()
        } else {
            let mut state = serializer.serialize_struct("GeoPolygon", 1)?;
            state.serialize_field("exterior", &self.as_exterior_geo_points())?;
            state.end()
        }
    }
}

impl_deserialize_struct!{ GeoPolygon::from_geo_points(exterior,interiors = Vec::new()) }

/// corresponds to main.js GeoPolygon: `{"exterior":[{"lon":..,"lat":..},..], "interiors":[[{"lon":..,"lat":..},..],..]}`.
/// As with serde serialization `interiors` is only written if there are interior rings
impl JsonWritable for GeoPolygon {
    fn write_json_to (&self, w: &mut JsonWriter) {
        w.write_object( |w| {
            w.write_array_field("exterior", |w| {
                for p in self.0.exterior().points() { GeoPoint::from_point(p).write_json_to(w); }
            });
            if self.has_interiors() {
                w.write_array_field("interiors", |w| {
                    for ring in self.0.interiors() {
                        w.write_array( |w| {
                            for p in ring.points() { GeoPoint::from_point(p).write_json_to(w); }
                        });
                    }
                });
            }
        })
    }
}

/* #endregion GeoPolygon */


//--- specialized types that don't map to GeoJSON

/* #region GeoPoint3 ***********************************************************************************************/

/// 3 dimensional point given by longitude, latitude and altitude above ellipsoid surface
/// note this is not supported bu the `geo` crate and hence we need a different representation. Since
/// this type is probably used in computations involving ECEF transformation we chose the `nav_types`
/// implementation as the underlying basis
#[derive(Debug,Clone,Copy,PartialEq, Archive,RkyvSerialize,RkyvDeserialize)]
#[rkyv(compare(PartialEq),derive(Debug))]
pub struct GeoPoint3 {
    #[rkyv( with = PointAsXY)]
    point: Point,
    alt: f64
}

impl GeoPoint3 {
    pub fn from_lon_lat_alt(lon: Longitude, lat: Latitude, alt: Length) -> Self {
        GeoPoint3 {
            point: Point::new( lon.degrees(), lat.degrees()),
            alt: alt.get::<meter>()
        }
    }

    pub fn from_lon_lat_degrees_alt_meters (lon: f64, lat: f64, alt: f64) -> Self {
        GeoPoint3 {
            point: Point::new( lon, lat),
            alt
        }
    }

    pub fn from_lon_lat_degrees_alt_ft (lon: f64, lat: f64, alt: f64) -> Self {
        GeoPoint3 {
            point: Point::new( lon, lat),
            alt: Length::new::<foot>(alt).get::<meter>()
        }
    }

    pub fn from_point_alt_meters (point: Point, alt: f64) -> Self {
        GeoPoint3 { point, alt }
    }

    #[inline] pub fn longitude(&self) -> Longitude { Longitude::from_degrees( self.point.x()) }
    #[inline] pub fn latitude(&self) -> Latitude { Latitude::from_degrees( self.point.y()) }
    #[inline] pub fn altitude(&self) -> Length { Length::new::<meter>(self.alt) }

    #[inline] pub fn longitude_degrees(&self) -> f64 { self.point.x() }
    #[inline] pub fn latitude_degrees(&self) -> f64 { self.point.y() }
    #[inline] pub fn altitude_meters(&self) -> f64 { self.alt }

    pub fn set_altitude_meters (&mut self, alt: f64) { self.alt = alt; }
    pub fn set_altitude (&mut self, alt: Length) { self.alt = alt.get::<meter>(); }

    #[inline] pub fn to_cartographic (&self)->Cartographic {
        Cartographic::from_degrees( self.longitude_degrees(), self.latitude_degrees(), self.altitude_meters())
    }

    #[inline] pub fn to_cartesian3 (&self)->Cartesian3 { Cartesian3::from( self.to_cartographic()) }

    pub fn bearing_from (&self, prev: &GeoPoint3)->Angle360 {
        let cp1 = prev.to_cartographic();
        let cp2 = self.to_cartographic();
        Angle360::from_radians( cp2.bearing_from(&cp1))
    }

    pub fn as_geo_point (&self)->GeoPoint {
        GeoPoint::from_lon_lat_degrees( self.longitude_degrees(), self.latitude_degrees())
    }
}

impl fmt::Display for GeoPoint3 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{:.5},{:.5},{:.0}m]", self.longitude_degrees(),self.latitude_degrees(), self.altitude_meters())
    }
}

impl JsonWritable for GeoPoint3 {
    fn write_json_to (&self, w: &mut JsonWriter) {
        w.write_object( |w| {
            w.write_f64_field("lon", self.longitude_degrees(), NumFormat::Fp5);
            w.write_f64_field("lat", self.latitude_degrees(), NumFormat::Fp5);
            w.write_f64_field("alt", self.alt, NumFormat::Fp1);
        })
    }
}

// nav_types conversions

impl From<ECEF<f64>> for GeoPoint3 {
    fn from (ecef: ECEF<f64>) -> Self {
        let wgs84: WGS84<f64> = ecef.into();
        GeoPoint3 {
            point: Point::new( wgs84.longitude_degrees(), wgs84.latitude_degrees()),
            alt: wgs84.altitude()
        }
    }
}

impl From<WGS84<f64>> for GeoPoint3 {
    fn from (wgs84: WGS84<f64>) -> Self {
        GeoPoint3 {
            point: Point::new( wgs84.longitude_degrees(), wgs84.latitude_degrees()),
            alt: wgs84.altitude()
        }
    }
}


impl SerializeTrait for GeoPoint3 {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error> where S: Serializer {
        let mut state = serializer.serialize_struct("GeoPoint3", 3)?;
        state.serialize_field("lon", &self.longitude_degrees())?;
        state.serialize_field("lat", &self.latitude_degrees())?;
        state.serialize_field("alt", &self.altitude_meters())?;
        state.end()
    }
}

impl_deserialize_struct!{ GeoPoint3::from_lon_lat_degrees_alt_meters(
    lon | longitude | x,
    lat | latitude | y,
    alt | altitude | z
)}

/* #endregion GeoPoint3 */

/* #region DatedGeoPoint3 ***********************************************************************************************/

#[derive(Debug,Clone,Copy,PartialEq)]
pub struct GeoPoint4 {
    pub location: GeoPoint3,
    pub date: EpochMillis  // msec is enough precision and saves us 4 bytes. More importantly it makes GeoPoint4 arrays dense
}

impl GeoPoint4 {
    pub fn from_geo3_epoch (loc: GeoPoint3, date: EpochMillis)-> Self {
        GeoPoint4{ location: loc, date }
    }

    pub fn from_lon_lat_alt_epoch (lon: Longitude, lat: Latitude, alt: Length, date: EpochMillis)->Self {
        GeoPoint4{ location: GeoPoint3::from_lon_lat_alt(lon, lat, alt), date }
    }

    pub fn from_lon_lat_degrees_alt_meters_epoch_millis (lon_deg: f64, lat_deg: f64, alt_m: f64, epoch_millis: i64) -> Self {
        GeoPoint4{ location: GeoPoint3::from_lon_lat_degrees_alt_meters( lon_deg, lat_deg, alt_m), date: EpochMillis::new(epoch_millis) }
    }

    #[inline] pub fn longitude(&self) -> Longitude { Longitude::from_degrees( self.location.longitude_degrees()) }
    #[inline] pub fn latitude(&self) -> Latitude { Latitude::from_degrees( self.location.latitude_degrees()) }
    #[inline] pub fn altitude(&self) -> Length { self.location.altitude() }
    #[inline] pub fn epoch_millis(&self) ->EpochMillis { self.date }
}

impl Dated for GeoPoint4 {
    fn date (&self)->DateTime<Utc> { self.date.into() }
}


impl SerializeTrait for GeoPoint4 {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error> where S: Serializer {
        let mut state = serializer.serialize_struct("GeoPoint4", 4)?;
        state.serialize_field( "lon", &self.location.longitude_degrees())?;
        state.serialize_field( "lat", &self.location.latitude_degrees())?;
        state.serialize_field( "alt", &self.location.altitude())?;
        state.serialize_field( "date", &self.date)?;
        state.end()
    }
}

impl_deserialize_struct!{ GeoPoint4::from_lon_lat_degrees_alt_meters_epoch_millis(
    lon | longitude | x,
    lat | latitude | y,
    alt | altitude | z,
    date | time | t
)}

/* #endregion GeoPoint4 */

/* #region GeoLineString4 ************************************************************************************************/

/// this can serve as a simple trajectory but is not the most space efficient way to store or serialize
#[derive(Debug,Clone)]
pub struct GeoLineString4(Vec<GeoPoint4>);

impl GeoLineString4 {
    pub fn from_geo_points4( ps: Vec<GeoPoint4>) -> Self {
        GeoLineString4( ps)
    }

    pub fn as_geo_points4 (&self)->Vec<GeoPoint4> {
        self.0.clone()
    }

    pub fn coords_count(&self)->usize { self.0.len() }
}

impl SerializeTrait for GeoLineString4 {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error> where S: Serializer {
        let mut state = serializer.serialize_struct("GeoLineString4", 1)?;
        state.serialize_field("points4", &self.0)?;
        state.end()
    }
}
impl_deserialize_struct!{ GeoLineString4::from_geo_points4( points4) }

/* #endregion GeoLineString4 */

/* #region rkyv support */

pub struct PointAsXY;

#[derive(Archive, RkyvSerialize, RkyvDeserialize, Debug, PartialEq, bytecheck::CheckBytes)]
#[repr(C)]
pub struct ArchivedGeoPoint {
    pub x: f64,
    pub y: f64,
}

// Note - ArchivedGeoPoint is #[repr(C)] with only f64 fields so its layout is stable and well-defined across all targets.
unsafe impl rkyv::Portable for ArchivedGeoPoint {}

impl PartialEq<Point<f64>> for ArchivedGeoPoint {
    fn eq(&self, other: &Point<f64>) -> bool {
        self.x == other.x() && self.y == other.y()
    }
}

impl PartialEq<ArchivedGeoPoint> for Point<f64> {
    fn eq(&self, other: &ArchivedGeoPoint) -> bool {
        self.x() == other.x && self.y() == other.y
    }
}

impl ArchiveWith<Point<f64>> for PointAsXY {
    type Archived = ArchivedGeoPoint;
    type Resolver = ();

    fn resolve_with( field: &Point<f64>, _resolver: Self::Resolver, out: Place<ArchivedGeoPoint>) {
        unsafe {
            out.ptr().write( ArchivedGeoPoint { x: field.x(), y: field.y() });
        }
    }
}

impl<S: rkyv::rancor::Fallible + ?Sized> SerializeWith<Point<f64>, S> for PointAsXY {
    fn serialize_with( _field: &Point<f64>, _serializer: &mut S) -> Result<Self::Resolver, S::Error> {
        Ok(())
    }
}

impl<D: rkyv::rancor::Fallible + ?Sized> DeserializeWith<ArchivedGeoPoint, Point<f64>, D> for PointAsXY {
    fn deserialize_with (archived: &ArchivedGeoPoint,_deserializer: &mut D,) -> Result<Point<f64>, D::Error> {
        Ok(Point::new(archived.x, archived.y))
    }
}

/* #endregion rkyv support */
