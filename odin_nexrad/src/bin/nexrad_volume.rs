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

//! compute a volumetric reflectivity grid for a bounding box from the newest Level II volumes of the stations in range
//! and print per-layer statistics. This is used to check and tune the `volume` parameters of the NexradConfig
//! (command line options override config values)

use std::path::PathBuf;
use clap::Parser;
use anyhow::Result;
use chrono::{DateTime, Utc};
use odin_nexrad::{
    CACHE_DIR, DATA_DIR, NexradConfig, available_stations, code_to_dbz, create_s3_client, load_config,
    volume::{VOL_NO_DATA, compute_volume, read_volume_file},
};

#[derive(Parser, Debug)]
#[command(version, about, long_about = "compute a NEXRAD volumetric reflectivity grid for a bounding box")]
struct Args {
    /// NexradConfig file
    #[arg(long, default_value="norcal_nexrad.ron")]
    config: String,

    /// horizontal cell size (meters)
    #[arg(long)]
    resolution: Option<f64>,

    /// layer height (meters)
    #[arg(long)]
    layer_height: Option<f64>,

    /// max number of stations
    #[arg(long)]
    max_stations: Option<usize>,

    /// time of the volumes (RFC 3339, default is now)
    #[arg(long)]
    date: Option<DateTime<Utc>>,

    /// cache dir (for the grid file and kept volumes, default is the odin_nexrad cache)
    #[arg(long)]
    cache: Option<PathBuf>,

    /// name of the volume grid (part of the file name)
    #[arg(long, default_value="volume")]
    name: String,

    #[arg(allow_hyphen_values=true)]
    west: f64,
    #[arg(allow_hyphen_values=true)]
    south: f64,
    #[arg(allow_hyphen_values=true)]
    east: f64,
    #[arg(allow_hyphen_values=true)]
    north: f64,
}

#[tokio::main]
async fn main()->Result<()> {
    odin_build::set_bin_context!();
    let args = Args::parse();

    let config: NexradConfig = load_config( &args.config)?;
    let mut cfg = config.volume.clone().unwrap_or_default();
    if let Some(r) = args.resolution { cfg.resolution_m = r }
    if let Some(h) = args.layer_height { cfg.layer_height_m = h }
    if let Some(n) = args.max_stations { cfg.max_stations = n }
    cfg.check()?;

    let cache_dir = args.cache.clone().unwrap_or_else( || CACHE_DIR.clone());
    // saved volumes are only checked if we use the default cache
    let permanent_dir = if args.cache.is_none() { Some( DATA_DIR.join("volume")) } else { None };
    let catalog = available_stations( &config);
    let client = create_s3_client( &config).await?;
    let bbox = [args.west, args.south, args.east, args.north];
    let date = args.date.unwrap_or_else( Utc::now);

    let res = compute_volume( &config, &cfg, &client, &cache_dir, permanent_dir.as_deref(), &catalog, &args.name, bbox, date).await?;
    println!("{}x{}x{} grid ({:.4},{:.4} .. {:.4},{:.4}, 0..{}m) computed in {:?}",
             res.nx, res.ny, res.nz, res.west, res.south, res.east, res.north, res.z0 + res.nz as f64 * res.dz, res.compute_time);
    for s in &res.sources { println!("  {} {}", s.station, s.scan_time.format("%Y-%m-%d %H:%M:%SZ")); }
    let n = res.nx * res.ny * res.nz;
    println!("{} valid cells, {} observed of {n} ({:.1}%), max {:?} dBZ", res.n_valid, res.n_observed,
             100.0 * res.n_observed as f64 / n as f64, res.max_dbz);
    println!("file: {:?} ({} bytes)", res.path, std::fs::metadata( &res.path)?.len());

    //--- per layer statistics
    let codes = read_volume_file( &res.path, n)?;
    let layer = res.nx * res.ny;
    println!("\n  {:>6}  {:>8}  {:>8}  {:>6}", "z[m]", "observed", "valid", "max");
    for iz in (0..res.nz).rev() {
        let cs = &codes[iz * layer..(iz + 1) * layer];
        let observed = cs.iter().filter( |c| **c != VOL_NO_DATA).count();
        let valid: Vec<f32> = cs.iter().filter_map( |c| code_to_dbz( *c)).collect();
        let max = valid.iter().cloned().fold( f32::MIN, f32::max);
        println!("  {:6.0}  {:7.1}%  {:8}  {:>6}", res.z0 + (iz as f64 + 0.5) * res.dz, 100.0 * observed as f64 / layer as f64,
                 valid.len(), if valid.is_empty() { "-".to_string() } else { format!("{max:.1}") });
    }
    Ok(())
}
