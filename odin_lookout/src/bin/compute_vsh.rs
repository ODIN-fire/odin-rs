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

//! pre-compute viewshed polygons of selected fixed (PTZ, static) cameras. Results are stored as the same
//! `$ODIN_ROOT/data/odin_lookout/vsh/<source>/<id>__<lon>_<lat>__<height>m.geojson.gz` files the server creates for on-demand
//! viewshed requests (and uses if they exist), with the viewshed parameters and DEM of the `LookoutConfig`. Cameras are
//! either the configured cameras of the `LookoutConfig`, explicit camera keys or all cameras within a bounding box.
//! Camera positions are taken from the current source data (e.g. ALERTWest catalog and PTZ states, ALERTCalifornia cameras)

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Instant};
use anyhow::{Result, anyhow};
use reqwest::Client;
use odin_common::{BoundingBox, define_cli, fs::EnvPathBuf, report_config_error};
use odin_dem::DemSource;
use odin_lookout::{
    alert_west::{AlertWestData, parse_catalog, parse_ptz_cameras}, alert_ca::{AlertCaData, parse_cameras}, get_bytes, load_config,
    viewshed::{compute_fixed_viewshed, fixed_vsh_path}, Camera, CameraKind, LookoutConfig, SourceConfig
};

define_cli! { ARGS [about="compute_vsh - pre-compute viewshed GeoJSON polygons of odin_lookout cameras"] =
    config: String [help="LookoutConfig with viewshed parameters, DEM, camera heights and (default) cameras to process", short, long, default_value="lookout.ron"],
    keys: Option<String> [help="comma separated keys ('<source>/<id>' or '<id>' of default source) of cameras to process", short, long],
    bbox: Option<String> [help="process all PTZ cameras within 'west,south,east,north' (degrees)", long, allow_hyphen_values=true],
    include_static: bool [help="include static cameras in --bbox selection", long],
    force: bool [help="re-compute viewsheds that are already stored", short, long],
    list: bool [help="only list selected cameras and their viewshed files", short, long],
    dem: Option<String> [help="odin_dem server URL or DEM VRT file (default: dem of LookoutConfig)", long]
}

#[tokio::main]
async fn main ()->Result<()> {
    let config: LookoutConfig = load_config( &ARGS.config)?;
    let dem = get_dem_source( &config)?;

    let all_cameras = get_source_cameras( &config).await?;
    let mut cameras = select_cameras( &config, &all_cameras)?;
    cameras.sort_by( |a,b| a.key.cmp( &b.key));

    let attrs = config.all_camera_attrs();
    for camera in &mut cameras {
        camera.set_attrs( &attrs.get( &camera.key).cloned().unwrap_or_else( || config.default_attrs()));
    }

    let (mut n_computed, mut n_skipped, mut n_failed) = (0, 0, 0);
    for camera in cameras {
        let path = fixed_vsh_path( &camera);
        let is_stored = path.is_file();

        if ARGS.list {
            println!("{:<20} {:<7} {:<32} {:4.0}m  {}{:?}", camera.key.as_ref(), camera.kind.as_str(), camera.name,
                     camera.height_above_ground, if is_stored {""} else {"(not stored) "}, path);
            continue
        }
        if is_stored && !ARGS.force {
            println!("{}: skipped, {path:?} exists", camera.key);
            n_skipped += 1;
            continue
        }

        let t0 = Instant::now();
        let key = camera.key.clone();
        let dem = dem.clone();
        let config = config.viewshed.clone();
        let rt = tokio::runtime::Handle::current();
        match tokio::task::spawn_blocking( move || compute_fixed_viewshed( &camera, &config, &dem, &rt)).await? {
            Ok(Some(path)) => { println!("{key}: {path:?} ({:.1}s)", t0.elapsed().as_secs_f64()); n_computed += 1; }
            Ok(None) => { eprintln!("{key}: no visible terrain (outside of DEM coverage?)"); n_failed += 1; }
            Err(e) => { eprintln!("{key}: failed to compute viewshed: {e}"); n_failed += 1; }
        }
    }

    if !ARGS.list { println!("{n_computed} viewsheds computed, {n_skipped} skipped, {n_failed} failed"); }
    if n_failed > 0 { Err( anyhow!("{n_failed} viewsheds failed")) } else { Ok(()) }
}

fn get_dem_source (config: &LookoutConfig)->Result<DemSource> {
    let dem = match &ARGS.dem {
        Some(s) if s.starts_with("http://") || s.starts_with("https://") => DemSource::Server( s.clone()),
        Some(s) => DemSource::File( EnvPathBuf( PathBuf::from(s))),
        None => config.dem.clone().ok_or_else( || {
            report_config_error( format!("no dem in {} (use --dem)", ARGS.config));
            anyhow!("no DEM")
        })?
    };
    if let Err(e) = dem.check() {
        report_config_error( format!("DEM {dem:?} not usable: {e}"));
        return Err( anyhow!("DEM not usable"))
    }
    Ok(dem)
}

/// the current (fixed and mobile) cameras of all configured sources
async fn get_source_cameras (config: &LookoutConfig)->Result<HashMap<Arc<str>,Camera>> {
    let client = Client::new();
    let mut cameras = HashMap::new();

    for sc in &config.sources {
        match sc {
            SourceConfig::AlertWest(c) => {
                let mut data = AlertWestData::new( c.clone(), config.fov_dist);
                data.set_catalog( parse_catalog( &get_bytes( &client, &c.catalog_url).await?)?);
                data.set_ptz( parse_ptz_cameras( &get_bytes( &client, &c.cameras_url).await?)?);
                for info in data.infos() {
                    if let Some(camera) = data.camera( &info.id) { cameras.insert( camera.key.clone(), camera); }
                }
            }
            SourceConfig::AlertCa(c) => {
                let mut data = AlertCaData::new( c.clone(), config.fov_dist);
                data.set_cameras( parse_cameras( &get_bytes( &client, &c.cameras_url).await?)?);
                for info in data.infos() {
                    if let Some(camera) = data.camera( &info.id) { cameras.insert( camera.key.clone(), camera); }
                }
            }
        }
    }
    Ok(cameras)
}

/// the fixed cameras selected by command line arguments (configured cameras if there are none)
fn select_cameras (config: &LookoutConfig, all_cameras: &HashMap<Arc<str>,Camera>)->Result<Vec<Camera>> {
    let mut selected: Vec<Camera> = Vec::new();

    if let Some(bbox) = &ARGS.bbox {
        let bbox = parse_bbox( bbox)?;
        selected.extend( all_cameras.values()
            .filter( |c| c.kind == CameraKind::Ptz || (ARGS.include_static && c.kind == CameraKind::Static))
            .filter( |c| c.info().is_in( &bbox))
            .cloned());
    }

    let keys: Vec<Arc<str>> = if let Some(keys) = &ARGS.keys {
        keys.split(',').map( |k| config.resolve_key( k.trim())).collect()
    } else if ARGS.bbox.is_none() {
        config.all_camera_attrs().into_keys().collect()
    } else {
        Vec::new()
    };

    for key in keys {
        match all_cameras.get( &key) {
            Some(c) if c.kind.is_mobile() => eprintln!("{key}: skipped mobile camera"),
            Some(c) => if !selected.iter().any( |s| s.key == key) { selected.push( c.clone()) },
            None => eprintln!("{key}: no camera data")
        }
    }
    Ok(selected)
}

fn parse_bbox (s: &str)->Result<BoundingBox<f64>> {
    let v: Vec<f64> = s.split(',').map( |x| x.trim().parse::<f64>()).collect::<std::result::Result<_,_>>()?;
    if v.len() != 4 { return Err( anyhow!("bbox needs 4 values: west,south,east,north")) }
    Ok( BoundingBox::new( v[0], v[1], v[2], v[3]))
}
