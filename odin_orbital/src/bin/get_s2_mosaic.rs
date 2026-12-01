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

//! command line tool to build the true color mosaic of a Sentinel-2 overpass (as computed by `get_overpass`). This
//! retrieves the TCI tiles of the overpass (tone corrected L1C by default, or L2A found with a STAC search), converts
//! them into RGBA WEBP COGs and builds a GDAL Raster Tile Index (GTI) plus a low resolution overview mosaic that can be
//! used as a WMS layer dataset

use std::{collections::HashSet, fs::{self, File}, path::PathBuf, time::Instant};
use anyhow::{Result, anyhow};
use uom::si::{f64::Length, length::kilometer};
use odin_build::pkg_cache_dir;
use odin_common::define_cli;
use odin_orbital::{
    Overpass,
    copernicus::{get_overpass_tiles, get_swath_tiles, load_kdtree},
    mosaic::{MosaicOptions, build_mosaic, find_latest_mosaic, get_tile_paths, import_tiles, remove_old_versions, res_deg},
    mosaic_actor::MosaicSource,
    sentinel2::{TCI_RES_M, Sentinel2L1cMosaicSource, Sentinel2MosaicSource, get_overpass_items, mgrs_tile, mosaic_name, nodata_percentage},
    stac::StacItem
};

define_cli! { ARGS [about="build the true color mosaic of a Sentinel-2 overpass"] =
    bbox: Option<String> [help="restrict to area of interest 'west,south,east,north' (degrees) instead of the overpass swath", long, allow_hyphen_values=true],
    output_dir: Option<PathBuf> [help="root directory for mosaics (default: <cache-dir>/sentinel2)", short, long],
    quality: u8 [help="lossy WEBP quality [1-100] of stored tiles", short, long, default_value="85", value_parser=clap::value_parser!(u8).range(1..=100)],
    jobs: usize [help="max number of concurrent tile imports", short, long, default_value="4"],
    list: bool [help="only list the tiles of the overpass (no download)", short, long],
    l2a: bool [help="use (atmospherically corrected) L2A TCI tiles from Earth Search instead of tone corrected L1C TCI tiles", long],
    kdtree: bool [help="compare found tiles with tiles predicted by the S2 tiling kd-tree", short, long],
    radius: f64 [help="kd-tree search radius in km (with --kdtree)", long, default_value="150"],
    overpass: PathBuf [help="filename of (RON) serialized overpass"]
}

#[tokio::main]
async fn main()->Result<()> {
    odin_build::set_bin_context!();

    let overpass: Overpass = ron::de::from_reader( File::open( &ARGS.overpass)
        .map_err( |e| anyhow!("failed to open overpass file {:?}: {e}", ARGS.overpass))?)?;
    let bbox = match &ARGS.bbox { Some(s) => Some( parse_bbox( s)?), None => None };
    let name = mosaic_name( &overpass);
    println!("overpass {name}: {} - {}", overpass.start, overpass.end);

    let client = reqwest::Client::new();
    if ARGS.l2a && (ARGS.kdtree || ARGS.list) {
        let items = get_overpass_items( &client, &overpass, bbox).await?;
        if ARGS.kdtree { compare_kdtree( &overpass, &items, bbox)? }
        if ARGS.list {
            for item in &items {
                println!("  {}  {}  nodata: {:5.1}%", item.id, item.datetime().map( |d| d.format("%H:%M:%S").to_string()).unwrap_or_default(), nodata_percentage( item));
            }
            return Ok(())
        }
    }

    let source: Box<dyn MosaicSource> = if ARGS.l2a { Box::new( Sentinel2MosaicSource::new()?) } else { Box::new( Sentinel2L1cMosaicSource::new()?) };
    let t0 = Instant::now();
    let sources = source.get_tile_sources( &client, &overpass, bbox).await?;
    println!("found {} tiles in {:.1} s", sources.len(), t0.elapsed().as_secs_f64());
    if let Some(tone) = sources.first().and_then( |s| s.tone) { println!("tone correction: {tone:?}") }
    if ARGS.list {
        for s in &sources { println!("  {}  {}", s.id, s.url) }
        return Ok(())
    }

    if sources.is_empty() { return Err( anyhow!("no TCI tiles found for overpass {name}")) }

    let dir = ARGS.output_dir.clone().unwrap_or_else( || pkg_cache_dir!().join("sentinel2")).join( &name);
    fs::create_dir_all( &dir)?;

    // import tiles
    let opts = MosaicOptions { quality: ARGS.quality, max_jobs: ARGS.jobs, ..MosaicOptions::default() };
    let t1 = Instant::now();
    let n_sources = sources.len();
    let n_done = std::sync::atomic::AtomicUsize::new(0);
    let results = import_tiles( &client, &sources, &dir, &opts, |src, res| {
        let i = n_done.fetch_add( 1, std::sync::atomic::Ordering::Relaxed) + 1;
        match res {
            Ok(ti) if ti.downloaded > 0 => println!("  [{i}/{n_sources}] {}: {:6.1} MB -> {:5.1} MB in {:4.1} s", ti.id, mb( ti.downloaded), mb( ti.stored), ti.secs),
            Ok(ti) => println!("  [{i}/{n_sources}] {}: already imported ({:.1} MB)", ti.id, mb( ti.stored)),
            Err(e) => eprintln!("  [{i}/{n_sources}] ERROR importing {} from {}: {e}", src.id, src.url)
        }
    }).await;
    let t_import = t1.elapsed().as_secs_f64();

    let (mut n_ok, mut n_failed, mut n_downloaded, mut n_stored) = (0usize, 0usize, 0u64, 0u64);
    for (_, res) in &results {
        match res {
            Ok(ti) => { n_ok += 1; n_downloaded += ti.downloaded; n_stored += ti.stored; }
            Err(_) => n_failed += 1
        }
    }
    println!("imported {n_ok} tiles ({n_failed} failed) in {t_import:.0} s: downloaded {:.2} GB, stored {:.2} GB",
             gb( n_downloaded), gb( n_stored));

    // build mosaic (we use all tiles in the dir, which might include previously imported ones)
    let tiles = get_tile_paths( &dir)?;
    let lat = match bbox.or_else( || overpass.swath_bbox()) { Some(b) => (b[1] + b[3]) / 2.0, None => 0.0 };
    let res = res_deg( TCI_RES_M, lat);
    let quality = ARGS.quality;
    let t2 = Instant::now();
    let version = find_latest_mosaic( &dir).map( |(v,_)| v + 1).unwrap_or(0);
    let gti_path = {
        let dir = dir.clone();
        tokio::task::spawn_blocking( move || build_mosaic( &dir, &tiles, res, quality, version)).await??
    };
    remove_old_versions( &dir, version);
    println!("mosaic built in {:.1} s: {}", t2.elapsed().as_secs_f64(), gti_path.display());

    Ok(())
}

/// print the differences between the tiles we found and the tiles predicted by the S2 tiling kd-tree
fn compare_kdtree (overpass: &Overpass, items: &[StacItem], bbox: Option<[f64;4]>)->Result<()> {
    let kdtree = load_kdtree()?;
    let predicted: HashSet<String> = get_overpass_tiles( &kdtree, overpass, Length::new::<kilometer>( ARGS.radius)).into_iter().collect();
    let found: HashSet<String> = items.iter().filter_map( |i| mgrs_tile(i).map( |s| s.to_string())).collect();

    let mut missing: Vec<&String> = found.difference( &predicted).collect(); missing.sort();
    let mut extra: Vec<&String> = predicted.difference( &found).collect(); extra.sort();

    println!("kd-tree predicted {} tiles, found {} distinct tiles", predicted.len(), found.len());
    println!("  found but not predicted ({}): {:?}", missing.len(), missing);
    println!("  predicted but not found ({}): {:?}", extra.len(), extra);

    let swath: HashSet<String> = get_swath_tiles( &kdtree, overpass, bbox, 10.0).into_iter().collect();
    let mut missing: Vec<&String> = found.difference( &swath).collect(); missing.sort();
    let mut extra: Vec<&String> = swath.difference( &found).collect(); extra.sort();
    println!("swath sampling predicted {} tiles", swath.len());
    println!("  found but not predicted ({}): {:?}", missing.len(), missing);
    println!("  predicted but not found ({}): {:?}", extra.len(), extra);
    Ok(())
}

fn parse_bbox (s: &str)->Result<[f64;4]> {
    let vs: Vec<f64> = s.split(',').map( |v| v.trim().parse::<f64>()).collect::<std::result::Result<_,_>>()
        .map_err( |e| anyhow!("invalid bbox '{s}': {e}"))?;
    if vs.len() != 4 || vs[0] >= vs[2] || vs[1] >= vs[3] { return Err( anyhow!("invalid bbox '{s}' (expected west,south,east,north)")) }
    Ok( [vs[0], vs[1], vs[2], vs[3]])
}

fn mb (n: u64)->f64 { n as f64 / 1_000_000.0 }
fn gb (n: u64)->f64 { n as f64 / 1_000_000_000.0 }
