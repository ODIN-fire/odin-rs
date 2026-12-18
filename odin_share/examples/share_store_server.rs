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

//! minimal server with a SQLite store based ShareService (no actor needed for the store). The document includes the
//! odin_server `test_ui.js` module, which has a "shared items" panel to test the generic share UI elements.
//! usage: `share_store_server [--db <path>] [--port <port>] [--ui]`. Without `--db` the `shared_store.ron` config is used.
//! `--ui` adds the (Cesium based) odin_share data/role UI

use std::{net::SocketAddr, path::PathBuf};
use async_trait::async_trait;
use odin_actor::prelude::*;
use odin_server::prelude::*;
use odin_share::{share_service::ShareService, store::{SharedStore, SharedStoreConfig}};

fn has_flag (name: &str)->bool { std::env::args().any( |a| a == name) }

fn arg (name: &str)->Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter().position( |a| a == name).and_then( |i| args.get(i+1).cloned())
}

/// adds the odin_server test_ui.js module to the document
struct TestUiPage {}

#[async_trait]
impl SpaService for TestUiPage {
    fn add_dependencies (&self, spa_builder: SpaServiceList)->SpaServiceList {
        spa_builder.add( build_service!( => UiService::new()))
    }

    fn add_components (&self, spa: &mut SpaComponents)->OdinServerResult<()> {
        spa.add_module( "./asset/odin_server/test_ui.js");
        Ok(())
    }
}

run_actor_system!( actor_system => {
    let store_config = match arg("--db") {
        Some(db) => SharedStoreConfig::with_db( PathBuf::from(db)),
        None => odin_share::load_config( "shared_store.ron")?
    };
    let store = SharedStore::open( &store_config).await?;

    let mut server_config: odin_server::ServerConfig = odin_server::load_config( "spa_server.ron")?;
    if let Some(port) = arg("--port") {
        server_config.sock_addr = SocketAddr::new( server_config.sock_addr.ip(), port.parse()?).into();
    }

    let with_ui = has_flag("--ui"); // the data/role UI needs Cesium
    let _hserver = spawn_actor!( actor_system, "server", SpaServer::new(
        server_config,
        "share",
        SpaServiceList::new()
            .add( build_service!( let store = store.clone() => ShareService::new( store).with_ui( with_ui)))
            .add( build_service!( => TestUiPage{}))
    ))?;

    Ok(())
});
