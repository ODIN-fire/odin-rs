/*
 * Copyright 2026 Peter Mehlitz
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *    http://apache.org
 *
 * Unless required by applicable law or agreed to in writing, software distributed under
 * the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND,
 * either express or implied. See the License for the specific language governing permissions
 * and limitations under the License.
 */

//! Sentinel-2 specific functions to retrieve the true color (TCI) tiles of an [`Overpass`].
//!
//! We use the Level-2A Cloud Optimized GeoTIFFs in the public (no credentials) Element84 AWS bucket
//! `s3://sentinel-cogs/sentinel-s2-l2a-cogs/{utm-zone}/{lat-band}/{square}/{yyyy}/{m}/{item-id}/TCI.tif`, which are
//! cataloged by the Earth Search STAC API (collection `sentinel-2-l2a`, asset `visual`). The STAC search for the
//! overpass time window and satellite platform gives us the actual tiles of the overpass (including partial tiles at
//! the swath edges), i.e. we don't need the tiling grid for retrieval.
//!
//! Tiles are usually available 3-7 hours after acquisition.

use chrono::Duration;
use async_trait::async_trait;
use reqwest::Client;
use crate::{
    Overpass,
    copernicus::{TileKdTree, get_swath_tiles, load_kdtree},
    errors::{Result, OdinOrbitalError, op_failed},
    mosaic::MosaicTileSource,
    mosaic_actor::MosaicSource,
    stac::{StacItem, StacSearch, search_items}
};

/// public STAC API that catalogs the Sentinel-2 L2A COGs on AWS
pub const EARTH_SEARCH_URL: &str = "https://earth-search.aws.element84.com/v1";

pub const S2_L2A_COLLECTION: &str = "sentinel-2-l2a";

/// STAC asset name of the true color image (TCI.tif - 10m, 8 bit RGB, nodata=0)
pub const TCI_ASSET: &str = "visual";

/// resolution of TCI images in meters
pub const TCI_RES_M: f64 = 10.0;

/// time margin we add to the overpass window for the STAC search (tile times are datastrip sensing times)
const TIME_MARGIN_SECS: i64 = 120;

/// the STAC platform name for a Sentinel-2 NORAD catalog number
pub fn platform_for_sat_id (sat_id: u32)->Option<&'static str> {
    match sat_id {
        40697 => Some("sentinel-2a"),
        42063 => Some("sentinel-2b"),
        60989 => Some("sentinel-2c"),
        _ => None
    }
}

/// get the STAC items (tiles) of the given Sentinel-2 overpass. If `bbox` is set it is used instead of the overpass
/// swath bounding box (e.g. to restrict retrieval to an area of interest)
pub async fn get_overpass_items (client: &Client, overpass: &Overpass, bbox: Option<[f64;4]>)->Result<Vec<StacItem>> {
    let platform = platform_for_sat_id( overpass.sat_id).ok_or_else( || op_failed!("not a Sentinel-2 satellite: {}", overpass.sat_id))?;
    let bbox = bbox.or_else( || overpass.swath_bbox());
    let margin = Duration::seconds( TIME_MARGIN_SECS);

    let search = StacSearch::new( S2_L2A_COLLECTION, bbox, overpass.start - margin, overpass.end + margin)
        .with_property_eq( "platform", platform);

    let mut items = search_items( client, EARTH_SEARCH_URL, &search).await?;
    items.sort_by( |a,b| a.id.cmp( &b.id));
    Ok(items)
}

/// the MGRS tile id of a STAC item, e.g. "10SEG" (from the `grid:code` property "MGRS-10SEG")
pub fn mgrs_tile (item: &StacItem)->Option<&str> {
    item.property_str("grid:code").and_then( |s| s.strip_prefix("MGRS-"))
}

/// the percentage of nodata pixels in a STAC item (100 if unknown)
pub fn nodata_percentage (item: &StacItem)->f64 {
    item.property_f64("s2:nodata_pixel_percentage").unwrap_or(100.0)
}

/// mosaic sources (TCI assets) for the given STAC items. Items without TCI assets are ignored
pub fn tci_sources (items: &[StacItem])->Vec<MosaicTileSource> {
    items.iter().filter_map( |item| {
        item.asset_href( TCI_ASSET).map( |url| MosaicTileSource { id: item.id.clone(), url: url.to_string() })
    }).collect()
}

fn sat_prefix (sat_id: u32)->&'static str {
    match sat_id { 40697 => "S2A", 42063 => "S2B", 60989 => "S2C", _ => "S2" }
}

/// name of the mosaic (directory) for a Sentinel-2 overpass, e.g. "S2B_2026-11-19_1628"
pub fn mosaic_name (overpass: &Overpass)->String {
    format!("{}_{}", sat_prefix( overpass.sat_id), overpass.start.format("%Y-%m-%d_%H%M"))
}

/// sample point spacing (km) to estimate the tiles of an overpass swath (see [`get_swath_tiles`])
pub const EXPECTED_TILES_STEP_KM: f64 = 10.0;

/// the [`MosaicSource`] for Sentinel-2 true color (TCI) mosaics
pub struct Sentinel2MosaicSource {
    kdtree: TileKdTree,
}

impl Sentinel2MosaicSource {
    /// this loads the Sentinel-2 tiling kd-tree (`s2a-tiles.rkyv` in the odin_orbital data dir)
    pub fn new ()->Result<Self> {
        let kdtree = load_kdtree().map_err( |e| op_failed!("failed to load Sentinel-2 tile kd-tree: {e}"))?;
        Ok( Sentinel2MosaicSource { kdtree })
    }
}

#[async_trait]
impl MosaicSource for Sentinel2MosaicSource {
    fn name (&self)->&str { "sentinel2" }

    fn handles (&self, sat_id: u32)->bool { platform_for_sat_id( sat_id).is_some() }

    fn has_data (&self, overpass: &Overpass)->bool { overpass.is_descending() } // MSI only acquires during daytime

    fn mosaic_name (&self, overpass: &Overpass)->String { mosaic_name( overpass) }

    fn mosaic_title (&self, overpass: &Overpass)->String {
        format!("{} true color {}", sat_prefix( overpass.sat_id), overpass.start.format("%Y-%m-%d %H:%MZ"))
    }

    fn res_m (&self)->f64 { TCI_RES_M }

    fn expected_tiles (&self, overpass: &Overpass, bbox: Option<[f64;4]>)->Option<usize> {
        let n = get_swath_tiles( &self.kdtree, overpass, bbox, EXPECTED_TILES_STEP_KM).len();
        if n > 0 { Some(n) } else { None }
    }

    async fn get_tile_sources (&self, client: &Client, overpass: &Overpass, bbox: Option<[f64;4]>)->Result<Vec<MosaicTileSource>> {
        let items = get_overpass_items( client, overpass, bbox).await?;
        Ok( tci_sources( &items))
    }
}
