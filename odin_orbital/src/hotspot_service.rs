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

//! micro service for hotspots of orbital satellites (as imported by [`crate::hotspot_actor::OrbitalHotspotActor`]s). This service requires
//! the [`crate::overpass_service::OrbitalOverpassService`], which provides the `odin_orbital.js` module, the satellite
//! list and the overpasses the hotspots refer to (use [`crate::hotspot_actor::OrbitalActors::add_services`] to add both).
//!
//! Websocket messages: "hotspots" (collapsed hotspot lists - clients retrieve the full lists through `orbital-data/`)

use std::{net::SocketAddr, sync::Arc, any::type_name};
use async_trait::async_trait;
use odin_actor::prelude::*;
use odin_server::prelude::*;
use crate::{
    OrbitalSatelliteInfo,
    hotspot_actor::{HotspotActorData, OrbitalHotspotActorMsg, ExecSnapshotAction},
};

pub struct HotspotSat {
    pub sat_info: Arc<OrbitalSatelliteInfo>,
    pub hupdater: ActorHandle<OrbitalHotspotActorMsg>
}

impl HotspotSat {
    pub fn new (sat_info: Arc<OrbitalSatelliteInfo>, hupdater: ActorHandle<OrbitalHotspotActorMsg>)->Self {
        HotspotSat { sat_info, hupdater }
    }
}

pub struct OrbitalHotspotService {
    satellites: Vec<HotspotSat>,
}

impl OrbitalHotspotService {
    pub fn new (satellites: Vec<HotspotSat>)->Self { OrbitalHotspotService { satellites } }
}

#[async_trait]
impl SpaService for OrbitalHotspotService {

    fn add_components (&self, spa: &mut SpaComponents) -> OdinServerResult<()>  {
        Ok(()) // the JS module and data route are provided by the OrbitalOverpassService
    }

    async fn data_available (&mut self, hself: &ActorHandle<SpaServerMsg>, has_connections: bool, sender_id: &str, data_type: &str) -> OdinServerResult<bool> {
        if data_type != type_name::<HotspotActorData>() { return Ok(false) }

        if let Some(sat) = self.satellites.iter().find( |s| *s.hupdater.id == sender_id) {
            if has_connections { // broadcast hotspots to all current connections
                let action = dyn_dataref_action!(
                    let hself: ActorHandle<SpaServerMsg> = hself.clone() =>
                    |data: &HotspotActorData| { send_hotspots( hself, None, data).await }
                );
                sat.hupdater.send_msg( ExecSnapshotAction(action)).await?;
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }

    async fn init_connection (&mut self, hself: &ActorHandle<SpaServerMsg>, is_data_available: bool, conn: &mut WsConnection) -> OdinServerResult<()> {
        if is_data_available {
            let remote_addr = conn.remote_addr;
            for sat in &self.satellites {
                let action = dyn_dataref_action!{
                    let hself: ActorHandle<SpaServerMsg> = hself.clone(),
                    let remote_addr: SocketAddr = remote_addr =>
                    |data: &HotspotActorData| { send_hotspots( hself, Some(*remote_addr), data).await }
                };
                sat.hupdater.send_msg( ExecSnapshotAction(action)).await?;
            }
        }
        Ok(())
    }
}

async fn send_hotspots (hself: &ActorHandle<SpaServerMsg>, remote_addr: Option<SocketAddr>, data: &HotspotActorData) -> std::result::Result<(),odin_action::OdinActionFailure> {
    let ws_msg = ws_msg_from_json( OrbitalHotspotService::mod_path(), "hotspots", &data.serialize_collapsed_hotspots());

    if let Some(remote_addr) = remote_addr {
        hself.send_msg( SendWsMsg{remote_addr,ws_msg}).await?;
    } else {
        hself.send_msg( BroadcastWsMsg{ws_msg}).await?;
    }
    Ok(())
}
