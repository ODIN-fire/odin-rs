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

//! delta edge server that computes Sentinel-2 hotspots from L1C tiles and publishes them per satellite/overpass
//! (see `odin_server::delta_edge`). User servers import them with an `EdgeHotspotImporter` (configured by the `edge`
//! field of their `sentinel-2_hotspots.ron`)

use odin_actor::prelude::*;
use odin_build::pkg_data_dir;
use odin_common::define_cli;
use odin_server::{ServerConfig, delta_edge::{DeltaEdgeConfig, DeltaEdgeServer, DeltaEdgeStore}};
use odin_orbital::{load_config, load_region_config, sentinel2_edge::spawn_s2_edge_actors, sentinel2_hotspots::Sentinel2HotspotConfig};

define_cli! { ARGS [about="Sentinel-2 hotspot delta edge server"] =
    region: String [help="filename of region config", short, long, default_value="conus.ron"],
    config: String [help="filename of Sentinel2HotspotConfig", short, long, default_value="sentinel-2_hotspots.ron"],
    server: String [help="filename of ServerConfig", short, long, default_value="s2_edge_server.ron"],
    edge: String [help="filename of DeltaEdgeConfig", short, long, default_value="s2_delta_edge.ron"],
    name: String [help="server name (first URL path element)", short, long, default_value="s2_hotspots"],
    sat_infos: Vec<String> [help="filenames of Sentinel-2 OrbitalSatelliteInfo configs (default: S2A,S2B,S2C)"]
}

run_actor_system!( actor_system => {
    let pre_edge = PreActorHandle::with_bounds( &actor_system, "edge", server_channel_bounds());

    let region = load_region_config( &ARGS.region)?;
    let s2_config: Sentinel2HotspotConfig = load_config( &ARGS.config)?;
    if s2_config.edge.is_some() { eprintln!("ignoring 'edge' field of {} (this is the edge server)", ARGS.config) }

    let sats: Vec<&str> = if ARGS.sat_infos.is_empty() {
        vec!["sentinel-2a_msi.ron", "sentinel-2b_msi.ron", "sentinel-2c_msi.ron"]
    } else {
        ARGS.sat_infos.iter().map( |s| s.as_str()).collect()
    };
    let products = spawn_s2_edge_actors( &mut actor_system, pre_edge.to_actor_handle(), region, s2_config, &sats)?;

    let server_config: ServerConfig = load_config( &ARGS.server)?;
    let edge_config: DeltaEdgeConfig = load_config( &ARGS.edge)?;
    let products: Vec<&str> = products.iter().map( |s| s.as_str()).collect();
    let store = DeltaEdgeStore::open( pkg_data_dir!().join( &ARGS.name), edge_config, &products)?;

    let _hedge = spawn_pre_actor!( actor_system, pre_edge, DeltaEdgeServer::new( server_config, &ARGS.name, store))?;
    Ok(())
});
