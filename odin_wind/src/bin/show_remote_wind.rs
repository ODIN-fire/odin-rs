/*
 * Copyright © 2025, United States Government, as represented by the Administrator of
 * the National Aeronautics and Space Administration. All rights reserved.
 *
 * The “ODIN” software is licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License. You may obtain a copy
 * of the License at http://www.apache.org/licenses/LICENSE-2.0.
 *
 * Unless required by applicable law or agreed to in writing, software distributed under
 * the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND,
 * either express or implied. See the License for the specific language governing permissions
 * and limitations under the License.
 */

#![allow(unused)]

/// example application to show WindNinja computed micro grid wind from an external server

use odin_actor::prelude::*;
use odin_server::prelude::*;
use odin_share::prelude::*;
use odin_wind::{
    actor::{WindActorMsg, server_subscribe_action, server_update_action},
    server_client::WindServerClient,
    service::WindService
};

run_actor_system!( actor_system => {
    let pre_server = PreActorHandle::with_bounds( &actor_system, "server", server_channel_bounds());

    // open the shared item store - the JS module only allows forecast region requests for shared GeoRects
    let shared_store = SharedStore::open( &odin_share::load_config( "shared_store.ron")?).await?;

    let hwind = spawn_actor!( actor_system, "wind", WindServerClient::new(
        odin_wind::load_config("wind_client.ron")?,
        server_subscribe_action( pre_server.to_actor_handle()),
        server_update_action( pre_server.to_actor_handle())
    ))?;

    let hserver = spawn_pre_actor!( actor_system, pre_server, SpaServer::new(
        odin_server::load_config("spa_server.ron")?,
        "wind",
        SpaServiceList::new()
            .add( build_service!( let shared_store = shared_store.clone() => ShareService::new( shared_store)) )
            .add( build_service!( => WindService::new( hwind) ))
    ))?;

    Ok(())
});
