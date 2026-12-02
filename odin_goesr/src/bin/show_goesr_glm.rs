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

//! stand-alone GOES-R server that only shows GLM lightning data (flashes and flash extent density)

use odin_actor::prelude::*;
use odin_common::define_cli;
use odin_server::prelude::*;
use odin_goesr::{GoesrService, load_config, goesr_service::spawn_goesr_glm_actor};

define_cli! { ARGS [about="show GOES-R GLM lightning data"] =
    glm: String [help="filename of GoesrGlmActorConfig", long, default_value="goesr_glm.ron"]
}

run_actor_system!( actor_system => {
    let pre_server = PreActorHandle::with_bounds( &actor_system, "server", server_channel_bounds());

    let glm = spawn_goesr_glm_actor( &mut actor_system, pre_server.to_actor_handle(), "glm", load_config( &ARGS.glm)?)?;

    let _hserver = spawn_pre_actor!( actor_system, pre_server, SpaServer::new(
        odin_server::load_config("spa_server.ron")?,
        "goesr",
        SpaServiceList::new()
            .add( build_service!( => GoesrService::new( vec![]).with_glm( glm)) )
    ))?;

    Ok(())
});
