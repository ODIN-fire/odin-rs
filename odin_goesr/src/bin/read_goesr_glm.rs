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

//! read one or more GLM-L2-LCFA NetCDF files, print flash statistics and compute the accumulated Flash Extent Density
//! (FED) grid, which can be saved as a GeoTIFF for inspection or as (smoothed) 8bit greyscale PNG as published by the
//! GoesrGlmActor

use std::{path::PathBuf, time::Instant};
use anyhow::{Result, anyhow};
use clap::Parser;

use odin_common::geo::GeoRect;
use odin_goesr::glm::{read_glm_file, FedGrid, save_u8_png, DEFAULT_FED_CELL_DEG, DEFAULT_FED_SMOOTH_KM, GLM_NADIR_PIXEL_KM};

#[derive(Parser, Debug)]
#[command(version, about = "read GOES-R GLM-L2-LCFA files and compute flash extent density")]
struct Args {
    /// bounding box as west,south,east,north [deg] (default is CONUS)
    #[arg(long, default_value = "-128.0,22.0,-64.0,52.0", allow_hyphen_values = true)]
    bbox: String,

    /// FED grid cell size [deg]
    #[arg(long, default_value_t = DEFAULT_FED_CELL_DEG)]
    cell_deg: f64,

    /// GLM pixel size at nadir [km]
    #[arg(long, default_value_t = GLM_NADIR_PIXEL_KM)]
    nadir_km: f64,

    /// also use flashes with degraded quality
    #[arg(long)]
    all: bool,

    /// print the flashes
    #[arg(long)]
    flashes: bool,

    /// save the accumulated FED grid as GeoTIFF
    #[arg(long)]
    tif: Option<PathBuf>,

    /// save the accumulated FED grid as smoothed, sqrt encoded 8bit greyscale PNG (as published by the GoesrGlmActor)
    #[arg(long)]
    png: Option<PathBuf>,

    /// Gaussian smoothing sigma [km] for PNG output (0: no smoothing)
    #[arg(long, default_value_t = DEFAULT_FED_SMOOTH_KM)]
    smooth_km: f64,

    /// GLM-L2-LCFA NetCDF files
    files: Vec<PathBuf>,
}

fn parse_bbox (s: &str)->Result<GeoRect> {
    let v: Vec<f64> = s.split(',').map( |x| x.trim().parse::<f64>()).collect::<std::result::Result<_,_>>()?;
    if v.len() != 4 || v[0] >= v[2] || v[1] >= v[3] { return Err( anyhow!("invalid bbox '{s}' (expected west,south,east,north)")) }
    Ok( GeoRect::from_wsen_degrees( v[0], v[1], v[2], v[3]) )
}

fn main ()->Result<()> {
    let args = Args::parse();
    if args.files.is_empty() { return Err( anyhow!("no GLM files given")) }
    let bbox = parse_bbox( &args.bbox)?;
    let mut fed = FedGrid::new( &bbox, args.cell_deg);
    println!("FED grid: {} x {} cells of {}°", fed.width, fed.height, fed.cell_deg);

    for path in &args.files {
        let t0 = Instant::now();
        let data = read_glm_file( path)?;
        let t_read = t0.elapsed();

        let sel = data.filtered_by( Some(&bbox), !args.all);
        let t1 = Instant::now();
        fed.add_glm_data( &sel, args.nadir_km);
        let t_fed = t1.elapsed();

        println!("{} {} - {}: {} flashes, {} groups, {} events (in bbox: {} flashes, {} events), read: {:?}, fed: {:?}",
            data.platform, data.start.format("%Y-%m-%dT%H:%M:%SZ"), data.end.format("%H:%M:%S"),
            data.flashes.len(), data.n_groups, data.events.len(), sel.flashes.len(), sel.events.len(), t_read, t_fed);

        if args.flashes {
            for f in &sel.flashes {
                println!("  {:5} {} {:6.0}ms {:9.4} {:10.4} {:8.1}km² {:9.2}fJ q={}",
                    f.id, f.start.format("%H:%M:%S%.3f"), f.duration().num_microseconds().unwrap_or(0) as f64 / 1000.0,
                    f.lat, f.lon, f.area_km2, f.energy_fj, f.quality);
            }
        }
    }

    let cells = fed.sparse_cells();
    println!("FED: {} flashes, {} non-zero cells ({:.3}%), max {} flashes/cell",
        fed.n_flashes, cells.len(), 100.0 * cells.len() as f64 / fed.len() as f64, fed.max_count());

    if let Some(path) = &args.tif {
        fed.save_as_geotiff( path)?;
        println!("saved FED grid to {path:?}");
    }

    if let Some(path) = &args.png {
        let t0 = Instant::now();
        let data = fed.to_smoothed_sqrt_u8( args.smooth_km);
        let t_smooth = t0.elapsed();
        save_u8_png( path, fed.width, fed.height, data)?;
        println!("saved FED PNG to {path:?} (smoothing: {t_smooth:?}, size: {} bytes)", std::fs::metadata( path)?.len());
    }
    Ok(())
}
