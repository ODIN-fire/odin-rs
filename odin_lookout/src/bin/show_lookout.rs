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

//! stand-alone web server for `odin_lookout` cameras

use odin_actor::prelude::*;
use odin_server::prelude::*;
use odin_common::{define_cli, report_config_error};
use odin_lookout::{
    actor::{LookoutActor, server_send_action}, lookout_service::LookoutService, create_connectors, load_config, LookoutConfig
};

define_cli! { ARGS [about="show_lookout - web server for odin_lookout cameras"] =
    config: String [help="LookoutConfig file", short, long, default_value="lookout.ron"]
}

run_actor_system!( actor_system => {
    odin_scrub::start_scrubber( odin_scrub::load_config("scrub.ron")?)?; // run cache cleanup background thread

    let config: LookoutConfig = load_config( &ARGS.config)?;
    if let Some(dem) = &config.dem && let Err(e) = dem.check() {
        report_config_error( format!("DEM {dem:?} of {} not usable (no viewsheds or server side view tracking): {e}", ARGS.config));
    }
    let dem = config.dem.clone();
    let connectors = create_connectors( &config);

    let pre_lookout = PreActorHandle::new( &actor_system, "lookout");
    let hlookout = pre_lookout.to_actor_handle();

    let hserver = spawn_actor!( actor_system, "server",
        SpaServer::new(
            odin_server::load_config("spa_server.ron")?,
            "lookout",
            SpaServiceList::new()
                .add( build_service!( let dem = dem.clone() => LookoutService::new( hlookout, dem) ))
        )
    )?;

    let _hlookout = spawn_pre_actor!( actor_system, pre_lookout,
        LookoutActor::new( config, connectors, server_send_action( hserver.clone()))
    )?;

    Ok(())
});
