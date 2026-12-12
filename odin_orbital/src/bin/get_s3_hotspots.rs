/*
 * Copyright 2026 Peter Mehlitz
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *     http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

//! command line tool to list the Sentinel-3 SLSTR NRT FRP granules of a time interval and area from the Copernicus
//! Data Space (CDSE), with their availability latency, and to retrieve and show their fire pixels. Requires CDSE
//! credentials in `cdse.ron`

use std::{path::PathBuf, time::Instant};
use anyhow::{Result, anyhow};
use chrono::{DateTime, TimeDelta, Utc};
use odin_common::define_cli;
use odin_orbital::{
    load_config, load_region_config,
    cdse::{CdseClient, CdseConfig},
    sentinel3::{get_granules, SLSTR_FRP, Timeliness},
    sentinel3_hotspots::{filter_frp_pixels, read_frp_bytes, FrpDetection, Sentinel3HotspotConfig},
};

define_cli! { ARGS [about="list and retrieve Sentinel-3 SLSTR NRT FRP granules (hotspots) from the Copernicus Data Space"] =
    sat: String [help="satellite: S3A, S3B or S3C", short, long, default_value="S3A"],
    hours: f64 [help="time interval ending now [h] (if no --start is given)", long, default_value="12"],
    start: Option<String> [help="start of time interval (RFC 3339, e.g. 2026-12-08T17:00:00Z)", long],
    end: Option<String> [help="end of time interval (RFC 3339), default is now", long],
    bbox: Option<String> [help="area 'west,south,east,north' (degrees), default is the bbox of the region config", long, allow_hyphen_values=true],
    region: String [help="filename of region config", short, long, default_value="conus.ron"],
    list: bool [help="only list granules (no download)", short, long],
    all: bool [help="show all fire pixels (default: only those passing the sentinel3_hotspots.ron filters)", short, long],
    output_dir: Option<PathBuf> [help="store retrieved netCDF files in this directory", short, long]
}

#[tokio::main]
async fn main()->Result<()> {
    odin_build::set_bin_context!();

    let sat_id = match ARGS.sat.to_uppercase().as_str() {
        "S3A" => 41335, "S3B" => 43437, "S3C" => 100690,
        s => return Err( anyhow!("unknown satellite {s} (use S3A, S3B or S3C)"))
    };
    let end = match &ARGS.end { Some(s) => parse_dt( s)?, None => Utc::now() };
    let start = match &ARGS.start { Some(s) => parse_dt( s)?, None => end - TimeDelta::seconds( (ARGS.hours * 3600.0) as i64) };
    let bbox = match &ARGS.bbox {
        Some(s) => parse_bbox( s)?,
        None => load_region_config( &ARGS.region)?.bounds().to_wsen_degrees()
    };

    let config: Sentinel3HotspotConfig = load_config( "sentinel3_hotspots.ron")?;
    let excluded_mask = config.excluded_class_mask()?;
    let cdse = CdseClient::new( load_config::<CdseConfig>( "cdse.ron")?)?;

    println!("{} NRT FRP granules {start} - {end} in {bbox:?}", ARGS.sat);
    let granules = get_granules( &cdse, sat_id, SLSTR_FRP, Timeliness::NearRealTime, start, end, &bbox).await?;

    let mut latencies: Vec<f64> = Vec::new();
    for g in &granules {
        let latency = g.publication_date.map( |p| (p - g.end()).num_seconds() as f64 / 60.0);
        if let Some(l) = latency { latencies.push( l) }
        println!("  {}  {} - {}  latency: {}", g.name, g.start().format("%m-%d %H:%M:%S"), g.end().format("%H:%M:%S"),
                 latency.map( |l| format!("{l:.0}min")).unwrap_or( "?".into()));
    }
    if !latencies.is_empty() {
        latencies.sort_by( |a,b| a.total_cmp(b));
        println!("{} granules, latency (sensing end to publication): median {:.0}min, range {:.0} - {:.0}min",
                 granules.len(), latencies[latencies.len()/2], latencies[0], latencies[latencies.len()-1]);
    }
    if ARGS.list || granules.is_empty() { return Ok(()) }

    if let Some(dir) = &ARGS.output_dir { std::fs::create_dir_all( dir)? }
    let t0 = Instant::now();
    let (mut n_bytes, mut n_pixels, mut n_shown) = (0usize, 0usize, 0usize);

    for g in &granules {
        let mut pixels = Vec::new();
        for det in &config.detections {
            let file = det.filename();
            match cdse.get_product_file( g, file).await? {
                Some(data) => {
                    n_bytes += data.len();
                    if let Some(dir) = &ARGS.output_dir { std::fs::write( dir.join( format!("{}_{file}", &g.name[..31])), &data)? }
                    pixels.append( &mut read_frp_bytes( &format!("{}_{file}", g.name), data, *det)?);
                }
                None => println!("  {} has no {file}", g.name)
            }
        }
        n_pixels += pixels.len();
        let pixels = if ARGS.all { pixels } else { filter_frp_pixels( pixels, excluded_mask, config.max_saa_confidence) };
        if pixels.is_empty() { continue }

        println!("{}:", g.name);
        for p in &pixels {
            let det = match p.detection { FrpDetection::Mwir1km => "MWIR 1km", FrpDetection::Swir500m => "SWIR 500m" };
            println!("  {det:9} {} {:9.5},{:10.5}  frp: {:7.2}MW  conf: {:6}  bt: {:6}  class: {}  pixel: {:.2}x{:.2}km",
                     p.date.format("%H:%M:%S"), p.lat, p.lon, p.frp,
                     p.conf.map( |c| format!("{c:?}")).unwrap_or( "-".into()),
                     p.bt.map( |t| format!("{t:.1}K")).unwrap_or( "-".into()),
                     p.class, p.scan, p.track);
        }
        n_shown += pixels.len();
    }
    println!("retrieved {:.1}kB in {:.1}s: {n_pixels} fire pixels, {n_shown} {}", n_bytes as f64 / 1000.0, t0.elapsed().as_secs_f64(),
             if ARGS.all { "shown" } else { "after filtering" });
    Ok(())
}

fn parse_dt (s: &str)->Result<DateTime<Utc>> {
    Ok( DateTime::parse_from_rfc3339( s).map_err( |e| anyhow!("invalid date '{s}': {e}"))?.with_timezone( &Utc))
}

fn parse_bbox (s: &str)->Result<[f64;4]> {
    let vs: Vec<f64> = s.split(',').map( |v| v.trim().parse::<f64>()).collect::<std::result::Result<_,_>>()
        .map_err( |e| anyhow!("invalid bbox '{s}': {e}"))?;
    if vs.len() != 4 || vs[0] >= vs[2] || vs[1] >= vs[3] { return Err( anyhow!("invalid bbox '{s}' (expected west,south,east,north)")) }
    Ok( [vs[0], vs[1], vs[2], vs[3]])
}
