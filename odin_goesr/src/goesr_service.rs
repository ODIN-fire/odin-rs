/*
 * Copyright © 2024, United States Government, as represented by the Administrator of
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

//! the SpaService for GOES-R data: hotspots (FDCC) of the configured satellites and (optionally) GeoColor time steps
//! of a [`GoesrGeoClrActor`], which are served as dynamic layers of our WMS endpoint (`goesr/wms`)

use std::{net::SocketAddr, any::type_name, collections::HashMap, path::PathBuf, sync::Arc};
use async_trait::async_trait;
use axum::{http::{HeaderMap, Uri}, routing::get, extract::Query};
use serde::{Serialize,Deserialize};

use odin_build::prelude::*;
use odin_actor::prelude::*;
use odin_server::prelude::*;
use odin_cesium::ImgLayerService;
use odin_common::fs::EnvPathBuf;
use odin_gdal::wms_srv::{WmsLayer, WmsLayerConfig, WmsService, WmsStyleConfig};

use crate::{
    load_asset, GoesrHotspotImportActorMsg, GoesrHotspotStore, ExecSnapshotAction,
    geo_clr::{GoesrGeoClrActor, GoesrGeoClrActorConfig, GoesrGeoClrActorMsg, ExecGeoClrSnapshotAction, GeoClrEntry, GeoClrStore, GeoClrUpdate},
    glm::{GoesrGlmActor, GoesrGlmActorConfig, GoesrGlmActorMsg, ExecGlmSnapshotAction, GlmStore, GlmUpdate, default_glm_file_dir},
};

//--- aux types for creating JSON messages

#[derive(Debug,Serialize,Deserialize)]
#[serde(rename_all(serialize = "camelCase"))]
pub struct GoesrSatelliteInfo {
    pub sat_id: u32,
    pub name: String,
    pub description: String,
    pub show: bool,
}

pub struct GoesrHotspotSat {
    pub info: GoesrSatelliteInfo,
    pub hupdater: ActorHandle<GoesrHotspotImportActorMsg>
}

impl GoesrHotspotSat {
    pub fn new( info: GoesrSatelliteInfo, hupdater: ActorHandle<GoesrHotspotImportActorMsg>)->Self { GoesrHotspotSat { info, hupdater } }
}

/* #region GeoColor WMS **********************************************************************************************/

/// the WMS of GeoColor time steps. This is shared between the server actions of the GoesrGeoClrActor (which add and
/// remove layers) and the GoesrService (which serves WMS requests)
pub struct GoesrGeoClrWms {
    pub wms: Arc<WmsService>,
}

impl GoesrGeoClrWms {
    pub fn new (config: &GoesrGeoClrActorConfig)->Arc<Self> {
        let cache_dir: PathBuf = pkg_cache_dir!().join("geoclr").join("wms");
        Arc::new( GoesrGeoClrWms { wms: Arc::new( WmsService::new( config.wms.clone(), cache_dir, None)) })
    }

    /// add the WMS layer of a time step. Note this is blocking (opens the GeoTIFF)
    pub fn add_entry (&self, entry: &GeoClrEntry)->odin_gdal::errors::Result<()> {
        let lc = WmsLayerConfig {
            name: entry.layer_name(),
            title: format!("GOES-R GeoColor {} {}", entry.product, entry.date.format("%Y-%m-%d %H:%M:%SZ")),
            descr: None,
            path: EnvPathBuf( entry.path.clone()),
            nodata: vec![],
            styles: vec![ WmsStyleConfig::Rgba ],
        };
        self.wms.add_layer( WmsLayer::new( &lc, None)?);
        Ok(())
    }

    /// update WMS layers (removed ones first). Errors are reported but don't stop processing
    pub fn apply_update (&self, update: &GeoClrUpdate) {
        for e in &update.removed { self.wms.remove_layer( &e.layer_name()); }
        if let Err(err) = self.add_entry( &update.added) { eprintln!("failed to add GeoColor WMS layer {}: {err}", update.added.layer_name()) }
    }
}

/// all GeoColor time steps (newest first)
pub fn geoclr_snapshot_msg (store: &GeoClrStore)->String {
    ws_msg_from_json( GoesrService::mod_path(), "geoclrSnapshot", &store.json_value().to_string())
}

/// a new GeoColor time step and the layer names of the ones it replaced
pub fn geoclr_update_msg (update: &GeoClrUpdate)->String {
    ws_msg_from_json( GoesrService::mod_path(), "geoclrUpdate", &update.json_value().to_string())
}

/// init_action of the GoesrGeoClrActor for SpaServer integration: registers the WMS layers of all cached time steps
/// and notifies the server
pub fn geoclr_server_init_action (hserver: ActorHandle<SpaServerMsg>, actor_id: &str, wms: Arc<GoesrGeoClrWms>)->impl DataRefAction<GeoClrStore> {
    dataref_action!(
        let sender_id: Arc<String> = Arc::new( actor_id.to_string()),
        let wms: Arc<GoesrGeoClrWms> = wms,
        let hserver: ActorHandle<SpaServerMsg> = hserver => |store: &GeoClrStore| {
            for e in &store.entries {
                if let Err(err) = wms.add_entry( e) { eprintln!("failed to add GeoColor WMS layer {}: {err}", e.layer_name()) }
            }
            Ok( hserver.try_send_msg( DataAvailable::new::<GeoClrStore>(sender_id) )? )
        }
    )
}

/// update_action of the GoesrGeoClrActor for SpaServer integration: updates WMS layers and broadcasts the update
pub fn geoclr_server_update_action (hserver: ActorHandle<SpaServerMsg>, wms: Arc<GoesrGeoClrWms>)->impl DataRefAction<GeoClrUpdate> {
    dataref_action!(
        let wms: Arc<GoesrGeoClrWms> = wms,
        let hserver: ActorHandle<SpaServerMsg> = hserver => |update: &GeoClrUpdate| {
            wms.apply_update( update);
            let ws_msg = geoclr_update_msg( update);
            Ok( hserver.try_send_msg( BroadcastWsMsg{ws_msg})? )
        }
    )
}

/// spawn a GoesrGeoClrActor that is integrated with the SpaServer, returning the GeoClr part of the GoesrService
pub fn spawn_goesr_geoclr_actor (actor_system: &mut ActorSystem, hserver: ActorHandle<SpaServerMsg>, actor_id: &'static str,
                                 config: GoesrGeoClrActorConfig)->crate::Result<GoesrGeoClr> {
    let sats = config.load_satellites()?;
    let wms = GoesrGeoClrWms::new( &config);
    let hactor = spawn_actor!( actor_system, actor_id, GoesrGeoClrActor::new(
        config, sats,
        geoclr_server_init_action( hserver.clone(), actor_id, wms.clone()),
        geoclr_server_update_action( hserver, wms.clone())
    ))?;
    Ok( GoesrGeoClr { hactor, wms } )
}

/// the GeoColor part of the GoesrService
pub struct GoesrGeoClr {
    pub hactor: ActorHandle<GoesrGeoClrActorMsg>,
    pub wms: Arc<GoesrGeoClrWms>,
}

/* #endregion GeoColor WMS */

/* #region GLM lightning ********************************************************************************************/

/// all published GLM FED frames and flash batches (the files are only retrieved by clients that display them)
pub fn glm_snapshot_msg (store: &GlmStore)->String {
    ws_msg_from_json( GoesrService::mod_path(), "glmSnapshot", &store.json_value().to_string())
}

/// a new FED frame or flash batch (and the files it replaced)
pub fn glm_update_msg (update: &GlmUpdate)->String {
    ws_msg_from_json( GoesrService::mod_path(), update.msg_type(), &update.json_value().to_string())
}

/// init_action of the GoesrGlmActor for SpaServer integration
pub fn glm_server_init_action (hserver: ActorHandle<SpaServerMsg>, actor_id: &str)->impl DataRefAction<GlmStore> {
    dataref_action!(
        let sender_id: Arc<String> = Arc::new( actor_id.to_string()),
        let hserver: ActorHandle<SpaServerMsg> = hserver => |_store: &GlmStore| {
            Ok( hserver.try_send_msg( DataAvailable::new::<GlmStore>(sender_id) )? )
        }
    )
}

/// update_action of the GoesrGlmActor for SpaServer integration: broadcasts a (small) notification message
pub fn glm_server_update_action (hserver: ActorHandle<SpaServerMsg>)->impl DataRefAction<GlmUpdate> {
    dataref_action!(
        let hserver: ActorHandle<SpaServerMsg> = hserver => |update: &GlmUpdate| {
            let ws_msg = glm_update_msg( update);
            Ok( hserver.try_send_msg( BroadcastWsMsg{ws_msg})? )
        }
    )
}

/// spawn a GoesrGlmActor that is integrated with the SpaServer, returning the GLM part of the GoesrService
pub fn spawn_goesr_glm_actor (actor_system: &mut ActorSystem, hserver: ActorHandle<SpaServerMsg>, actor_id: &'static str,
                              config: GoesrGlmActorConfig)->crate::Result<GoesrGlm> {
    let file_dir = default_glm_file_dir();
    let hactor = spawn_actor!( actor_system, actor_id, GoesrGlmActor::with_file_dir(
        config, file_dir.clone(),
        glm_server_init_action( hserver.clone(), actor_id),
        glm_server_update_action( hserver)
    ))?;
    Ok( GoesrGlm { hactor, file_dir } )
}

/// the GLM part of the GoesrService
pub struct GoesrGlm {
    pub hactor: ActorHandle<GoesrGlmActorMsg>,
    pub file_dir: PathBuf, // where the GoesrGlmActor publishes its files
}

/* #endregion GLM lightning */

/* #region service ****************************************************************************************************/

/// microservice for GOES-R data (hotspots, optional GeoColor imagery and optional GLM lightning data)
pub struct GoesrService {
    satellites: Vec<GoesrHotspotSat>,
    geoclr: Option<GoesrGeoClr>,
    glm: Option<GoesrGlm>,
}

impl GoesrService {
    pub fn new (satellites: Vec<GoesrHotspotSat>)-> Self { GoesrService{ satellites, geoclr: None, glm: None } }

    /// add GeoColor time steps (the `wms` of `geoclr` has to be the one used by the GoesrGeoClrActor server actions)
    pub fn with_geoclr (mut self, geoclr: GoesrGeoClr)->Self { self.geoclr = Some(geoclr); self }

    /// add GLM lightning data (FED frames and flashes)
    pub fn with_glm (mut self, glm: GoesrGlm)->Self { self.glm = Some(glm); self }
}

#[async_trait]
impl SpaService for GoesrService {

    fn add_dependencies (&self, spa_builder: SpaServiceList) -> SpaServiceList {
        spa_builder.add( build_service!( => ImgLayerService::new()))
    }

    fn add_components (&self, spa: &mut SpaComponents) -> OdinServerResult<()>  {
        spa.add_assets( self_crate!(), load_asset);
        spa.add_module( asset_uri!("odin_goesr_config.js"));
        spa.add_module( asset_uri!( "odin_goesr.js" ));

        //--- WMS GetCapabilities/GetMap for all GeoColor time steps
        if let Some(geoclr) = &self.geoclr {
            let wms = geoclr.wms.wms.clone();
            spa.add_route( |router, spa_server_state| {
                router.route( &format!("/{}/goesr/wms", spa_server_state.name.as_str()), get({
                    move |Query(q): Query<HashMap<String,String>>, headers: HeaderMap, uri: Uri| {
                        let wms = wms.clone();
                        async move { wms.handle_wms( &q, &headers, &uri).await }
                    }
                }))
            });
        }

        //--- published GLM files (immutable - each new frame/batch has a new file name)
        if let Some(glm) = &self.glm {
            let file_dir = glm.file_dir.clone();
            spa.add_route( move |router, spa_server_state| {
                let immutable = tower_http::set_header::SetResponseHeaderLayer::overriding(
                    axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static( "public, max-age=31536000, immutable"));
                let svc = tower::ServiceBuilder::new().layer( immutable).service( tower_http::services::ServeDir::new( file_dir));
                router.nest_service( &format!("/{}/goesr/glm", spa_server_state.name.as_str()), svc)
            });
        }

        Ok(())
    }

    async fn data_available (&mut self, hself: &ActorHandle<SpaServerMsg>, has_connections: bool, sender_id: &str, data_type: &str) -> OdinServerResult<bool> {
        let mut is_our_data = false;

        if let Some(hupdater) = self.satellites.iter().find( |s| *s.hupdater.id == sender_id).map( |s| &s.hupdater) {
            if data_type == type_name::<GoesrHotspotStore>() {
                if has_connections {
                    let action = dyn_dataref_action!( let hself: ActorHandle<SpaServerMsg> = hself.clone() => |store: &GoesrHotspotStore| {
                        for hotspots in store.iter_old_to_new(){
                            let ws_msg = WsMsg::json( GoesrService::mod_path(), "hotspots", hotspots)?;
                            hself.try_send_msg( BroadcastWsMsg{ws_msg})?;
                        }
                        Ok(())
                    });
                    hupdater.send_msg( ExecSnapshotAction(action)).await?;
                }
                is_our_data = true;
            }
        }

        if let Some(geoclr) = &self.geoclr && geoclr.hactor.id() == sender_id && data_type == type_name::<GeoClrStore>() {
            if has_connections {
                let action = dyn_dataref_action!( let hself: ActorHandle<SpaServerMsg> = hself.clone() => |store: &GeoClrStore| {
                    let ws_msg = geoclr_snapshot_msg( store);
                    Ok( hself.try_send_msg( BroadcastWsMsg{ws_msg})? )
                });
                geoclr.hactor.send_msg( ExecGeoClrSnapshotAction(action)).await?;
            }
            is_our_data = true;
        }

        if let Some(glm) = &self.glm && glm.hactor.id() == sender_id && data_type == type_name::<GlmStore>() {
            if has_connections {
                let action = dyn_dataref_action!( let hself: ActorHandle<SpaServerMsg> = hself.clone() => |store: &GlmStore| {
                    let ws_msg = glm_snapshot_msg( store);
                    Ok( hself.try_send_msg( BroadcastWsMsg{ws_msg})? )
                });
                glm.hactor.send_msg( ExecGlmSnapshotAction(action)).await?;
            }
            is_our_data = true;
        }

        Ok(is_our_data)
    }

    async fn init_connection (&mut self, hself: &ActorHandle<SpaServerMsg>, is_data_available: bool, conn: &mut WsConnection) -> OdinServerResult<()> {
        let satellites: Vec<&GoesrSatelliteInfo> = self.satellites.iter().map( |s| &s.info).collect();
        let ws_msg = WsMsg::json( GoesrService::mod_path(), "satellites", satellites)?;
        conn.send( ws_msg).await;

        if is_data_available {
            let remote_addr = conn.remote_addr;
            for sat in &self.satellites {
                let action = dyn_dataref_action!{
                    let hself: ActorHandle<SpaServerMsg> = hself.clone(),
                    let remote_addr: SocketAddr = remote_addr =>
                    |store: &GoesrHotspotStore| {
                        for hotspots in store.iter_old_to_new(){
                            let remote_addr = remote_addr.clone();
                            let ws_msg = WsMsg::json( GoesrService::mod_path(), "hotspots", hotspots)?;
                            hself.try_send_msg( SendWsMsg{remote_addr,ws_msg})?;
                        }
                        Ok(())
                    }
                };
                sat.hupdater.send_msg( ExecSnapshotAction(action)).await?;
            }

            if let Some(geoclr) = &self.geoclr {
                let action = dyn_dataref_action!{
                    let hself: ActorHandle<SpaServerMsg> = hself.clone(),
                    let remote_addr: SocketAddr = remote_addr =>
                    |store: &GeoClrStore| {
                        let ws_msg = geoclr_snapshot_msg( store);
                        Ok( hself.try_send_msg( SendWsMsg{remote_addr: *remote_addr, ws_msg})? )
                    }
                };
                geoclr.hactor.send_msg( ExecGeoClrSnapshotAction(action)).await?;
            }

            if let Some(glm) = &self.glm {
                let action = dyn_dataref_action!{
                    let hself: ActorHandle<SpaServerMsg> = hself.clone(),
                    let remote_addr: SocketAddr = remote_addr =>
                    |store: &GlmStore| {
                        let ws_msg = glm_snapshot_msg( store);
                        Ok( hself.try_send_msg( SendWsMsg{remote_addr: *remote_addr, ws_msg})? )
                    }
                };
                glm.hactor.send_msg( ExecGlmSnapshotAction(action)).await?;
            }
        }

        Ok(())
    }
}

/* #endregion service */
