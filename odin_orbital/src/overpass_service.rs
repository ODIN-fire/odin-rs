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

//! micro service for orbital satellites and their overpasses (as computed by [`crate::overpass_actor::OverpassActor`]s). This is the base
//! service of all orbital data product services (hotspots, mosaics) since it provides the `odin_orbital.js` module,
//! the satellite list and the `orbital-data/` route to retrieve cached files (overpass tracks, data products).
//!
//! Websocket messages: "satellites" (sent first on each connection), "overpasses" (collapsed overpasses without tracks)

use std::{net::SocketAddr, fs, sync::Arc, any::type_name};
use async_trait::async_trait;
use axum::{
    http::StatusCode,
    routing::get,
    extract::Path as AxumPath,
    response::{Response, IntoResponse},
};
use odin_actor::prelude::*;
use odin_common::json_writer::JsonWriter;
use odin_server::prelude::*;
use odin_cesium::ImgLayerService;
use crate::{
    PKG_CACHE_DIR, OrbitalSatelliteInfo, load_asset,
    overpass_actor::{ExecOverpassSnapshotAction, OverpassActorMsg, OverpassStore}
};

pub struct OverpassSat {
    pub sat_info: Arc<OrbitalSatelliteInfo>,
    pub hupdater: ActorHandle<OverpassActorMsg>
}

impl OverpassSat {
    pub fn new (sat_info: Arc<OrbitalSatelliteInfo>, hupdater: ActorHandle<OverpassActorMsg>)->Self {
        OverpassSat { sat_info, hupdater }
    }
}

pub struct OrbitalOverpassService {
    satellites: Vec<OverpassSat>,
}

impl OrbitalOverpassService {
    pub fn new (satellites: Vec<OverpassSat>)->Self { OrbitalOverpassService { satellites } }

    async fn data_handler (path: AxumPath<String>) -> Response {
        let pathname = PKG_CACHE_DIR.join( path.as_str());
        if pathname.is_file() {
            match fs::read( &pathname) {
                Ok(bytes) => (StatusCode::OK, bytes).into_response(),
                Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "sat data not readable").into_response()
            }
        } else {
            (StatusCode::NOT_FOUND, "sat data not found").into_response()
        }
    }
}

#[async_trait]
impl SpaService for OrbitalOverpassService {

    fn add_dependencies (&self, spa_builder: SpaServiceList) -> SpaServiceList {
        spa_builder.add( build_service!( => ImgLayerService::new()))
    }

    fn add_components (&self, spa: &mut SpaComponents) -> OdinServerResult<()>  {
        spa.add_assets( self_crate!(), load_asset);

        spa.add_module( asset_uri!( "odin_orbital_config.js"));
        spa.add_module( asset_uri!( "odin_orbital.js" ));

        spa.add_route( |router, spa_server_state| {
            router.route( &format!("/{}/orbital-data/{{*unmatched}}", spa_server_state.name.as_str()), get(Self::data_handler))
        });

        Ok(())
    }

    async fn data_available (&mut self, hself: &ActorHandle<SpaServerMsg>, has_connections: bool, sender_id: &str, data_type: &str) -> OdinServerResult<bool> {
        if data_type != type_name::<OverpassStore>() { return Ok(false) }

        if let Some(sat) = self.satellites.iter().find( |s| *s.hupdater.id == sender_id) {
            if has_connections { // broadcast overpasses to all current connections
                let action = dyn_dataref_action!(
                    let hself: ActorHandle<SpaServerMsg> = hself.clone() =>
                    |store: &OverpassStore| { send_overpasses( hself, None, store).await }
                );
                sat.hupdater.send_msg( ExecOverpassSnapshotAction(action)).await?;
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }

    async fn init_connection (&mut self, hself: &ActorHandle<SpaServerMsg>, is_data_available: bool, conn: &mut WsConnection) -> OdinServerResult<()> {
        let remote_addr = conn.remote_addr;

        // no matter if we already have data we send our list of satellites (once). This has to be the first message
        send_sat_infos( &hself, remote_addr, &self.satellites).await?;

        if is_data_available {
            for sat in &self.satellites {
                let action = dyn_dataref_action!{
                    let hself: ActorHandle<SpaServerMsg> = hself.clone(),
                    let remote_addr: SocketAddr = remote_addr =>
                    |store: &OverpassStore| { send_overpasses( hself, Some(*remote_addr), store).await }
                };
                sat.hupdater.send_msg( ExecOverpassSnapshotAction(action)).await?;
            }
        }

        Ok(())
    }
}

async fn send_sat_infos (hself: &ActorHandle<SpaServerMsg>, remote_addr: SocketAddr, satellites: &[OverpassSat]) -> OdinActorResult<()> {
    let mut w = JsonWriter::with_capacity( satellites.len() * 64);
    w.write_array(|w| {
        for s in satellites { s.sat_info.write_basic_json_to( w) }
    });
    let ws_msg = ws_msg_from_json( OrbitalOverpassService::mod_path(), "satellites", &w.to_string());
    hself.send_msg( SendWsMsg{remote_addr,ws_msg}).await
}

async fn send_overpasses (hself: &ActorHandle<SpaServerMsg>, remote_addr: Option<SocketAddr>, store: &OverpassStore) -> std::result::Result<(),odin_action::OdinActionFailure> {
    let ws_msg = ws_msg_from_json( OrbitalOverpassService::mod_path(), "overpasses", &store.serialize_collapsed_overpasses());

    if let Some(remote_addr) = remote_addr {
        hself.send_msg( SendWsMsg{remote_addr,ws_msg}).await?;
    } else {
        hself.send_msg( BroadcastWsMsg{ws_msg}).await?;
    }
    Ok(())
}
