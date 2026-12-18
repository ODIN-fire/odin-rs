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

//! value types of shared items.
//!
//! Shared item values are stored as JSON text together with a type name. Type names of the built-in types match the
//! client side data model (`main.js`). Values of known types are checked when they are stored, values of unknown types
//! only have to be valid JSON (this allows clients to share their own types). Other crates can register additional
//! Rust types with [`register_value_type`].
//!
//! For geospatial values we also store the (lon/lat degrees) bounding box so that queries can be constrained by area.

use std::{collections::HashMap, sync::{LazyLock, RwLock}};
use serde::{Serialize, Deserialize, de::DeserializeOwned};
use serde_json::Value;
use odin_common::geo::{GeoPoint, GeoPoint3, GeoLine, GeoLineString, GeoRect, GeoPolygon, GeoCircle, GeoEllipse};
use crate::errors::{OdinShareError, Result};

/// lon/lat bounding box in degrees
#[derive(Debug,Clone,Copy,PartialEq,Serialize,Deserialize)]
pub struct GeoBounds {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}

impl GeoBounds {
    pub fn new (west: f64, south: f64, east: f64, north: f64)->Self { GeoBounds { west, south, east, north } }

    pub fn from_point (lon: f64, lat: f64)->Self { GeoBounds { west: lon, south: lat, east: lon, north: lat } }

    pub fn from_rect (r: &GeoRect)->Self {
        let [west,south,east,north] = r.to_wsen_degrees();
        GeoBounds { west, south, east, north }
    }

    pub fn to_rect (&self)->GeoRect { GeoRect::from_wsen_degrees( self.west, self.south, self.east, self.north) }

    pub fn extend (&mut self, other: &GeoBounds) {
        self.west = self.west.min( other.west);
        self.south = self.south.min( other.south);
        self.east = self.east.max( other.east);
        self.north = self.north.max( other.north);
    }

    pub fn intersects (&self, other: &GeoBounds)->bool {
        self.west <= other.east && self.east >= other.west && self.south <= other.north && self.north >= other.south
    }

    /// bounds of a circle with given center (degrees) and radius (meters), using a spherical approximation
    pub fn around (lon: f64, lat: f64, radius: f64)->Self {
        let dlat = radius / 111_320.0;
        let dlon = dlat / lat.to_radians().cos().abs().max( 1e-6);
        GeoBounds { west: lon - dlon, south: (lat - dlat).max(-90.0), east: lon + dlon, north: (lat + dlat).min(90.0) }
    }
}

/// Rust types that can be stored as shared item values
pub trait ShareValue: Serialize + DeserializeOwned + Send + Sync + 'static {
    /// the type name as stored in the database and used by clients
    const TYPE_NAME: &'static str;
}

macro_rules! impl_share_value {
    ( $( $t:ty => $name:literal ),* ) => {
        $( impl ShareValue for $t { const TYPE_NAME: &'static str = $name; } )*
    }
}

impl_share_value! {
    GeoPoint => "GeoPoint",
    GeoPoint3 => "GeoPoint3",
    GeoLine => "GeoLine",
    GeoLineString => "GeoLineString",
    GeoRect => "GeoRect",
    GeoPolygon => "GeoPolygon",
    GeoCircle => "GeoCircle",
    GeoEllipse => "GeoEllipse",
    i64 => "I64",
    f64 => "F64",
    bool => "Bool",
    String => "String",
    Value => "Json"
}

/// type names of built-in value types
pub const BUILTIN_TYPES: &[&str] = &[
    "GeoPoint", "GeoPoint3", "GeoLine", "GeoLineString", "GeoRect", "GeoPolygon", "GeoCircle", "GeoEllipse",
    "I64", "F64", "Bool", "String", "Json"
];

/// is this a type that has a geographic location (which is stored as bounds)
pub fn is_geo_type (type_name: &str)->bool { type_name.starts_with("Geo") }

type CheckFn = fn(&Value)->std::result::Result<(),String>;

fn check_as<T: DeserializeOwned> (v: &Value)->std::result::Result<(),String> {
    T::deserialize( v).map( |_| ()).map_err( |e| e.to_string())
}

static VALUE_TYPES: LazyLock<RwLock<HashMap<String,CheckFn>>> = LazyLock::new( || {
    let mut map: HashMap<String,CheckFn> = HashMap::new();
    map.insert( GeoPoint::TYPE_NAME.into(), check_as::<GeoPoint>);
    map.insert( GeoPoint3::TYPE_NAME.into(), check_as::<GeoPoint3>);
    map.insert( GeoLine::TYPE_NAME.into(), check_as::<GeoLine>);
    map.insert( GeoLineString::TYPE_NAME.into(), check_as::<GeoLineString>);
    map.insert( GeoRect::TYPE_NAME.into(), check_as::<GeoRect>);
    map.insert( GeoPolygon::TYPE_NAME.into(), check_as::<GeoPolygon>);
    map.insert( GeoCircle::TYPE_NAME.into(), check_as::<GeoCircle>);
    map.insert( GeoEllipse::TYPE_NAME.into(), check_as::<GeoEllipse>);
    map.insert( i64::TYPE_NAME.into(), check_as::<i64>);
    map.insert( f64::TYPE_NAME.into(), check_as::<f64>);
    map.insert( bool::TYPE_NAME.into(), check_as::<bool>);
    map.insert( String::TYPE_NAME.into(), check_as::<String>);
    map.insert( Value::TYPE_NAME.into(), |_| Ok(()));
    RwLock::new( map)
});

/// register a Rust type so that values with its type name are checked when they are stored
pub fn register_value_type<T: ShareValue> () {
    VALUE_TYPES.write().unwrap().insert( T::TYPE_NAME.to_string(), check_as::<T>);
}

/// is `type_name` a built-in or registered Rust type
pub fn is_known_type (type_name: &str)->bool {
    VALUE_TYPES.read().unwrap().contains_key( type_name)
}

/// check type name and value of an item to be stored, returning the geographic bounds of the value (if it has any)
pub fn check_value (type_name: &str, value: &Value)->Result<Option<GeoBounds>> {
    if type_name.is_empty() || !type_name.chars().all( |c| c.is_ascii_alphanumeric() || c == '_' || c == '.') {
        return Err( OdinShareError::InvalidValue( format!("invalid type name '{type_name}'")))
    }
    let check = VALUE_TYPES.read().unwrap().get( type_name).copied();
    if let Some(check) = check {
        check( value).map_err( |e| OdinShareError::InvalidValue( format!("not a valid {type_name} value: {e}")))?;
    }
    Ok( if is_geo_type( type_name) { json_bounds( value) } else { None })
}

/// compute the bounds of a JSON value from its (nested) `lon`/`lat` and `west`/`south`/`east`/`north` properties.
/// `radius`, `semiMajor` (meters) extend point bounds. This works for all built-in geo types and for client types that
/// follow the same conventions
pub fn json_bounds (value: &Value)->Option<GeoBounds> {
    let mut bounds: Option<GeoBounds> = None;
    collect_bounds( value, &mut bounds);
    bounds
}

fn collect_bounds (value: &Value, bounds: &mut Option<GeoBounds>) {
    let mut add = |b: GeoBounds| match bounds {
        Some(bb) => bb.extend( &b),
        None => *bounds = Some(b)
    };

    match value {
        Value::Object(o) => {
            let num = |k: &str| o.get(k).and_then( |v| v.as_f64());
            if let (Some(lon), Some(lat)) = (num("lon"), num("lat")) {
                match num("radius").or_else( || num("semiMajor")) {
                    Some(r) => add( GeoBounds::around( lon, lat, r)),
                    None => add( GeoBounds::from_point( lon, lat))
                }
            } else if let (Some(w), Some(s), Some(e), Some(n)) = (num("west"), num("south"), num("east"), num("north")) {
                add( GeoBounds::new( w, s, e, n))
            } else {
                for v in o.values() { collect_bounds( v, bounds) }
            }
        }
        Value::Array(a) => for v in a { collect_bounds( v, bounds) },
        _ => {}
    }
}
