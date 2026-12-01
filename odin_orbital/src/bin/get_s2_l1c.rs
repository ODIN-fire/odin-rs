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

//! command line tool to find the Sentinel-2 Level-1C tiles of an overpass (as computed by `get_overpass`). This
//! compares tile discovery through the CDSE catalog with the swath prediction of the tiling kd-tree and resolves the
//! tiles (including all datastrips) that are available in the AWS `sentinel-s2-l1c` bucket

use std::{collections::BTreeSet, fs::File, path::PathBuf, time::Instant};
use anyhow::{Result, anyhow};
use odin_common::define_cli;
use odin_orbital::{
    Overpass,
    copernicus::load_kdtree,
    sentinel2::EXPECTED_TILES_STEP_KM,
    sentinel2_l1c::{AwsL1cSource, L1cSource, get_cdse_overpass_tiles, get_swath_tiles_with_margin, normalize_tile_id}
};

define_cli! { ARGS [about="find the Sentinel-2 L1C tiles of an overpass"] =
    bbox: Option<String> [help="restrict to area of interest 'west,south,east,north' (degrees) instead of the overpass swath", long, allow_hyphen_values=true],
    margin: f64 [help="swath prediction margin in km", short, long, default_value="30"],
    no_cdse: bool [help="don't use the CDSE catalog (only swath prediction)", long],
    list: bool [help="list all available tiles", short, long],
    band: Option<String> [help="print the GDAL path of this band for each tile (e.g. B12)", long],
    overpass: PathBuf [help="filename of (RON) serialized overpass"]
}

#[tokio::main]
async fn main()->Result<()> {
    odin_build::set_bin_context!();

    let overpass: Overpass = ron::de::from_reader( File::open( &ARGS.overpass)
        .map_err( |e| anyhow!("failed to open overpass file {:?}: {e}", ARGS.overpass))?)?;
    let bbox = match &ARGS.bbox { Some(s) => Some( parse_bbox( s)?), None => None };
    println!("overpass of {}: {} - {}", overpass.sat_id, overpass.start, overpass.end);

    let client = reqwest::Client::new();

    let kdtree = load_kdtree()?;
    let predicted: BTreeSet<String> = get_swath_tiles_with_margin( &kdtree, &overpass, bbox, EXPECTED_TILES_STEP_KM, ARGS.margin)
        .into_iter().collect();
    println!("swath prediction ({} km margin): {} tiles", ARGS.margin, predicted.len());

    let cataloged: Option<BTreeSet<String>> = if ARGS.no_cdse { None } else {
        let t0 = Instant::now();
        let tiles: BTreeSet<String> = get_cdse_overpass_tiles( &client, &overpass, bbox).await?.into_iter().collect();
        println!("CDSE catalog: {} tiles in {:.1} s", tiles.len(), t0.elapsed().as_secs_f64());
        Some(tiles)
    };

    // look up the union so that we can see which discovery method misses tiles
    let candidates: Vec<String> = predicted.union( cataloged.as_ref().unwrap_or( &BTreeSet::new())).cloned().collect();
    let source = AwsL1cSource::new()?;
    let t1 = Instant::now();
    let tiles = source.get_tiles( &client, &overpass, &candidates).await?;
    let available: BTreeSet<String> = tiles.iter().map( |t| normalize_tile_id( &t.tile_id)).collect();
    println!("AWS: {} tiles ({} tile parts) of {} candidates in {:.1} s", available.len(), tiles.len(), candidates.len(), t1.elapsed().as_secs_f64());

    report_diff( "swath prediction", &predicted, &available);
    if let Some(cataloged) = &cataloged { report_diff( "CDSE catalog", cataloged, &available) }

    let multi: Vec<String> = tiles.iter().filter( |t| t.seq > 0).map( |t| t.id()).collect();
    println!("datastrips with seq > 0 ({}): {:?}", multi.len(), multi);

    if ARGS.list {
        for t in &tiles {
            println!("  {}  {}  data: {:5.1}%  cloud: {:5.1}%  {}", t.id(), t.timestamp.format("%H:%M:%S"), t.data_coverage, t.cloud_coverage, t.product_name);
            if let Some(band) = &ARGS.band { println!("      {}", source.band_path( t, band)) }
        }
    }
    Ok(())
}

fn report_diff (name: &str, expected: &BTreeSet<String>, available: &BTreeSet<String>) {
    let missed: Vec<&String> = available.difference( expected).collect();
    let extra: Vec<&String> = expected.difference( available).collect();
    println!("{name}: missed {} available tiles {:?}, {} not available {:?}", missed.len(), missed, extra.len(), extra);
}

fn parse_bbox (s: &str)->Result<[f64;4]> {
    let vs: Vec<f64> = s.split(',').map( |v| v.trim().parse::<f64>()).collect::<std::result::Result<_,_>>()
        .map_err( |e| anyhow!("invalid bbox '{s}': {e}"))?;
    if vs.len() != 4 || vs[0] >= vs[2] || vs[1] >= vs[3] { return Err( anyhow!("invalid bbox '{s}' (expected west,south,east,north)")) }
    Ok( [vs[0], vs[1], vs[2], vs[3]])
}
