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

//! command line tool to detect active fires in the Sentinel-2 L1C tiles of an overpass (as computed by
//! `get_overpass`). This reports screening statistics and the actual download volume per band, i.e. it is used to
//! evaluate the two stage (screen B12, then read windows of other bands) approach on real scenes

use std::{collections::HashMap, fs::File, io::Write, path::PathBuf, sync::Arc, time::Instant};
use anyhow::{Result, anyhow};
use serde_json::Value;
use tokio::{sync::Semaphore, task::JoinSet};
use odin_common::define_cli;
use odin_gdal::{get_network_stats, reset_network_stats};
use odin_orbital::{
    Overpass,
    biome::{BiomeMap, biome_name},
    copernicus::load_kdtree,
    sentinel2::EXPECTED_TILES_STEP_KM,
    sentinel2_fire::{DetectionOptions, FireHistory, FirePixel, ScreenStats, dedup_fires, detect_tile_fires, screening_table},
    sentinel2_l1c::{AwsL1cSource, L1cSource, L1cTile, get_cdse_overpass_tiles, get_swath_tiles_with_margin}
};

define_cli! { ARGS [about="detect active fires in the Sentinel-2 L1C tiles of an overpass"] =
    bbox: Option<String> [help="restrict to area of interest 'west,south,east,north' (degrees)", long, allow_hyphen_values=true],
    tiles: Option<String> [help="only process these tiles (comma separated, e.g. 11SLB,10SGC)", short, long],
    jobs: usize [help="max number of concurrently processed tiles", short, long, default_value="4"],
    no_cdse: bool [help="use swath prediction instead of the CDSE catalog", long],
    output: Option<PathBuf> [help="write detected fire pixels as GeoJSON to this file", short, long],
    show_table: bool [help="print the biome screening table", long],
    cloud_mask: bool [help="skip pixels classified as opaque clouds by the ESA L1C cloud mask", long],
    history: Option<PathBuf> [help="fire history dir for the persistence test (e.g. <data-dir>/s2_fire_history)", long],
    firms: bool [help="compare detections with same day FIRMS VIIRS and Landsat hotspots (uses firms.ron config)", long],
    overpass: PathBuf [help="filename of (RON) serialized overpass"]
}

#[tokio::main]
async fn main()->Result<()> {
    odin_build::set_bin_context!();

    if ARGS.show_table {
        for (b, alg, floor) in screening_table() { println!("{b:2} {:<58} {alg:?} B12 >= {floor:.3}", biome_name(b)) }
    }

    let overpass: Overpass = ron::de::from_reader( File::open( &ARGS.overpass)
        .map_err( |e| anyhow!("failed to open overpass file {:?}: {e}", ARGS.overpass))?)?;
    let bbox = match &ARGS.bbox { Some(s) => Some( parse_bbox( s)?), None => None };
    println!("overpass of {}: {} - {}", overpass.sat_id, overpass.start, overpass.end);

    let client = reqwest::Client::new();
    let mut tile_ids = if ARGS.no_cdse {
        get_swath_tiles_with_margin( &load_kdtree()?, &overpass, bbox, EXPECTED_TILES_STEP_KM, 30.0)
    } else {
        get_cdse_overpass_tiles( &client, &overpass, bbox).await?
    };
    if let Some(ts) = &ARGS.tiles {
        let sel: Vec<String> = ts.split(',').map( |s| s.trim().to_string()).collect();
        tile_ids.retain( |t| sel.contains( t));
    }

    let source: Arc<dyn L1cSource> = Arc::new( AwsL1cSource::new()?);
    let tiles = source.get_tiles( &client, &overpass, &tile_ids).await?;
    println!("processing {} tile parts of {} tiles with {} jobs", tiles.len(), tile_ids.len(), ARGS.jobs);

    let biomes = BiomeMap::new()?;
    let history = match &ARGS.history { Some(dir) => Some( FireHistory::new( dir)?), None => None };
    let mut n_persistent = 0;
    reset_network_stats()?;
    let t0 = Instant::now();

    let sem = Arc::new( Semaphore::new( ARGS.jobs.max(1)));
    let mut join_set: JoinSet<(L1cTile, Result<(Vec<FirePixel>,ScreenStats), String>, f64)> = JoinSet::new();
    for tile in tiles {
        let (sem, source, biomes, client) = (sem.clone(), source.clone(), biomes.clone(), client.clone());
        join_set.spawn( async move {
            let _permit = sem.acquire_owned().await;
            let t = Instant::now();
            let res = match detect_tile_fires( &client, &source, &tile, &biomes, &DetectionOptions { use_cloud_mask: ARGS.cloud_mask, ..DetectionOptions::default() }).await {
                Ok(tf) => Ok( (tf.fires, tf.stats)),
                Err(e) => Err( e.to_string())
            };
            (tile, res, t.elapsed().as_secs_f64())
        });
    }

    let mut all_fires: Vec<(L1cTile,FirePixel)> = Vec::new();
    let (mut n_valid, mut n_cand, mut n_blocks, mut n_cblocks, mut n_failed, mut n_full, mut dl_full) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
    let mut n_lost = 0usize;
    let mut biome_hist: HashMap<u8,usize> = HashMap::new();
    while let Some(res) = join_set.join_next().await {
        let (tile, res, secs) = res?;
        match res {
            Ok((mut fires, s)) => {
                if let Some(h) = &history { n_persistent += h.update( &tile, &mut fires)? }
                println!("  {:22} {:5.1}s  data:{:5.1}% cloud:{:5.1}%  cand: {:8} ({:6.3}%)  blocks: {:3}/{:3} {} b4: {:3} {}  dl: {:5.1}MB  fires: {:4}  biomes: {}",
                         tile.id(), secs, tile.data_coverage, tile.cloud_coverage, s.n_candidates,
                         100.0 * s.n_candidates as f64 / s.n_valid.max(1) as f64, s.n_needed_blocks, s.n_blocks,
                         if s.full_read {"full"} else {"blks"}, s.n_b4_blocks, if s.full_read_b4 {"full"} else {"blks"},
                         s.downloaded as f64 / 1e6, fires.len(),
                         s.biomes.iter().map( |(b,n)| format!("{b}:{n}")).collect::<Vec<_>>().join(","));
                n_valid += s.n_valid; n_cand += s.n_candidates; n_blocks += s.n_blocks; n_cblocks += s.n_needed_blocks; n_full += s.full_read as usize; dl_full += s.downloaded;
                n_lost += s.n_lost_rejected;
                for (b,n) in &s.biomes { *biome_hist.entry(*b).or_default() += n }
                for f in fires { all_fires.push( (tile.clone(), f)) }
            }
            Err(e) => { n_failed += 1; eprintln!("  {}: ERROR {e}", tile.id()) }
        }
    }
    let secs = t0.elapsed().as_secs_f64();

    println!("\nprocessed in {secs:.0} s ({n_failed} failed)");
    println!("candidates: {n_cand} of {n_valid} valid pixels ({:.3}%), needed blocks: {n_cblocks} of {n_blocks} ({:.1}%), full reads: {n_full}",
             100.0 * n_cand as f64 / n_valid.max(1) as f64, 100.0 * n_cblocks as f64 / n_blocks.max(1) as f64);
    println!("candidates rejected because of lost/degraded B04/B8A/B11 data: {n_lost}");
    let mut bh: Vec<_> = biome_hist.into_iter().collect(); bh.sort();
    println!("biomes (coarse cells): {}", bh.iter().map( |(b,n)| format!("{b}:{n}")).collect::<Vec<_>>().join(", "));

    // download volume per band
    let mut bytes: HashMap<String,u64> = HashMap::new();
    if let Ok(v) = serde_json::from_str::<Value>( &get_network_stats()) { sum_downloads( &v, None, &mut bytes) }
    let mut bands: Vec<_> = bytes.into_iter().collect(); bands.sort();
    let total: u64 = bands.iter().map( |(_,n)| n).sum();
    println!("whole file downloads: {:.1} MB", dl_full as f64 / 1e6);
    println!("block reads {:.1} MB: {}", total as f64 / 1e6, bands.iter().map( |(b,n)| format!("{b}: {:.1} MB", *n as f64 / 1e6)).collect::<Vec<_>>().join(", "));

    // tiles overlap (~10km), i.e. the same fire pixel can be detected in several tiles
    let n_raw = all_fires.len();
    let all_fires = dedup_fires( all_fires);
    println!("removed {} duplicate fire pixels from overlapping tiles", n_raw - all_fires.len());

    let (mut high, mut medium, mut low) = (0, 0, 0);
    for (_,f) in &all_fires { match f.conf { odin_orbital::HotspotConfidence::High => high += 1, odin_orbital::HotspotConfidence::Medium => medium += 1, _ => low += 1 } }
    println!("fire pixels: {} (high: {high}, medium: {medium}, low/persistent: {low}), persistent (before dedup): {n_persistent}", all_fires.len());
    for (t,f) in all_fires.iter().take(50) {
        println!("  {} {:9.5},{:8.5} {:?} {:?} biome:{:2} r4:{:.3} r8a:{:.3} r11:{:.3} r12:{:.3}", t.id(), f.lon, f.lat, f.conf, f.algorithm, f.biome, f.r4, f.r8a, f.r11, f.r12);
    }

    if let Some(path) = &ARGS.output { write_geojson( path, &all_fires)? }
    if ARGS.firms { compare_firms( &client, &overpass, bbox, &all_fires).await? }
    Ok(())
}

/// FIRMS products we compare with (VIIRS 375m, Landsat 30m)
const FIRMS_SOURCES: [&str;4] = ["VIIRS_NOAA20_NRT", "VIIRS_NOAA21_NRT", "VIIRS_SNPP_NRT", "LANDSAT_NRT"];

/// max distance (m) between a S2 fire cluster and a FIRMS hotspot to count as match
const MATCH_DIST_M: f64 = 1000.0;

async fn compare_firms (client: &reqwest::Client, overpass: &Overpass, bbox: Option<[f64;4]>, fires: &[(L1cTile,FirePixel)])->Result<()> {
    let config: odin_orbital::firms::FirmsConfig = odin_orbital::load_config( "firms.ron")?;
    let b = bbox.or_else( || overpass.swath_bbox()).ok_or_else( || anyhow!("no overpass bbox"))?;
    let date = overpass.start.format("%Y-%m-%d").to_string();

    // FIRMS hotspots: (source, lon, lat)
    let mut firms: Vec<(&str,f64,f64)> = Vec::new();
    for source in FIRMS_SOURCES {
        let url = format!("{}/usfs/api/area/csv/{}/{source}/{:.3},{:.3},{:.3},{:.3}/1/{date}", config.base_url, config.map_key, b[0], b[1], b[2], b[3]);
        // don't report errors with URL since it contains the MAP_KEY
        let resp = client.get( &url).send().await.map_err( |_| anyhow!("FIRMS request for {source} failed"))?;
        if !resp.status().is_success() { eprintln!("FIRMS request for {source} failed: {}", resp.status()); continue }
        let text = resp.text().await.map_err( |_| anyhow!("FIRMS response for {source} failed"))?;
        let mut rdr = csv::Reader::from_reader( text.as_bytes());
        let headers = rdr.headers()?.clone();
        let (Some(ilat), Some(ilon)) = (headers.iter().position( |h| h == "latitude"), headers.iter().position( |h| h == "longitude")) else {
            eprintln!("unexpected FIRMS response for {source}"); continue
        };
        let mut n = 0;
        for rec in rdr.records().flatten() {
            if let (Some(lat), Some(lon)) = (rec.get(ilat).and_then( |v| v.parse::<f64>().ok()), rec.get(ilon).and_then( |v| v.parse::<f64>().ok())) {
                if overpass_covers( overpass, lon, lat) { firms.push( (source, lon, lat)); n += 1 }
            }
        }
        println!("FIRMS {source}: {n} hotspots within the overpass swath on {date}");
    }

    // cluster S2 fire pixels (single linkage within 100m)
    let clusters = cluster_fires( fires, 100.0);
    let mut n_matched = 0;
    println!("\nS2 fire clusters ({}):", clusters.len());
    for c in &clusters {
        let (lon, lat) = (c.iter().map( |(_,f)| f.lon).sum::<f64>() / c.len() as f64, c.iter().map( |(_,f)| f.lat).sum::<f64>() / c.len() as f64);
        let nearest = firms.iter().map( |(s,flon,flat)| (*s, dist_m( lon, lat, *flon, *flat))).min_by( |a,b| a.1.total_cmp( &b.1));
        let matched = nearest.map( |(_,d)| d <= MATCH_DIST_M).unwrap_or( false);
        if matched { n_matched += 1 }
        let n_high = c.iter().filter( |(_,f)| matches!( f.conf, odin_orbital::HotspotConfidence::High)).count();
        println!("  {:10.5},{:9.5} pixels: {:4} (high: {:4})  nearest FIRMS: {}", lon, lat, c.len(), n_high,
                 nearest.map( |(s,d)| format!("{s} {:.0}m{}", d, if matched {" MATCH"} else {""})).unwrap_or( "-".to_string()));
    }
    println!("{n_matched} of {} S2 clusters have a FIRMS hotspot within {MATCH_DIST_M}m", clusters.len());

    let n_firms_matched = firms.iter().filter( |(_,flon,flat)| fires.iter().any( |(_,f)| dist_m( f.lon, f.lat, *flon, *flat) <= MATCH_DIST_M)).count();
    println!("{n_firms_matched} of {} FIRMS hotspots within the swath have a S2 detection within {MATCH_DIST_M}m (FIRMS detections can be hours apart or below clouds)", firms.len());
    Ok(())
}

fn overpass_covers (overpass: &Overpass, lon: f64, lat: f64)->bool {
    use odin_common::{cartographic::Cartographic, cartesian3::Cartesian3};
    use uom::si::length::meter;
    let p: Cartesian3 = Cartographic::from_degrees( lon, lat, 0.0).into();
    let tp = overpass.closest_track_point( &p);
    (&p - &tp).length() <= overpass.mean_swath_width.get::<meter>()
}

fn dist_m (lon1: f64, lat1: f64, lon2: f64, lat2: f64)->f64 {
    let dx = (lon2 - lon1) * 111_320.0 * ((lat1 + lat2) / 2.0).to_radians().cos();
    let dy = (lat2 - lat1) * 111_320.0;
    (dx*dx + dy*dy).sqrt()
}

fn cluster_fires (fires: &[(L1cTile,FirePixel)], max_dist: f64)->Vec<Vec<(L1cTile,FirePixel)>> {
    let n = fires.len();
    let mut cluster_of: Vec<usize> = (0..n).collect();
    fn find (c: &mut Vec<usize>, i: usize)->usize { let mut r = i; while c[r] != r { r = c[r] } let mut j = i; while c[j] != r { let k = c[j]; c[j] = r; j = k } r }
    for i in 0..n {
        for j in i+1..n {
            if dist_m( fires[i].1.lon, fires[i].1.lat, fires[j].1.lon, fires[j].1.lat) <= max_dist {
                let (a, b) = (find( &mut cluster_of, i), find( &mut cluster_of, j));
                if a != b { cluster_of[a] = b }
            }
        }
    }
    let mut map: HashMap<usize,Vec<(L1cTile,FirePixel)>> = HashMap::new();
    for i in 0..n { let r = find( &mut cluster_of, i); map.entry( r).or_default().push( fires[i].clone()) }
    let mut clusters: Vec<_> = map.into_values().collect();
    clusters.sort_by( |a,b| b.len().cmp( &a.len()));
    clusters
}

/// sum up downloaded bytes per band file name (e.g. "B12") from the GDAL network statistics JSON
fn sum_downloads (v: &Value, file: Option<&str>, acc: &mut HashMap<String,u64>) {
    match v {
        Value::Object(map) => {
            for (k, child) in map {
                if k == "downloaded_bytes" {
                    if let (Some(f), Some(n)) = (file, child.as_u64()) {
                        let band = f.rsplit('/').next().unwrap_or(f).trim_end_matches(".jp2").to_string();
                        *acc.entry( band).or_default() += n;
                    }
                } else if k.ends_with(".jp2") { // only count the per file total (not the per action breakdown)
                    if let Some(m) = child.get("methods") { sum_downloads( m, Some(k), acc) }
                } else {
                    sum_downloads( child, file, acc);
                }
            }
        }
        Value::Array(a) => for c in a { sum_downloads( c, file, acc) },
        _ => {}
    }
}

fn write_geojson (path: &PathBuf, fires: &[(L1cTile,FirePixel)])->Result<()> {
    let features: Vec<Value> = fires.iter().map( |(t,f)| {
        let mut ring: Vec<[f64;2]> = f.corners.iter().map( |(x,y)| [*x,*y]).collect();
        ring.push( ring[0]);
        serde_json::json!({ "type": "Feature",
            "geometry": { "type": "Polygon", "coordinates": [ring] },
            "properties": { "tile": t.id(), "time": t.timestamp.to_rfc3339(), "conf": format!("{:?}", f.conf),
                            "algorithm": format!("{:?}", f.algorithm), "biome": f.biome,
                            "r4": f.r4, "r8a": f.r8a, "r11": f.r11, "r12": f.r12, "persistent": f.persistent } })
    }).collect();
    let mut file = File::create( path)?;
    file.write_all( serde_json::to_string( &serde_json::json!({ "type": "FeatureCollection", "features": features }))?.as_bytes())?;
    println!("wrote {} fire pixels to {}", fires.len(), path.display());
    Ok(())
}

fn parse_bbox (s: &str)->Result<[f64;4]> {
    let vs: Vec<f64> = s.split(',').map( |v| v.trim().parse::<f64>()).collect::<std::result::Result<_,_>>()
        .map_err( |e| anyhow!("invalid bbox '{s}': {e}"))?;
    if vs.len() != 4 || vs[0] >= vs[2] || vs[1] >= vs[3] { return Err( anyhow!("invalid bbox '{s}' (expected west,south,east,north)")) }
    Ok( [vs[0], vs[1], vs[2], vs[3]])
}
