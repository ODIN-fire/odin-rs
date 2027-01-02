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

//! product independent support for the Copernicus [Sentinel-3](https://sentiwiki.copernicus.eu/web/s3-mission)
//! satellites (S3A, S3B, S3C), which carry the SLSTR (Sea and Land Surface Temperature Radiometer) and OLCI (Ocean
//! and Land Colour Instrument) instruments.
//!
//! Unlike Sentinel-2 (MGRS tiles) Sentinel-3 products are distributed as along-track *granules* in sensor geometry,
//! each covering ~3min of sensing time (~1300km along track) and the full instrument swath. All data products (SLSTR
//! fire radiative power, OLCI/SLSTR radiances for true color mosaics etc.) therefore share the same discovery
//! mechanism: query the CDSE catalog for the granules of a given product type and timeliness that overlap with the
//! time interval of an [`Overpass`] and intersect its swath (or a configured area of interest).
//!
//! Product names follow the pattern
//! `<platform>_<product type>_<start>_<end>_<creation>_<duration>_<cycle>_<rel.orbit>_<frame>_<centre>_<platform>_<timeliness>_<baseline>.SEN3`,
//! e.g. `S3A_SL_2_FRP____20261209T025625_20261209T025925_20261209T034937_0179_147_118______MAR_O_NR_003.SEN3`

use odin_common::geo::GeoRect;
use std::collections::BTreeMap;
use chrono::{DateTime, TimeDelta, Utc};
use crate::{
    cdse::{CdseClient, CdseProduct, odata_datetime, odata_polygon},
    errors::{Result, OdinOrbitalError, op_failed},
    overpass::Overpass,
};

/// SLSTR level 2 fire radiative power product
pub const SLSTR_FRP: &str = "SL_2_FRP___";

/// OLCI level 1 full resolution (300m) radiance product (true color mosaics)
pub const OLCI_EFR: &str = "OL_1_EFR___";

/// product timeliness (as encoded in product names)
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum Timeliness {
    NearRealTime,   // "NR" - available within ~3h
    ShortTime,      // "ST" - within ~48h
    NonTimeCritical // "NT" - within ~1 month (reprocessed, highest quality)
}

impl Timeliness {
    pub fn code (&self)->&'static str {
        match self {
            Timeliness::NearRealTime => "NR",
            Timeliness::ShortTime => "ST",
            Timeliness::NonTimeCritical => "NT",
        }
    }
}

/// the product name platform prefix ("S3A", "S3B" or "S3C") for a NORAD catalog id
pub fn platform_for_sat_id (sat_id: u32)->Option<&'static str> {
    match sat_id {
        41335 => Some("S3A"),
        43437 => Some("S3B"),
        100690 => Some("S3C"),
        _ => None
    }
}

/// the product name prefix for a satellite and product type, e.g. "S3A_SL_2_FRP____" (product types are padded to
/// 11 characters and followed by a '_' separator)
pub fn product_name_prefix (sat_id: u32, product_type: &str)->Option<String> {
    platform_for_sat_id( sat_id).map( |p| format!("{p}_{product_type:_<11}_"))
}

/// the creation time part of a product name (used to pick the latest version of a granule)
fn product_creation (name: &str)->&str {
    name.get(48..63).unwrap_or("")
}

/// get the granules of a product type and timeliness that overlap with `overpass` (in time) and intersect with `bbox`
/// (or the overpass swath bounding box if not set). If there are several versions of the same
/// granule (same sensing start) we only keep the latest one. Result is ordered by sensing start time
pub async fn get_overpass_granules (cdse: &CdseClient, overpass: &Overpass, product_type: &str, timeliness: Timeliness,
                                    bbox: Option<&GeoRect>)->Result<Vec<CdseProduct>>
{
    let bbox = bbox.map( |r| r.to_wsen_degrees()).or_else( || overpass.swath_bbox()).ok_or_else( || op_failed!("overpass has no swath"))?;
    get_granules( cdse, overpass.sat_id, product_type, timeliness, overpass.start, overpass.end, &bbox).await
}

/// get the granules of a satellite, product type and timeliness that overlap with the time interval \[start,end\] and
/// intersect with `bbox` \[west,south,east,north\]. If there are several versions of the same granule (same sensing
/// start) we only keep the latest one. Result is ordered by sensing start time
pub async fn get_granules (cdse: &CdseClient, sat_id: u32, product_type: &str, timeliness: Timeliness,
                           start: DateTime<Utc>, end: DateTime<Utc>, bbox: &[f64;4])->Result<Vec<CdseProduct>>
{
    let prefix = product_name_prefix( sat_id, product_type).ok_or_else( || op_failed!("not a Sentinel-3 satellite: {sat_id}"))?;
    let filter = format!("startswith(Name,'{prefix}') and contains(Name,'_{}_') and ContentDate/Start lt {} and ContentDate/End gt {} and OData.CSC.Intersects(area={})",
                         timeliness.code(), odata_datetime( &end), odata_datetime( &start), odata_polygon( bbox));
    let products = cdse.query_products( &filter).await?;

    let mut granules: BTreeMap<DateTime<Utc>,CdseProduct> = BTreeMap::new();
    for p in products {
        match granules.get( &p.start()) {
            Some(other) if product_creation( &other.name) >= product_creation( &p.name) => {}
            _ => { granules.insert( p.start(), p); }
        }
    }
    Ok( granules.into_values().collect())
}

/// do the (sorted) `granules` cover the time interval \[start,end\] without gaps larger than `max_gap`
pub fn granules_cover (granules: &[CdseProduct], start: DateTime<Utc>, end: DateTime<Utc>, max_gap: TimeDelta)->bool {
    let mut t = start;
    for g in granules {
        if g.start() - t > max_gap { return false }
        if g.end() > t { t = g.end() }
        if t >= end { return true }
    }
    end - t <= max_gap
}
