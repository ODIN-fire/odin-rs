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

//! tool to inspect AlertWest camera data: list (filtered) cameras of the catalog, show the zoom->FOV calibration and
//! retrieve the latest images of selected cameras

use std::{path::PathBuf, time::Instant};
use anyhow::{Result, anyhow};
use reqwest::Client;
use odin_common::{BoundingBox, define_cli, fs::ensure_writable_dir, net::{download_url, NO_HEADERS}};
use odin_lookout::{alert_west::{get_bytes, parse_catalog, parse_ptz_cameras, AlertWestConfig, AlertWestData}, CameraKind};

define_cli! { ARGS [about="get_alertwest - inspect AlertWest camera data"] =
    bbox: Option<String> [help="only cameras in 'west,south,east,north' (degrees)", long, allow_hyphen_values=true],
    name: Option<String> [help="only cameras whose name or id contains this (case insensitive)", short, long],
    ptz: bool [help="only PTZ cameras", long],
    calibration: bool [help="show zoom->FOV calibration of PTZ camera types", short, long],
    images: Option<PathBuf> [help="retrieve latest images of listed cameras into this directory", long],
    max: usize [help="max number of listed cameras", long, default_value="100"]
}

#[tokio::main]
async fn main ()->Result<()> {
    let config = AlertWestConfig::default();
    let client = Client::new();

    let t0 = Instant::now();
    let bytes = get_bytes( &client, &config.catalog_url).await?;
    let catalog = parse_catalog( &bytes)?;
    println!("catalog: {} cameras ({:.0}kB in {:.1}s)", catalog.len(), bytes.len() as f64 / 1024.0, t0.elapsed().as_secs_f64());

    let t0 = Instant::now();
    let bytes = get_bytes( &client, &config.cameras_url).await?;
    let ptz = parse_ptz_cameras( &bytes)?;
    println!("PTZ states: {} cameras ({:.0}kB in {:.1}s)", ptz.len(), bytes.len() as f64 / 1024.0, t0.elapsed().as_secs_f64());

    let mut data = AlertWestData::new( config, 15000.0);
    data.set_catalog( catalog);
    data.set_ptz( ptz);

    if ARGS.calibration {
        println!("\nzoom->FOV calibration (fov = 2·atan( tan(fov_max/2) / (1 + k·(zoom-1)))):");
        let mut models: Vec<_> = data.fov_models.iter().collect();
        models.sort_by( |a,b| b.1.n.cmp( &a.1.n));
        for (typ, m) in models {
            println!("  type {typ:>3}: fov_max {:6.2}°  k {:.6}  ({} zoomed samples)  fov(1000) {:5.2}°", m.fov_max, m.k, m.n, m.fov(1000.0));
        }
    }

    let bbox: Option<BoundingBox<f64>> = match &ARGS.bbox {
        Some(s) => {
            let v: Vec<f64> = s.split(',').map( |x| x.trim().parse::<f64>()).collect::<std::result::Result<_,_>>()?;
            if v.len() != 4 { return Err( anyhow!("bbox needs 4 values")) }
            Some( BoundingBox::new( v[0], v[1], v[2], v[3]))
        }
        None => None
    };
    let name = ARGS.name.as_ref().map( |n| n.to_lowercase());

    let mut infos: Vec<_> = data.infos().into_iter()
        .filter( |c| bbox.as_ref().map( |b| c.is_in( b)).unwrap_or(true))
        .filter( |c| name.as_ref().map( |n| c.name.to_lowercase().contains( n) || c.id.to_lowercase().contains( n)).unwrap_or(true))
        .filter( |c| !ARGS.ptz || c.kind == CameraKind::Ptz)
        .collect();
    infos.sort_by( |a,b| a.name.cmp( &b.name));
    println!("\n{} matching cameras", infos.len());

    if let Some(dir) = &ARGS.images { ensure_writable_dir( dir)?; }

    for info in infos.iter().take( ARGS.max) {
        let camera = data.camera( &info.id);
        let (fov, tilt, zoom) = camera.as_ref().map( |c| (c.fov_angle.degrees(), c.tilt.map( |t| t.degrees()), c.zoom)).unwrap_or( (info.max_fov, None, None));
        println!("{:<28} {:<7} {:<8} {:<12} {:9.5},{:10.5} {:5.0}m  az {:6.1}° tilt {:>6} zoom {:>6} fov {:5.1}°  {}",
            info.key.as_ref(), info.kind.as_str(), if info.online {"online"} else {"offline"}, info.provider.as_deref().unwrap_or("-"),
            info.lat, info.lon, info.alt, info.azimut.unwrap_or(0.0),
            tilt.map( |t| format!("{t:.1}")).unwrap_or("-".into()), zoom.map( |z| format!("{z:.1}x")).unwrap_or("-".into()), fov, info.name);

        if let Some(dir) = &ARGS.images && let Some(camera) = &camera && let Some(url) = &camera.image_url {
            let path = dir.join( odin_lookout::image_filename( &camera.id, camera.last_update));
            match download_url( &client, url, NO_HEADERS, &path).await {
                Ok(len) => println!("    -> {path:?} ({len} bytes)"),
                Err(e) => eprintln!("    failed to retrieve {url}: {e}")
            }
        }
    }
    if infos.len() > ARGS.max { println!("..({} more)", infos.len() - ARGS.max); }

    Ok(())
}
