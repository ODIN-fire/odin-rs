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

//! render GeoColor RGBA GeoTIFFs from ABI products retrieved with `get_goesr_geoclr`. Without `--lat-lon` the
//! image is on the native fixed grid of the scan, with `--lat-lon` it is on an EPSG:4326 grid. `--mosaic <dir>` adds
//! the (time matched) scan of another satellite to a lat/lon image. Prints timing and size statistics

use std::{path::{Path,PathBuf}, time::Instant};
use anyhow::{Result, anyhow};
use clap::Parser;

use odin_goesr::{load_config, geo_clr::*};
use odin_gdal::truecolor::STRIP_ROWS;

#[derive(Parser, Debug)]
#[command(version, about = "render GOES-R GeoColor images from ABI CMIP/MCMIP products")]
struct Args {
    /// GeoClrConfig file (for render parameters)
    #[arg(long, default_value = "goes_19_geoclr.ron")]
    config: String,

    /// directory with product files (default is the geoclr dir in the odin_goesr cache). The latest complete scan is used
    #[arg(long)]
    dir: Option<PathBuf>,

    /// scan start time (YYYYDDDHHMMSS as in the product file names) instead of the latest one
    #[arg(long)]
    start: Option<String>,

    /// output cell size at sub-satellite point (meters, overrides config)
    #[arg(long)]
    resolution: Option<f64>,

    /// GeoTIFF compression (WEBP, DEFLATE, ZSTD, LZW, LZMA, NONE)
    #[arg(long)]
    compress: Option<String>,

    /// quality of lossy (WEBP) compression 1-100 (overrides config)
    #[arg(long)]
    quality: Option<u8>,

    /// no Rayleigh correction
    #[arg(long)]
    no_rayleigh: bool,

    /// synthetic green fractions of blue,red,veggie (e.g. 0.465,0.465,0.07)
    #[arg(long)]
    green: Option<String>,

    /// render on a lat/lon (EPSG:4326) grid
    #[arg(long)]
    lat_lon: bool,

    /// lat/lon bounds west,south,east,north (default is the union of the scene bounds)
    #[arg(long)]
    bounds: Option<String>,

    /// directory with product files of a second satellite to mosaic (implies --lat-lon). Uses the scan with the
    /// closest start time
    #[arg(long)]
    mosaic: Option<PathBuf>,

    /// output file (default is DIR/Gnn_geoclr_SECTOR_START.tif)
    #[arg(long)]
    out: Option<PathBuf>,
}

fn dir_files (dir: &Path)->Result<Vec<PathBuf>> {
    Ok( std::fs::read_dir( dir)?.flatten().map( |de| de.path()).filter( |p| p.extension().map( |e| e == "nc").unwrap_or(false)).collect() )
}

fn select_scan (dir: &Path, start: Option<&str>)->Result<GeoClrScan> {
    let scans = GeoClrScan::from_files( 0, &dir_files( dir)?);
    let scan = match start {
        Some(s) => scans.into_iter().find( |sc| sc.start.format("%Y%j%H%M%S").to_string().starts_with( s)),
        None => scans.into_iter().last()
    };
    scan.ok_or_else( || anyhow!("no complete scan in {}", dir.display()))
}

fn sat_of (scan: &GeoClrScan)->u32 {
    scan.files.first().and_then( |(_,p)| p.file_name()?.to_str().and_then( parse_geoclr_file_name)).map( |fi| fi.sat).unwrap_or(0)
}

const MB: f64 = 1_000_000.0;

fn main()->Result<()> {
    odin_build::set_bin_context!();
    let args = Args::parse();
    let config: GeoClrConfig = load_config( &args.config)?;
    let mut cfg = config.render.clone();
    if let Some(r) = args.resolution { cfg.resolution_m = r }
    if let Some(c) = &args.compress { cfg.compress = c.clone() }
    if let Some(q) = args.quality { cfg.quality = q }
    if args.no_rayleigh { cfg.rayleigh = false }
    if let Some(g) = &args.green {
        let v: Vec<f32> = g.split(',').map( |s| s.trim().parse::<f32>()).collect::<std::result::Result<_,_>>()?;
        if v.len() != 3 { return Err( anyhow!("green needs 3 fractions")) }
        cfg.green = [v[0], v[1], v[2]];
    }

    let dir = args.dir.clone().unwrap_or_else( || odin_build::cache_dir().join("odin_goesr").join("geoclr"));
    let scan = select_scan( &dir, args.start.as_deref())?;
    let sat = sat_of( &scan);
    println!("scan G{sat} {:?} {} {}: {} files, {:.1} MB", scan.sector, scan.source.name(), scan.start, scan.files.len(), scan.size_bytes() as f64 / MB);
    println!("{cfg:?}");

    let t = Instant::now();
    let scene = GeoClrScene::read( &scan)?;
    let t_read = t.elapsed();
    println!("read: {:?}, band data {:.0} MB (raw u16)", t_read, scene.data_bytes() as f64 / MB);
    for g in [&scene.blue, &scene.red, &scene.nir, &scene.swir, &scene.ir] {
        println!("  C{:02}: {}x{} ({} m)", g.band, g.width, g.height, g.resolution_m( &scene.proj));
    }

    let mut scenes = vec![ scene ];
    if let Some(mdir) = &args.mosaic { // the scan of the other satellite with the closest start time
        let start = scenes[0].start;
        let other = GeoClrScan::from_files( 0, &dir_files( mdir)?).into_iter()
            .min_by_key( |s| (s.start - start).num_seconds().abs()).ok_or_else( || anyhow!("no scan in {}", mdir.display()))?;
        println!("mosaic scan G{} {:?} {} (dt = {}s)", sat_of( &other), other.sector, other.start, (other.start - start).num_seconds());
        let t = Instant::now();
        scenes.push( GeoClrScene::read( &other)?);
        println!("read: {:?}", t.elapsed());
    }

    let is_lat_lon = args.lat_lon || scenes.len() > 1;
    let out = args.out.clone().unwrap_or_else( || {
        let variant = if !is_lat_lon { None } else if scenes.len() > 1 { Some("mosaic") } else { Some("ll") };
        dir.join( geoclr_file_name( sat, scan.sector, &scan.start, variant))
    });

    let timing = if is_lat_lon {
        let (w, s, e, n) = match &args.bounds {
            Some(b) => {
                let v: Vec<f64> = b.split(',').map( |s| s.trim().parse::<f64>()).collect::<std::result::Result<_,_>>()?;
                if v.len() != 4 { return Err( anyhow!("bounds need 4 values")) }
                (v[0], v[1], v[2], v[3])
            }
            None => scenes.iter().filter_map( |s| s.lat_lon_bounds( 8))
                .fold( (f64::MAX, f64::MAX, f64::MIN, f64::MIN), |a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)))
        };
        let res_deg = cfg.resolution_m / 111_320.0;
        let grid = LatLonGrid { west: w, south: s, east: e, north: n, res_deg };
        println!("lat/lon grid: {:.2},{:.2},{:.2},{:.2} at {:.4}° -> {}x{}", w, s, e, n, res_deg, grid.width(), grid.height());
        let refs: Vec<&GeoClrScene> = scenes.iter().collect();
        render_lat_lon( &refs, &grid, &cfg, &out)?
    } else {
        let t = native_target( &scenes[0], &cfg);
        println!("native grid: {}x{}", t.width, t.height);
        render_native( &scenes[0], &cfg, &out)?
    };
    println!("render: {:.3}s, write: {:.3}s (strips of {STRIP_ROWS} rows), {:.1} MB -> {}",
             timing.render_secs, timing.write_secs, std::fs::metadata( &out)?.len() as f64 / MB, out.display());
    Ok(())
}
