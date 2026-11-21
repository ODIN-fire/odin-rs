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

//! retrieve the ABI Cloud and Moisture Imagery products needed for GeoColor (bands 1,2,3,7,13 as CMIP single band
//! files or the MCMIP multi band file) of the most recent complete scans from the NOAA AWS S3 bucket. With `--compare`
//! this lists the sizes of the latest scans for all sectors and sources (without downloading)

use std::{path::PathBuf, time::Instant};
use anyhow::{Result, anyhow};
use chrono::{DateTime, TimeDelta, Utc};
use clap::Parser;

use odin_common::s3::create_s3_client;
use odin_goesr::{load_config, geo_clr::{GeoClrConfig, GeoClrSector, GeoClrSource, list_geoclr_scans, download_geoclr_scan}};

#[derive(Parser, Debug)]
#[command(version, about = "retrieve GOES-R ABI products for GeoColor rendering")]
struct Args {
    /// GeoClrConfig file
    #[arg(long, default_value = "goes_19_geoclr.ron")]
    config: String,

    /// sector (overrides config): conus, meso1, meso2, fulldisk
    #[arg(long)]
    sector: Option<String>,

    /// source (overrides config): cmip or mcmip
    #[arg(long)]
    source: Option<String>,

    /// number of most recent complete scans to retrieve (default from config)
    #[arg(long)]
    scans: Option<usize>,

    /// retrieve the scans before this UTC time (e.g. 2026-11-20T05:00:00Z) instead of the most recent ones
    #[arg(long)]
    at: Option<DateTime<Utc>>,

    /// only list the most recent complete scans
    #[arg(long)]
    list: bool,

    /// list sizes of the latest scans for all sectors and sources (no download)
    #[arg(long)]
    compare: bool,

    /// output directory (default is the geoclr dir in the odin_goesr cache)
    #[arg(long)]
    out: Option<PathBuf>,
}

fn parse_sector (s: &str)->Result<GeoClrSector> {
    match s.to_lowercase().as_str() {
        "conus" | "pacus" | "c" => Ok(GeoClrSector::Conus),
        "meso1" | "m1" => Ok(GeoClrSector::Meso1),
        "meso2" | "m2" => Ok(GeoClrSector::Meso2),
        "fulldisk" | "full" | "f" => Ok(GeoClrSector::FullDisk),
        _ => Err( anyhow!("unknown sector {s}"))
    }
}

fn parse_source (s: &str)->Result<GeoClrSource> {
    match s.to_lowercase().as_str() {
        "cmip" => Ok(GeoClrSource::Cmip),
        "mcmip" => Ok(GeoClrSource::Mcmip),
        _ => Err( anyhow!("unknown source {s}"))
    }
}

const MB: f64 = 1_000_000.0;

#[tokio::main]
async fn main()->Result<()> {
    odin_build::set_bin_context!();
    let args = Args::parse();
    let mut config: GeoClrConfig = load_config( &args.config)?;
    if let Some(s) = &args.sector { config.sector = parse_sector(s)? }
    if let Some(s) = &args.source { config.source = parse_source(s)? }
    let client = create_s3_client( &config.s3_region).await?;
    let now = Utc::now();

    if args.compare {
        println!("latest complete scans in {} (sizes of the needed files):", config.bucket);
        for sector in [GeoClrSector::Conus, GeoClrSector::Meso1, GeoClrSector::Meso2, GeoClrSector::FullDisk] {
            for source in [GeoClrSource::Cmip, GeoClrSource::Mcmip] {
                let cfg = GeoClrConfig { sector, source, ..config.clone() };
                let since = now - if sector == GeoClrSector::FullDisk { TimeDelta::minutes(40) } else { TimeDelta::minutes(15) };
                let scans = list_geoclr_scans( &client, &cfg, since, now).await?;
                match scans.last() {
                    Some(scan) => {
                        let interval = if scans.len() > 1 { (scan.start - scans[scans.len()-2].start).num_seconds() } else { 0 };
                        let per_day = if interval > 0 { scan.size_bytes() as f64 * 86400.0 / interval as f64 } else { 0.0 };
                        let files: Vec<String> = scan.objects.iter().map( |(b,o)| match b {
                            Some(b) => format!("C{b:02}:{:.1}", o.size_bytes() as f64 / MB),
                            None => format!("{:.1}", o.size_bytes() as f64 / MB)
                        }).collect();
                        println!("  {:<9} {:<6} {}  {:6.1} MB  every {:4}s  (~{:5.1} GB/day)  [{}]",
                                 format!("{sector:?}"), source.name(), scan.start.format("%H:%M:%S"), scan.size_bytes() as f64 / MB,
                                 interval, per_day / 1e9, files.join(" "));
                    }
                    None => println!("  {:<9} {:<6} no complete scan", format!("{sector:?}"), source.name())
                }
            }
        }
        return Ok(())
    }

    let n_scans = args.scans.unwrap_or( config.init_scans).max(1);
    let now = args.at.unwrap_or( now);
    let since = now - TimeDelta::hours(1);
    let scans = list_geoclr_scans( &client, &config, since, now).await?;
    let scans = &scans[ scans.len().saturating_sub( n_scans)..];
    if scans.is_empty() { return Err( anyhow!("no complete {} {:?} scans within the last hour", config.source.name(), config.sector)) }

    if args.list {
        for scan in scans {
            println!("{}  {:6.1} MB", scan.start, scan.size_bytes() as f64 / MB);
            for (_,o) in &scan.objects { println!("    {}", o.key_str()) }
        }
        return Ok(())
    }

    let out_dir = args.out.clone().unwrap_or_else( || odin_build::cache_dir().join("odin_goesr").join("geoclr"));
    std::fs::create_dir_all( &out_dir)?;
    for scan in scans {
        let t = Instant::now();
        let gs = download_geoclr_scan( &client, &config, scan, &out_dir).await?;
        let secs = t.elapsed().as_secs_f64();
        let size = gs.size_bytes() as f64 / MB;
        println!("{}: {} files, {:.1} MB in {:.1}s ({:.1} MB/s)", gs.start, gs.files.len(), size, secs, size / secs);
        for (_,p) in &gs.files { println!("    {}", p.display()) }
    }
    Ok(())
}
