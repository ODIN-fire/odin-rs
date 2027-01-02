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

//! micro service for true color mosaics of orbital satellite overpasses (as built by an [`crate::mosaic_actor::OrbitalMosaicActor`]).
//! Mosaics are served as layers of a WMS endpoint (`<app>/orbital/wms`). This service requires the
//! [`crate::overpass_service::OrbitalOverpassService`] (JS module, satellites and overpasses).
//!
//! Websocket messages: "mosaics" (all published mosaics of a source: `{source:..,mosaics:[..]}`), "mosaicUpdate"
//! (`{updated:[..],removed:[..]}`)

use std::{collections::HashMap, net::SocketAddr, sync::Arc, any::type_name};
use async_trait::async_trait;
use axum::{extract::Query, http::{HeaderMap, Uri}, routing::get};
use odin_actor::prelude::*;
use odin_server::prelude::*;
use odin_gdal::wms_srv::WmsService;
use crate::mosaic_actor::{ExecMosaicSnapshotAction, MosaicStore, OrbitalMosaicActorMsg};

/// a mosaic actor, the WMS it adds its layers to and the satellites it builds mosaics for
#[derive(Clone)]
pub struct OrbitalMosaic {
    pub hactor: ActorHandle<OrbitalMosaicActorMsg>,
    pub wms: Arc<WmsService>,
    pub sat_ids: Vec<u32>,
}

/// the service for (possibly several) mosaic actors. All actors have to use the same WMS (layer names are unique)
pub struct OrbitalMosaicService {
    mosaics: Vec<OrbitalMosaic>,
}

impl OrbitalMosaicService {
    pub fn new (mosaics: Vec<OrbitalMosaic>)->Self { OrbitalMosaicService { mosaics } }
}

#[async_trait]
impl SpaService for OrbitalMosaicService {

    fn add_components (&self, spa: &mut SpaComponents) -> OdinServerResult<()>  {
        // the JS module is provided by the OrbitalOverpassService
        let Some(wms) = self.mosaics.first().map( |m| m.wms.clone()) else { return Ok(()) };
        spa.add_route( |router, spa_server_state| {
            router.route( &format!("/{}/orbital/wms", spa_server_state.name.as_str()), get({
                move |Query(q): Query<HashMap<String,String>>, headers: HeaderMap, uri: Uri| {
                    let wms = wms.clone();
                    async move { wms.handle_wms( &q, &headers, &uri).await }
                }
            }))
        });
        Ok(())
    }

    async fn data_available (&mut self, hself: &ActorHandle<SpaServerMsg>, has_connections: bool, sender_id: &str, data_type: &str) -> OdinServerResult<bool> {
        if data_type != type_name::<MosaicStore>() { return Ok(false) }
        let Some(mosaic) = self.mosaics.iter().find( |m| *m.hactor.id == sender_id) else { return Ok(false) };

        if has_connections {
            let action = dyn_dataref_action!(
                let hself: ActorHandle<SpaServerMsg> = hself.clone() =>
                |store: &MosaicStore| { send_mosaics( hself, None, store).await }
            );
            mosaic.hactor.send_msg( ExecMosaicSnapshotAction(action)).await?;
        }
        Ok(true)
    }

    async fn init_connection (&mut self, hself: &ActorHandle<SpaServerMsg>, is_data_available: bool, conn: &mut WsConnection) -> OdinServerResult<()> {
        if is_data_available {
            for mosaic in &self.mosaics {
                let action = dyn_dataref_action!{
                    let hself: ActorHandle<SpaServerMsg> = hself.clone(),
                    let remote_addr: SocketAddr = conn.remote_addr =>
                    |store: &MosaicStore| { send_mosaics( hself, Some(*remote_addr), store).await }
                };
                mosaic.hactor.send_msg( ExecMosaicSnapshotAction(action)).await?;
            }
        }
        Ok(())
    }
}

async fn send_mosaics (hself: &ActorHandle<SpaServerMsg>, remote_addr: Option<SocketAddr>, store: &MosaicStore) -> std::result::Result<(),odin_action::OdinActionFailure> {
    let ws_msg = ws_msg_from_json( OrbitalMosaicService::mod_path(), "mosaics", &store.to_json());
    if let Some(remote_addr) = remote_addr {
        hself.send_msg( SendWsMsg{remote_addr,ws_msg}).await?;
    } else {
        hself.send_msg( BroadcastWsMsg{ws_msg}).await?;
    }
    Ok(())
}
