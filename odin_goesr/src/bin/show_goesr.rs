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

//! stand-alone GOES-R server with hotspots (FDCC), GeoColor imagery and GLM lightning data

use odin_actor::prelude::*;
use odin_common::define_cli;
use odin_server::prelude::*;
use odin_goesr::{GoesrService, load_config, actor::spawn_goesr_hotspot_actors, goesr_service::{spawn_goesr_geoclr_actor, spawn_goesr_glm_actor}};

define_cli! { ARGS [about="show GOES-R hotspots, GeoColor imagery and GLM lightning"] =
    geoclr: String [help="filename of GoesrGeoClrActorConfig", long, default_value="goesr_geoclr.ron"],
    glm: String [help="filename of GoesrGlmActorConfig", long, default_value="goesr_glm.ron"]
}

run_actor_system!( actor_system => {
    let pre_server = PreActorHandle::with_bounds( &actor_system, "server", server_channel_bounds());

    let sat_configs = vec![ "goes_18.ron", "goes_19.ron" ];
    let sats = spawn_goesr_hotspot_actors( &mut actor_system, pre_server.to_actor_handle(), &sat_configs, "fdcc")?;
    let geoclr = spawn_goesr_geoclr_actor( &mut actor_system, pre_server.to_actor_handle(), "geoclr", load_config( &ARGS.geoclr)?)?;
    let glm = spawn_goesr_glm_actor( &mut actor_system, pre_server.to_actor_handle(), "glm", load_config( &ARGS.glm)?)?;

    let _hserver = spawn_pre_actor!( actor_system, pre_server, SpaServer::new(
        odin_server::load_config("spa_server.ron")?,
        "goesr",
        SpaServiceList::new()
            .add( build_service!( => GoesrService::new( sats).with_geoclr( geoclr).with_glm( glm)) )
    ))?;

    Ok(())
});
