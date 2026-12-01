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

//! product independent access to Sentinel-2 Level-1C (TOA reflectance) tiles of an [`Overpass`].
//!
//! This consists of three parts (see the "Sentinel-2 Data" section of the odin_orbital documentation for rationale):
//!
//! 1. **tile discovery** - which MGRS tiles belong to an overpass. Either from the public Copernicus Data Space (CDSE)
//!    OData catalog ([`get_cdse_overpass_tiles`], complete and available before the tiles are on AWS) or predicted by
//!    sampling the overpass swath with the tiling grid kd-tree ([`get_swath_tiles_with_margin`])
//! 2. **tile lookup** - an [`L1cSource`] resolves tile ids into the available [`L1cTile`]s of the overpass (a tile can
//!    have several datastrips that each cover part of it). This is the replaceable part - [`AwsL1cSource`] uses the
//!    public `s3://sentinel-s2-l1c` bucket, a CDSE source would use the `eodata` S3 endpoint with user credentials
//! 3. **band reading** - [`read_band`] reads (windows of) JPEG2000 band files through GDAL VSI paths, which is the
//!    same for all sources

use std::{collections::{BTreeSet,HashMap,HashSet}, sync::Arc};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use async_trait::async_trait;
use futures::{FutureExt, StreamExt, stream};
use lazy_static::lazy_static;
use regex::Regex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use odin_gdal::{Dataset, set_path_option};
use crate::{
    Overpass,
    errors::{Result, OdinOrbitalError, op_failed},
    sentinel2::platform_for_sat_id,
};

pub use crate::copernicus::get_swath_tiles_with_margin;

/// public CDSE OData catalog (no credentials required)
pub const CDSE_ODATA_URL: &str = "https://catalogue.dataspace.copernicus.eu/odata/v1/Products";

pub const AWS_L1C_BUCKET: &str = "sentinel-s2-l1c";
pub const AWS_L1C_REGION: &str = "eu-central-1";

/// L1C band file names (without extension)
pub mod band {
    pub const B02: &str = "B02"; // blue 10m
    pub const B03: &str = "B03"; // green 10m
    pub const B04: &str = "B04"; // red 10m
    pub const B08: &str = "B08"; // NIR 10m
    pub const B8A: &str = "B8A"; // narrow NIR 20m
    pub const B11: &str = "B11"; // SWIR1 1.61µm 20m
    pub const B12: &str = "B12"; // SWIR2 2.19µm 20m
    pub const TCI: &str = "TCI"; // true color 10m, 8bit RGB
    pub const PREVIEW: &str = "preview"; // true color preview (320m, 8bit RGB)
    /// ESA classification mask (60m, band 1: opaque clouds, band 2: cirrus, band 3: snow/ice), processing baseline >= 04.00
    pub const CLOUD_MASK: &str = "qi/CLASSI_B00";
}

/// L1C digital numbers are reflectance * QUANTIFICATION_VALUE (+ offset since processing baseline 04.00)
pub const QUANTIFICATION_VALUE: f32 = 10000.0;

/// L1C DN value for nodata pixels
pub const NODATA_DN: u16 = 0;

/// L1C DN value for saturated pixels
pub const SATURATED_DN: u16 = 65535;

/// time margin around the overpass window for tile timestamps
const TIME_MARGIN_SECS: i64 = 120;

/// how far before the overpass start a datatake (CDSE `ContentDate`) can start. Datatakes can be much longer than
/// regional overpasses but this has to be less than the orbit period (~100min) to not include the previous orbit
const MAX_DATATAKE_LEAD_MINUTES: i64 = 85;

/// max number of concurrent requests for tile lookup
const MAX_CONCURRENT_REQUESTS: usize = 16;

lazy_static! {
    static ref TILE_RE: Regex = Regex::new( r"^(\d{1,2})([C-X])([A-Z]{2})$").unwrap();
    static ref PRODUCT_TILE_RE: Regex = Regex::new( r"_T(\d{2}[C-X][A-Z]{2})_").unwrap();
    static ref BASELINE_RE: Regex = Regex::new( r"_N(\d{4})_").unwrap();
    static ref S3_PREFIX_RE: Regex = Regex::new( r"<CommonPrefixes><Prefix>([^<]+/(\d+)/)</Prefix>").unwrap();
}

/// split an MGRS tile id (e.g. "11SKR" or "1CCV") into (utm zone, latitude band, grid square)
pub fn split_tile_id (tile_id: &str)->Option<(u8, char, &str)> {
    let caps = TILE_RE.captures( tile_id)?;
    let zone: u8 = caps.get(1)?.as_str().parse().ok()?;
    let lat_band = caps.get(2)?.as_str().chars().next()?;
    Some( (zone, lat_band, caps.get(3)?.as_str()))
}

/// the tile id of a Sentinel-2 product name, e.g. "11SKR" for "S2C_MSIL1C_20261126T184721_N0513_R070_T11SKR_20261126T202556"
pub fn product_tile_id (product_name: &str)->Option<&str> {
    PRODUCT_TILE_RE.captures( product_name).and_then( |c| c.get(1)).map( |m| m.as_str())
}

/// processing baseline of a Sentinel-2 product name (e.g. 513 for "..._N0513_...")
pub fn processing_baseline (product_name: &str)->Option<u32> {
    BASELINE_RE.captures( product_name).and_then( |c| c.get(1)).and_then( |m| m.as_str().parse().ok())
}

/// the product name prefix (e.g. "S2C_MSIL1C_") for a Sentinel-2 NORAD catalog number
pub fn l1c_product_prefix (sat_id: u32)->Option<String> {
    platform_for_sat_id( sat_id).map( |p| format!("S2{}_MSIL1C_", p.chars().last().unwrap_or('A').to_ascii_uppercase()))
}

/// a (part of a) Level-1C tile acquired during an overpass. Tiles can be split into several datastrips (`seq`), each
/// covering part of the tile
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct L1cTile {
    pub tile_id: String,       // MGRS tile id, e.g. "11SKR"
    pub date: NaiveDate,
    pub seq: u32,              // datastrip sequence number within the date
    pub timestamp: DateTime<Utc>,
    pub data_coverage: f64,    // percentage of the tile covered by data
    pub cloud_coverage: f64,   // percentage of cloudy pixels
    pub product_name: String,
    pub path: String,          // source specific path of the tile directory
}

impl L1cTile {
    /// unique id of this tile part, e.g. "S2C_11SKR_20261126_0"
    pub fn id (&self)->String {
        let sat = self.product_name.get(0..3).unwrap_or("S2");
        format!("{}_{}_{}_{}", sat, self.tile_id, self.date.format("%Y%m%d"), self.seq)
    }

    /// reflectance offset of DN values (-1000 since processing baseline 04.00, i.e. reflectance = (DN - 1000) / 10000)
    pub fn radio_offset (&self)->f32 {
        match processing_baseline( &self.product_name) { Some(n) if n >= 400 => -1000.0, _ => 0.0 }
    }

    /// convert a DN value into TOA reflectance. Returns None for nodata. Saturated pixels are returned as reflectance
    /// (> 5.0), callers should check [`SATURATED_DN`] if they need to distinguish them
    /// Note this parses the product name - use [`L1cTile::reflectance_fn`] for per-pixel conversion
    pub fn reflectance (&self, dn: u16)->Option<f32> {
        dn_to_reflectance( dn, self.radio_offset())
    }

    /// a DN-to-reflectance conversion function for this tile that is cheap enough to be called for each pixel
    pub fn reflectance_fn (&self)->impl Fn(u16)->Option<f32> + Copy + Send + Sync {
        let offset = self.radio_offset();
        move |dn| dn_to_reflectance( dn, offset)
    }
}

#[inline]
fn dn_to_reflectance (dn: u16, offset: f32)->Option<f32> {
    if dn == NODATA_DN { None } else { Some( (dn as f32 + offset) / QUANTIFICATION_VALUE) }
}

/// the replaceable source of L1C tiles
#[async_trait]
pub trait L1cSource: Send + Sync {
    fn name (&self)->&str;

    /// resolve the given tile ids into the available tiles (all datastrips) that belong to `overpass`. Tile ids that
    /// are not (yet) available are omitted, i.e. this can be called repeatedly while tiles come in
    async fn get_tiles (&self, client: &Client, overpass: &Overpass, tile_ids: &[String])->Result<Vec<L1cTile>>;

    /// the GDAL (VSI) path of a band file (e.g. [`band::B12`]) of a tile. This is used for partial (windowed) reads
    fn band_path (&self, tile: &L1cTile, band: &str)->String;

    /// download a whole band file. This is much faster than reading the whole file through GDAL range requests,
    /// i.e. it should be used if most of a band is needed (the data can be accessed with [`MemBand`])
    async fn download_band (&self, client: &Client, tile: &L1cTile, band: &str)->Result<Vec<u8>>;

    /// public (no credentials) HTTP URL of a band file, None if the source requires authentication
    fn band_url (&self, tile: &L1cTile, band: &str)->Option<String>;
}

/// estimate the haze (dark) values of a true color preview (e.g. [`band::PREVIEW`]) as the 0.5 percentile per
/// channel of all valid pixels. Returns None if there are not enough valid pixels. This is a blocking call
pub fn estimate_dark_values (tile: &L1cTile, preview_data: Vec<u8>)->Result<Option<[u8;3]>> {
    let mem = MemBand::new( tile, band::PREVIEW, preview_data)?;
    let ds = Dataset::open( &mem.path).map_err( |e| op_failed!("failed to open preview of {}: {e}", tile.id()))?;
    let (w, h) = ds.raster_size();
    if ds.raster_count() < 3 { return Ok(None) }
    let mut chans: Vec<Vec<u8>> = Vec::with_capacity(3);
    for b in 1..=3 {
        let buf = ds.rasterband(b)?.read_as::<u8>( (0,0), (w,h), (w,h), None)?;
        chans.push( buf.into_shape_and_vec().1);
    }
    let mut hist = [[0usize;256];3];
    let mut n = 0usize;
    for i in 0..w*h {
        if chans[0][i] == 0 || chans[1][i] == 0 || chans[2][i] == 0 { continue } // nodata
        n += 1;
        for c in 0..3 { hist[c][ chans[c][i] as usize] += 1 }
    }
    if n < 1000 { return Ok(None) }
    let limit = n / 200; // 0.5 percentile
    let mut dark = [0u8;3];
    for c in 0..3 {
        let mut acc = 0;
        for v in 0..256 { acc += hist[c][v]; if acc > limit { dark[c] = v as u8; break } }
    }
    Ok( Some(dark))
}

/// a band file held in the GDAL in-memory file system (/vsimem/), which is removed when this object is dropped
pub struct MemBand {
    pub path: String,
}

impl MemBand {
    pub fn new (tile: &L1cTile, band: &str, data: Vec<u8>)->Result<Self> {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add( 1, std::sync::atomic::Ordering::Relaxed);
        let path = format!("/vsimem/odin_orbital/{}_{}_{n}.jp2", tile.id(), band.replace('/', "_"));
        odin_gdal::gdal::vsi::create_mem_file( &path, data)?;
        Ok( MemBand { path })
    }
}

impl Drop for MemBand {
    fn drop (&mut self) { let _ = odin_gdal::gdal::vsi::unlink_mem_file( &self.path); }
}

//--- AWS Open Data

/// the per tile `tileInfo.json` metadata of the AWS L1C bucket (we only parse what we need)
#[derive(Debug,Deserialize)]
#[serde(rename_all="camelCase")]
struct AwsTileInfo {
    timestamp: DateTime<Utc>,
    #[serde(default)] data_coverage_percentage: f64,
    #[serde(default)] cloudy_pixel_percentage: f64,
    product_name: String,
}

/// L1C tiles from the public (no credentials) AWS bucket `s3://sentinel-s2-l1c` (JPEG2000 band files in
/// `tiles/{zone}/{lat-band}/{square}/{yyyy}/{m}/{d}/{seq}/`)
pub struct AwsL1cSource {
    http_url: String,
    vsi_prefix: String,
}

impl AwsL1cSource {
    /// this sets the GDAL path specific options for anonymous access to the bucket
    pub fn new ()->Result<Self> {
        let vsi_prefix = format!("/vsis3/{AWS_L1C_BUCKET}/");
        for (k,v) in [("AWS_NO_SIGN_REQUEST","YES"), ("AWS_REGION",AWS_L1C_REGION), ("GDAL_DISABLE_READDIR_ON_OPEN","EMPTY_DIR")] {
            set_path_option( &vsi_prefix, k, v)?;
        }
        let http_url = format!("https://{AWS_L1C_BUCKET}.s3.{AWS_L1C_REGION}.amazonaws.com");
        Ok( AwsL1cSource { http_url, vsi_prefix })
    }

    /// the date prefix of a tile, e.g. "tiles/11/S/KR/2026/11/26/"
    pub fn date_prefix (tile_id: &str, date: &NaiveDate)->Option<String> {
        use chrono::Datelike;
        let (zone, lat_band, sq) = split_tile_id( tile_id)?;
        Some( format!("tiles/{zone}/{lat_band}/{sq}/{}/{}/{}/", date.year(), date.month(), date.day()))
    }

    /// list the datastrip directories (e.g. "tiles/11/S/MC/2026/11/26/1/") of a tile date prefix. This is one request
    async fn list_seq_dirs (&self, client: &Client, prefix: &str)->Result<Vec<(u32,String)>> {
        let url = format!("{}/?list-type=2&delimiter=/&prefix={prefix}", self.http_url);
        let body = String::from_utf8_lossy( &get_with_retry( client, &url).await?).into_owned();
        Ok( S3_PREFIX_RE.captures_iter( &body)
            .filter_map( |c| Some( (c.get(2)?.as_str().parse().ok()?, c.get(1)?.as_str().to_string())))
            .collect())
    }

    async fn get_tile_info (&self, client: &Client, dir: &str)->Result<AwsTileInfo> {
        let url = format!("{}/{dir}tileInfo.json", self.http_url);
        let data = get_with_retry( client, &url).await?;
        serde_json::from_slice( &data).map_err( |e| op_failed!("invalid {url}: {e}"))
    }

    async fn get_overpass_tiles_of (&self, client: &Client, tile_id: &str, dates: &[NaiveDate], t0: DateTime<Utc>, t1: DateTime<Utc>, product_prefix: Option<&str>)->Result<Vec<L1cTile>> {
        let mut tiles = Vec::new();
        for date in dates {
            let Some(prefix) = Self::date_prefix( tile_id, date) else { return Err( op_failed!("invalid tile id {tile_id}")) };
            for (seq, dir) in self.list_seq_dirs( client, &prefix).await? {
                let info = self.get_tile_info( client, &dir).await?;
                // check the satellite - other Sentinel-2 units can pass the same tile within minutes (e.g. S2A ~10min after S2B)
                let same_sat = product_prefix.map( |p| info.product_name.starts_with( p)).unwrap_or(true);
                if same_sat && info.timestamp >= t0 && info.timestamp <= t1 {
                    tiles.push( L1cTile {
                        tile_id: tile_id.to_string(), date: *date, seq, timestamp: info.timestamp,
                        data_coverage: info.data_coverage_percentage, cloud_coverage: info.cloudy_pixel_percentage,
                        product_name: info.product_name, path: dir.trim_end_matches('/').to_string()
                    });
                }
            }
        }
        Ok(tiles)
    }
}

#[async_trait]
impl L1cSource for AwsL1cSource {
    fn name (&self)->&str { "aws" }

    async fn get_tiles (&self, client: &Client, overpass: &Overpass, tile_ids: &[String])->Result<Vec<L1cTile>> {
        let margin = Duration::seconds( TIME_MARGIN_SECS);
        let (t0, t1) = (overpass.start - margin, overpass.end + margin);
        let dates: Vec<NaiveDate> = BTreeSet::from( [t0.date_naive(), t1.date_naive()]).into_iter().collect();

        // boxing the futures upfront avoids the higher-ranked lifetime problem of async_trait with stream closures
        let product_prefix = l1c_product_prefix( overpass.sat_id);
        let pp = product_prefix.as_deref();
        let futs: Vec<_> = tile_ids.iter().map( |tile_id| self.get_overpass_tiles_of( client, tile_id, &dates, t0, t1, pp).boxed()).collect();
        let results: Vec<Result<Vec<L1cTile>>> = stream::iter( futs).buffer_unordered( MAX_CONCURRENT_REQUESTS).collect().await;

        let mut tiles = Vec::new();
        for res in results {
            match res {
                Ok(ts) => tiles.extend( ts),
                Err(e) => return Err(e) // network errors are transient, caller retries the whole lookup
            }
        }
        tiles.sort_by( |a,b| a.tile_id.cmp( &b.tile_id).then( a.seq.cmp( &b.seq)));
        Ok(tiles)
    }

    fn band_path (&self, tile: &L1cTile, band: &str)->String {
        format!("{}{}/{band}.jp2", self.vsi_prefix, tile.path)
    }

    fn band_url (&self, tile: &L1cTile, band: &str)->Option<String> {
        Some( format!("{}/{}/{band}.jp2", self.http_url, tile.path))
    }

    async fn download_band (&self, client: &Client, tile: &L1cTile, band: &str)->Result<Vec<u8>> {
        let url = format!("{}/{}/{band}.jp2", self.http_url, tile.path);
        get_with_retry( client, &url).await
    }
}

/// max number of attempts for HTTP GET requests (transient connection errors are not uncommon for large downloads)
pub const MAX_ATTEMPTS: usize = 3;

/// GET `url` with up to [`MAX_ATTEMPTS`] attempts on connection errors and server errors (5xx)
pub async fn get_with_retry (client: &Client, url: &str)->Result<Vec<u8>> {
    let mut last_err = String::new();
    for attempt in 0..MAX_ATTEMPTS {
        if attempt > 0 { tokio::time::sleep( std::time::Duration::from_secs( 2 * attempt as u64)).await }
        match client.get( url).send().await {
            Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                Ok(bytes) => return Ok( bytes.to_vec()),
                Err(e) => last_err = e.to_string()
            },
            Ok(resp) if resp.status().is_server_error() => last_err = resp.status().to_string(),
            Ok(resp) => return Err( op_failed!("retrieving {url} failed: {}", resp.status())),
            Err(e) => last_err = e.to_string()
        }
    }
    Err( op_failed!("retrieving {url} failed after {MAX_ATTEMPTS} attempts: {last_err}"))
}

//--- tile discovery

#[derive(Debug,Deserialize)]
struct ODataResponse {
    value: Vec<ODataProduct>,
    #[serde(rename="@odata.nextLink")] next_link: Option<String>,
}

#[derive(Debug,Deserialize)]
#[serde(rename_all="PascalCase")]
struct ODataProduct {
    name: String,
}

/// a lon/lat bbox [west,south,east,north] as OData geography polygon
fn odata_polygon (b: &[f64;4])->String {
    format!("geography'SRID=4326;POLYGON(({w} {s},{e} {s},{e} {n},{w} {n},{w} {s}))'", w=b[0], s=b[1], e=b[2], n=b[3])
}

/// get the (sorted) tile ids of all L1C products of `overpass` from the public CDSE catalog. If `bbox` is set it is
/// used instead of the overpass swath bounding box. Products are published on CDSE before they appear on AWS,
/// i.e. this can be used as the expected tile set for any [`L1cSource`]
pub async fn get_cdse_overpass_tiles (client: &Client, overpass: &Overpass, bbox: Option<[f64;4]>)->Result<Vec<String>> {
    let prefix = l1c_product_prefix( overpass.sat_id).ok_or_else( || op_failed!("not a Sentinel-2 satellite: {}", overpass.sat_id))?;
    let bbox = bbox.or_else( || overpass.swath_bbox()).ok_or_else( || op_failed!("overpass has no swath"))?;
    let t0 = overpass.start - Duration::minutes( MAX_DATATAKE_LEAD_MINUTES);
    let t1 = overpass.end;

    // ContentDate is the datatake start time (the same for all tiles of a datatake)
    let filter = format!("startswith(Name,'{prefix}') and ContentDate/Start gt {} and ContentDate/Start lt {} and OData.CSC.Intersects(area={})",
                         t0.format("%Y-%m-%dT%H:%M:%S%.3fZ"), t1.format("%Y-%m-%dT%H:%M:%S%.3fZ"), odata_polygon( &bbox));

    let mut tiles: HashSet<String> = HashSet::new();
    let mut resp: ODataResponse = get_odata( client.get( CDSE_ODATA_URL).query( &[("$filter", filter.as_str()), ("$top","1000"), ("$select","Name")])).await?;
    for _ in 0..100 {
        for p in &resp.value {
            if let Some(tile_id) = product_tile_id( &p.name) { tiles.insert( tile_id.to_string()); }
        }
        match resp.next_link.take() {
            Some(url) => resp = get_odata( client.get( url)).await?,
            None => break
        }
    }

    let mut tiles: Vec<String> = tiles.into_iter().collect();
    tiles.sort();
    Ok(tiles)
}

async fn get_odata (req: reqwest::RequestBuilder)->Result<ODataResponse> {
    let resp = req.send().await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let msg = resp.text().await.unwrap_or_default();
        return Err( op_failed!("CDSE catalog query failed: {status} {}", msg.chars().take(200).collect::<String>()))
    }
    Ok( resp.json::<ODataResponse>().await?)
}

/// normalize tile ids to the 5 character form used by CDSE and the tiling kd-tree (e.g. "1CCV" -> "01CCV")
pub fn normalize_tile_id (tile_id: &str)->String {
    match split_tile_id( tile_id) {
        Some((zone, b, sq)) => format!("{zone:02}{b}{sq}"),
        None => tile_id.to_string()
    }
}

//--- band reading

/// (a window of) a band in its native UTM grid
pub struct BandData {
    pub width: usize,
    pub height: usize,
    pub geo_transform: [f64;6], // of the window (in UTM coordinates of the tile)
    pub srs_wkt: String,
    pub data: Vec<u16>,
}

impl BandData {
    pub fn get (&self, x: usize, y: usize)->u16 { self.data[y * self.width + x] }

    /// UTM coordinates of the center of pixel (x,y)
    pub fn pixel_center (&self, x: usize, y: usize)->(f64,f64) {
        let gt = &self.geo_transform;
        let (px, py) = (x as f64 + 0.5, y as f64 + 0.5);
        (gt[0] + px * gt[1] + py * gt[2], gt[3] + px * gt[4] + py * gt[5])
    }
}

/// a pixel window (x_off, y_off, width, height) in native band coordinates
pub type Window = (usize, usize, usize, usize);

/// read a band (or a window of it if `window` is set) at native resolution, or resampled to `out_size` (width,height).
/// Note that only spatial windows save download volume - reduced resolution reads of JPEG2000 files still fetch the
/// whole file. Do not use `out_size` for data values - reduced resolution reads of S2 L1C JPEG2000 files produce
/// wrong values (see [`read_blocks`]), they can only be used for visualization. This is a blocking call (use
/// `spawn_blocking` from async code)
pub fn read_band (path: &str, window: Option<Window>, out_size: Option<(usize,usize)>)->Result<BandData> {
    let ds = Dataset::open( path).map_err( |e| op_failed!("failed to open {path}: {e}"))?;
    let (w, h) = ds.raster_size();
    let (x0, y0, ww, wh) = window.unwrap_or( (0, 0, w, h));
    if x0 + ww > w || y0 + wh > h { return Err( op_failed!("window {:?} outside of {path} ({w}x{h})", (x0,y0,ww,wh))) }
    let (ow, oh) = out_size.unwrap_or( (ww, wh));

    let band = ds.rasterband(1)?;
    let buf = band.read_as::<u16>( (x0 as isize, y0 as isize), (ww, wh), (ow, oh), None)?;

    let gt = ds.geo_transform()?;
    let (sx, sy) = (ww as f64 / ow as f64, wh as f64 / oh as f64);
    let geo_transform = [ gt[0] + x0 as f64 * gt[1] + y0 as f64 * gt[2], gt[1] * sx, gt[2] * sy,
                          gt[3] + x0 as f64 * gt[4] + y0 as f64 * gt[5], gt[4] * sx, gt[5] * sy ];
    let srs_wkt = ds.projection();
    let (_, data) = buf.into_shape_and_vec();

    Ok( BandData { width: ow, height: oh, geo_transform, srs_wkt, data })
}

/// read the given blocks of a band. Blocks are indices `(bx,by)` of a `block` x `block` grid in target resolution,
/// `scale` is the ratio between target and native resolution (e.g. 2 to read a 10m band on a 20m grid, in which case
/// target pixels are the mean of the respective scale x scale native pixels, or nodata if any of them is nodata).
/// Each block is read exactly once - if `block * scale` is the JPEG2000
/// block size of the band (512 for 20m bands, 1024 for 10m bands) this only fetches the required code blocks.
/// Remote block reads are latency bound, hence we read with up to [`MAX_BLOCK_READERS`] threads that each use their
/// own dataset handle. This is a blocking call
pub fn read_blocks (path: &str, blocks: &BTreeSet<(usize,usize)>, block: usize, scale: usize)->Result<HashMap<(usize,usize),Vec<u16>>> {
    let blocks: Vec<(usize,usize)> = blocks.iter().cloned().collect();
    let n_readers = if path.starts_with("/vsimem/") { 1 } else { MAX_BLOCK_READERS.min( blocks.len()).max(1) };
    if n_readers == 1 { return read_block_list( path, &blocks, block, scale) }

    let chunk_len = blocks.len().div_ceil( n_readers);
    let results: Vec<Result<HashMap<(usize,usize),Vec<u16>>>> = std::thread::scope( |s| {
        let handles: Vec<_> = blocks.chunks( chunk_len).map( |chunk| s.spawn( move || read_block_list( path, chunk, block, scale))).collect();
        handles.into_iter().map( |h| h.join().unwrap_or_else( |_| Err( op_failed!("block reader panicked")))).collect()
    });

    let mut map = HashMap::with_capacity( blocks.len());
    for r in results { map.extend( r?) }
    Ok(map)
}

/// max number of concurrent block readers (threads) per band
pub const MAX_BLOCK_READERS: usize = 8;

fn read_block_list (path: &str, blocks: &[(usize,usize)], block: usize, scale: usize)->Result<HashMap<(usize,usize),Vec<u16>>> {
    let ds = Dataset::open( path).map_err( |e| op_failed!("failed to open {path}: {e}"))?;
    let (w, h) = ds.raster_size();
    let band = ds.rasterband(1)?;
    let nb = block * scale;
    let mut map = HashMap::with_capacity( blocks.len());

    for &(bx, by) in blocks {
        let (x0, y0) = (bx * nb, by * nb);
        if x0 >= w || y0 >= h { continue }
        let (ww, wh) = (nb.min( w - x0), nb.min( h - y0));
        // NOTE - we always read at native resolution. Reduced resolution reads of S2 L1C JPEG2000 files decode wavelet
        // resolution levels, which produces wrong values (e.g. DN 1093 instead of 6973 for a 2x reduced B04 block)
        let buf = band.read_as::<u16>( (x0 as isize, y0 as isize), (ww, wh), (ww, wh), None)?;
        let (_, data) = buf.into_shape_and_vec();
        map.insert( (bx,by), if scale > 1 { aggregate( &data, ww, wh, scale) } else { data });
    }
    Ok(map)
}

/// aggregate a `w` x `h` raster into `scale` x `scale` cell means (the result has w/scale x h/scale cells). Cells that
/// contain nodata (0) pixels become nodata
pub fn aggregate (data: &[u16], w: usize, h: usize, scale: usize)->Vec<u16> {
    let (ow, oh) = (w / scale, h / scale);
    let n = (scale * scale) as u32;
    let mut out = Vec::with_capacity( ow * oh);
    for oy in 0..oh {
        for ox in 0..ow {
            let mut sum = 0u32;
            let mut nodata = false;
            for y in oy*scale .. (oy+1)*scale {
                for x in ox*scale .. (ox+1)*scale {
                    let v = data[ y * w + x];
                    if v == NODATA_DN { nodata = true }
                    sum += v as u32;
                }
            }
            out.push( if nodata { NODATA_DN } else { ((sum + n/2) / n) as u16 });
        }
    }
    out
}

/// convenience type for sharing sources between actors/tasks
pub type SharedL1cSource = Arc<dyn L1cSource>;
