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

//! command line tool to build the true color mosaic of a JPSS (NOAA-20/21) VIIRS overpass (as computed by
//! `get_overpass`). This downloads the VIIRS SDR files of the granules of the overpass from the public NOAA AWS buckets
//! (no credentials required), renders them into RGBA WEBP GeoTIFF tiles and builds a GDAL Raster Tile Index (GTI) plus
//! a low resolution overview mosaic that can be used as a WMS layer dataset.
//!
//! With `--granule-dir <dir>` it only renders the SDR files of a single granule in `<dir>` into a tile (no download)

use uom::si::{f64::Length, length::meter};
use odin_common::angle::Latitude;
use std::{fs::{self, File}, path::PathBuf, sync::Arc, time::Instant};
use anyhow::{Result, anyhow};
use odin_build::pkg_cache_dir;
use odin_common::define_cli;
use odin_gdal::truecolor::TrueColorConfig;
use odin_orbital::{
    Overpass,
    jpss_viirs::{VIIRS_MOSAIC_SOURCE, VIIRS_RES_M, JpssViirsMosaicSource, ViirsGranuleFiles, render_viirs_tile, viirs_mosaic_name},
    mosaic::{MosaicOptions, build_mosaic, find_latest_mosaic, get_tile_paths, import_tiles, remove_old_versions, res_deg},
    mosaic_actor::MosaicSource,
};

define_cli! { ARGS [about="build the true color mosaic of a JPSS VIIRS overpass"] =
    output_dir: Option<PathBuf> [help="root directory for mosaics (default: <cache-dir>/jpss_viirs)", short, long],
    quality: u8 [help="lossy WEBP quality [1-100] of stored tiles", short, long, default_value="85", value_parser=clap::value_parser!(u8).range(1..=100)],
    jobs: usize [help="max number of concurrent granule imports", short, long, default_value="2"],
    list: bool [help="only list the granules of the overpass (no download)", short, long],
    no_rayleigh: bool [help="no Rayleigh correction", long],
    ozone: f64 [help="total column ozone in Dobson units for ozone absorption correction (0: none)", long, default_value="300"],
    granule_dir: Option<PathBuf> [help="only render the SDR files (SVI01,SVM03,SVM04,SVM05,GMTCO) of a granule in this dir into <output-dir>/<granule>.tif", long],
    overpass: Option<PathBuf> [help="filename of (RON) serialized overpass, or of a cached overpass (*.json)"]
}

#[tokio::main]
async fn main()->Result<()> {
    odin_build::set_bin_context!();
    let true_color = TrueColorConfig { rayleigh: !ARGS.no_rayleigh, ozone_du: ARGS.ozone, ..TrueColorConfig::default() };

    if let Some(dir) = &ARGS.granule_dir { return render_granule( dir, &true_color) }

    let path = ARGS.overpass.as_ref().ok_or_else( || anyhow!("no overpass file"))?;
    let overpass: Overpass = if path.extension().map( |e| e == "json").unwrap_or(false) { // a cached overpass of a server
        Overpass::from_full_json( &fs::read_to_string( path).map_err( |e| anyhow!("failed to read overpass file {path:?}: {e}"))?)?
    } else {
        ron::de::from_reader( File::open( path).map_err( |e| anyhow!("failed to open overpass file {path:?}: {e}"))?)?
    };
    let name = viirs_mosaic_name( &overpass);
    println!("overpass {name}: {} - {}", overpass.start, overpass.end);

    let source = Arc::new( JpssViirsMosaicSource::new( true_color));
    let client = reqwest::Client::new();
    let t0 = Instant::now();
    let sources = source.get_tile_sources( &client, &overpass, None).await?;
    println!("found {} granules (expected {:?}) in {:.1} s", sources.len(), source.expected_tiles( &overpass, None), t0.elapsed().as_secs_f64());
    if ARGS.list {
        for s in &sources { println!("  {}  {}", s.id, s.name.as_deref().unwrap_or("")) }
        return Ok(())
    }
    if sources.is_empty() { return Err( anyhow!("no VIIRS granules found for overpass {name}")) }

    let dir = ARGS.output_dir.clone().unwrap_or_else( || pkg_cache_dir!().join( VIIRS_MOSAIC_SOURCE)).join( &name);
    fs::create_dir_all( &dir)?;

    // import granules
    let lat = overpass.swath_bbox().map( |b| (b[1] + b[3]) / 2.0).unwrap_or(0.0);
    let res = res_deg( Length::new::<meter>( VIIRS_RES_M), Latitude::from_degrees( lat));
    let opts = MosaicOptions { quality: ARGS.quality, max_jobs: ARGS.jobs, ..MosaicOptions::default() };
    let t1 = Instant::now();
    let n_sources = sources.len();
    let n_done = std::sync::atomic::AtomicUsize::new(0);
    let results = import_tiles( &source, &client, &sources, &dir, &opts, res, |src, res| {
        let i = n_done.fetch_add( 1, std::sync::atomic::Ordering::Relaxed) + 1;
        match res {
            Ok(ti) if ti.downloaded > 0 => println!("  [{i}/{n_sources}] {}: {:6.1} MB -> {:5.1} MB in {:4.1} s", ti.id, mb( ti.downloaded), mb( ti.stored), ti.secs),
            Ok(ti) => println!("  [{i}/{n_sources}] {}: already imported ({:.1} MB)", ti.id, mb( ti.stored)),
            Err(e) => eprintln!("  [{i}/{n_sources}] ERROR importing {}: {e}", src.id)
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
    println!("imported {n_ok} granules ({n_failed} failed) in {t_import:.0} s: downloaded {:.2} GB, stored {:.1} MB",
             n_downloaded as f64 / 1e9, mb( n_stored));

    // build mosaic (we use all tiles in the dir, which might include previously imported ones)
    let tiles = get_tile_paths( &dir)?;
    if tiles.is_empty() { return Err( anyhow!("no tiles in {dir:?}")) }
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

/// render the SDR files of a single granule (no download)
fn render_granule (dir: &PathBuf, true_color: &TrueColorConfig)->Result<()> {
    let t = Instant::now();
    let files = ViirsGranuleFiles::from_dir( dir)?;
    let name = files.name.clone();
    let out_dir = ARGS.output_dir.clone().unwrap_or_else( || dir.clone());
    fs::create_dir_all( &out_dir)?;
    let path = out_dir.join( format!("{name}.tif"));

    // we don't know the latitude before reading the geolocation - use 40° (the tile resolution only matters for mosaics)
    let stats = render_viirs_tile( files, res_deg( Length::new::<meter>( VIIRS_RES_M), Latitude::from_degrees( 40.0)), true_color, ARGS.quality, &path)?;
    println!("{stats:?}");
    println!("rendered {} in {:.1} s: {:.1} MB", path.display(), t.elapsed().as_secs_f64(), mb( fs::metadata( &path)?.len()));
    Ok(())
}

fn mb (n: u64)->f64 { n as f64 / 1e6 }
