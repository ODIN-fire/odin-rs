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

//! the SpaService for NEXRAD products. Each product time step is a dynamic layer of our WMS endpoint (`nexrad/wms`),
//! which also provides value lookup (GetFeatureInfo). Clients get the available stations through an `init` message and
//! then subscribe to the stations they want (`subscribe`/`unsubscribe`), which are imported on demand by the
//! NexradActor. Subscribed stations come with their time steps (`subscriptions`) and are updated through `update`
//! messages. Mosaics of the connected groups of subscribed stations are announced with `regions` and `mosaic` messages

use std::{any::type_name, collections::{HashMap,HashSet}, net::SocketAddr, path::Path, sync::Arc};
use axum::{http::{HeaderMap, StatusCode, Uri}, response::{IntoResponse, Response}, routing::get, extract::{Path as AxumPath, Query}};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::json;

use odin_actor::prelude::*;
use odin_common::fs::EnvPathBuf;
use odin_server::prelude::*;
use odin_cesium::ImgLayerService;
use odin_gdal::{cmap::CmapEntry, wms_srv::{WmsLayer, WmsLayerConfig, WmsService, WmsStyleConfig}};

use crate::{
    load_asset, CACHE_DIR, DATA_DIR, NexradConfig, NexradEntry, Station,
    actor::{AddConnection, ComputeVolume, NexradActorMsg, RemoveVolume, SaveVolume, RemoveConnection, Subscribe, Unsubscribe},
    product::reflectivity_cmap,
    store::{NexradStore, NexradUpdate, station_json},
    mosaic::{MosaicRegion, MosaicUpdate},
    volume::{VolumeResult, find_volume_file, is_volume_file_name},
};

/* #region WMS layers *************************************************************************************************/

/// the WMS of NEXRAD product time steps. This is shared between the server actions of the NexradActor (which add
/// and remove layers) and the NexradService (which serves WMS requests)
pub struct NexradWms {
    pub wms: Arc<WmsService>,
    cmap: Arc<Vec<CmapEntry>>, // all products are reflectivity codes
}

impl NexradWms {
    pub fn new (config: &NexradConfig)->Arc<Self> {
        let wms = Arc::new( WmsService::new( config.wms.clone(), CACHE_DIR.join("wms"), None));
        Arc::new( NexradWms { wms, cmap: Arc::new( reflectivity_cmap( config.min_dbz)) })
    }

    /// add the WMS layer of a product time step. Note this is blocking (opens the GeoTIFF)
    pub fn add_entry (&self, entry: &NexradEntry)->odin_gdal::errors::Result<()> {
        let lc = WmsLayerConfig {
            name: entry.layer_name(),
            title: format!("{} {} {}", entry.station, entry.product.title(), entry.scan_time.format("%Y-%m-%d %H:%M:%SZ")),
            descr: None,
            path: EnvPathBuf( entry.path.clone()),
            nodata: vec![],  // nodata values come from the color map (below threshold, range folded and < min_dbz)
            styles: vec![ WmsStyleConfig::Cmap( EnvPathBuf( entry.path.clone())) ],
        };
        let cmap = self.cmap.clone();
        let read_cmap = move |_: &Path| Ok( cmap.as_ref().clone());
        self.wms.add_layer( WmsLayer::new( &lc, Some(&read_cmap))?);
        Ok(())
    }

    pub fn remove_entry (&self, entry: &NexradEntry) {
        self.wms.remove_layer( &entry.layer_name());
    }

    /// update WMS layers (removed ones first). Errors are reported but don't stop processing
    pub fn apply_update (&self, update: &NexradUpdate) {
        for e in &update.removed { self.remove_entry( e) }
        for e in &update.added {
            if let Err(err) = self.add_entry( e) { eprintln!("failed to add NEXRAD WMS layer {}: {err}", e.layer_name()) }
        }
    }
}

/* #endregion WMS layers */

/* #region websocket messages *****************************************************************************************/

/// sent to new connections: products, all available stations (without time steps), named regions and limits
pub fn init_msg (config: &NexradConfig, catalog: &[Station], configured: &HashSet<String>, has_mosaic: bool)->String {
    let products: Vec<serde_json::Value> = config.products.iter().map( |p| json!({ "name": p.name(), "title": p.title() })).collect();
    let stations: Vec<serde_json::Value> = catalog.iter().map( |s| {
        let mut v = station_json( s);
        v["configured"] = json!( configured.contains( &s.id));
        v
    }).collect();
    let mut configured: Vec<&String> = configured.iter().collect();
    configured.sort();
    let v = json!({
        "products": products,
        "stations": stations,
        "configured": configured,
        "regions": config.regions,
        "defaultRegion": config.default_region,
        "maxSubscriptions": config.max_subscriptions,
        "maxLargeSubscriptions": if config.max_large_connections > 0 { config.max_large_subscriptions } else { config.max_subscriptions },
        "mosaic": has_mosaic,
        "volume": config.volume.as_ref().map( |vc| json!({
            "resolution": vc.resolution_m, "layerHeight": vc.layer_height_m, "maxHeight": vc.max_height_m,
            "maxCells": vc.max_cells, "maxStationRange": vc.max_station_range_km
        }))
    });
    ws_msg_from_json( NexradService::mod_path(), "init", &v.to_string())
}

/// reply to subscribe/unsubscribe requests: the time steps of the newly subscribed stations and the ids of all
/// stations the connection is subscribed to afterwards
pub fn subscriptions_msg (store: Option<&NexradStore>, added: &[String], all: &HashSet<String>)->String {
    let stations: Vec<serde_json::Value> = store.map( |store| {
        added.iter().filter_map( |id| store.station( id)).map( |se| se.json_value()).collect()
    }).unwrap_or_default();
    let mut all: Vec<&String> = all.iter().collect();
    all.sort();
    let v = json!({ "stations": stations, "all": all });
    ws_msg_from_json( NexradService::mod_path(), "subscriptions", &v.to_string())
}

/// added and removed time steps of a station
pub fn update_msg (update: &NexradUpdate)->String {
    ws_msg_from_json( NexradService::mod_path(), "update", &update.json_value().to_string())
}

/// the mosaic regions of a connection and their available mosaics (oldest first). Sent if the regions change
pub fn regions_msg (regions: &[&MosaicRegion], store: Option<&NexradStore>)->String {
    let regions: Vec<serde_json::Value> = regions.iter().map( |r| {
        let mut v = r.json_value();
        v["mosaics"] = store.map( |store| store.region_mosaics( &r.id).map( |m| m.json_value()).collect()).unwrap_or( json!([]));
        v
    }).collect();
    ws_msg_from_json( NexradService::mod_path(), "regions", &json!({ "regions": regions }).to_string())
}

/// a new mosaic of a region product and the dates of the ones it replaced
pub fn mosaic_msg (update: &MosaicUpdate)->String {
    ws_msg_from_json( NexradService::mod_path(), "mosaic", &update.json_value().to_string())
}

/// a computed volume grid (the grid data is retrieved by the client from `nexrad/volume/<file>`)
pub fn volume_msg (res: &VolumeResult)->String {
    ws_msg_from_json( NexradService::mod_path(), "volume", &res.json_value().to_string())
}

/// all available (shared) volume grids, newest first
pub fn volumes_msg (list: &[VolumeResult])->String {
    let volumes: Vec<serde_json::Value> = list.iter().map( |v| v.json_value()).collect();
    ws_msg_from_json( NexradService::mod_path(), "volumes", &json!({ "volumes": volumes }).to_string())
}

/// rejected requests (e.g. exceeded subscription limits)
pub fn error_msg (msg: &str)->String {
    ws_msg_from_json( NexradService::mod_path(), "error", &json!({ "msg": msg }).to_string())
}

/* #endregion websocket messages */

/* #region service ****************************************************************************************************/

/// the NexradService is a stateless forwarder - subscription state is kept in the NexradActor, which also needs it to
/// decide which stations are imported
pub struct NexradService {
    hactor: ActorHandle<NexradActorMsg>,
    wms: Arc<NexradWms>,
}

#[derive(Deserialize)]
struct SubscribePayload { stations: Vec<String>, #[serde(default)] replace: bool }

#[derive(Deserialize)]
struct UnsubscribePayload { stations: Vec<String> }

#[derive(Deserialize)]
struct VolumeFilePayload { file: String }

#[derive(Deserialize)]
struct ComputeVolumePayload { #[serde(default)] name: String, bbox: [f64;4], #[serde(default)] date: Option<i64> } // date in epoch millis

impl NexradService {
    /// `wms` has to be the same instance that is used by the server actions of the NexradActor (see
    /// `actor::server_init_action(..)` and `actor::server_update_action(..)`)
    pub fn new (hactor: ActorHandle<NexradActorMsg>, wms: Arc<NexradWms>)->Self {
        NexradService { hactor, wms }
    }
}

#[async_trait]
impl SpaService for NexradService {

    fn add_dependencies (&self, spa_builder: SpaServiceList) -> SpaServiceList {
        spa_builder.add( build_service!( => ImgLayerService::new()))
    }

    fn add_components (&self, spa: &mut SpaComponents) -> OdinServerResult<()> {
        spa.add_assets( self_crate!(), load_asset);

        spa.add_module( asset_uri!( "odin_nexrad_config.js"));
        spa.add_module( asset_uri!( "odin_nexrad.js"));

        //--- WMS GetCapabilities/GetMap/GetFeatureInfo for all product time steps
        let wms = self.wms.wms.clone();
        spa.add_route( |router, spa_server_state| {
            router.route( &format!("/{}/nexrad/wms", spa_server_state.name.as_str()), get({
                move |Query(q): Query<HashMap<String,String>>, headers: HeaderMap, uri: Uri| {
                    let wms = wms.clone();
                    async move { wms.handle_wms( &q, &headers, &uri).await }
                }
            }))
        });

        //--- volume grid files (gzip compressed u8 codes)
        spa.add_route( |router, spa_server_state| {
            router.route( &format!("/{}/nexrad/volume/{{file}}", spa_server_state.name.as_str()), get( volume_handler))
        });

        //--- mosaic GeoJSON files
        spa.add_route( |router, spa_server_state| {
            router.route( &format!("/{}/nexrad/mosaic/{{file}}", spa_server_state.name.as_str()), get( mosaic_handler))
        });

        Ok(())
    }

    /// clients get their data through the actor (after they subscribed), i.e. there is nothing to broadcast here
    async fn data_available (&mut self, _hself: &ActorHandle<SpaServerMsg>, _has_connections: bool, sender_id: &str, data_type: &str) -> OdinServerResult<bool> {
        Ok( self.hactor.id() == sender_id && data_type == type_name::<NexradStore>() )
    }

    /// new connections get the station catalog from the actor, then send their subscriptions
    async fn init_connection (&mut self, _hself: &ActorHandle<SpaServerMsg>, _is_data_available: bool, conn: &mut WsConnection) -> OdinServerResult<()> {
        self.hactor.send_msg( AddConnection( conn.remote_addr)).await?;
        Ok(())
    }

    /// called for closed websockets and (via the heartbeat) silently dropped connections
    async fn remove_connection (&mut self, _hself: &ActorHandle<SpaServerMsg>, remote_addr: &SocketAddr) -> OdinServerResult<()> {
        self.hactor.send_msg( RemoveConnection( *remote_addr)).await?;
        Ok(())
    }

    async fn handle_ws_msg (&mut self, _hself: &ActorHandle<SpaServerMsg>, remote_addr: &SocketAddr, ws_msg_parts: &WsMsgParts) -> OdinServerResult<WsMsgReaction> {
        if ws_msg_parts.mod_path == Self::mod_path() {
            let remote_addr = *remote_addr;
            let payload = ws_msg_parts.payload;

            match ws_msg_parts.msg_type {
                "subscribe" => if let Ok(p) = serde_json::from_str::<SubscribePayload>( payload) {
                    self.hactor.send_msg( Subscribe{ remote_addr, stations: p.stations, replace: p.replace }).await?;
                }
                "unsubscribe" => if let Ok(p) = serde_json::from_str::<UnsubscribePayload>( payload) {
                    self.hactor.send_msg( Unsubscribe{ remote_addr, stations: p.stations }).await?;
                }
                "computeVolume" => if let Ok(p) = serde_json::from_str::<ComputeVolumePayload>( payload) {
                    let date = p.date.and_then( chrono::DateTime::from_timestamp_millis);
                    self.hactor.send_msg( ComputeVolume{ remote_addr, name: p.name, bbox: p.bbox, date }).await?;
                }
                "saveVolume" => if let Ok(p) = serde_json::from_str::<VolumeFilePayload>( payload) {
                    self.hactor.send_msg( SaveVolume{ remote_addr, file: p.file }).await?;
                }
                "removeVolume" => if let Ok(p) = serde_json::from_str::<VolumeFilePayload>( payload) {
                    self.hactor.send_msg( RemoveVolume{ remote_addr, file: p.file }).await?;
                }
                other => println!("ignoring unknown nexrad message type: {other}")
            }
        }
        Ok( WsMsgReaction::None )
    }
}

async fn mosaic_handler (AxumPath(file): AxumPath<String>)->Response {
    // only plain mosaic file names (no paths)
    if file.ends_with(".geojson") && !file.contains(['/', '\\']) && !file.starts_with('.') {
        compressable_file_response( CACHE_DIR.join("mosaic"), &file, "mosaic not found")
    } else {
        (StatusCode::BAD_REQUEST, "invalid mosaic file name").into_response()
    }
}

/// volume grids are either transient (cache) or permanent (data)
async fn volume_handler (AxumPath(file): AxumPath<String>)->Response {
    if !is_volume_file_name( &file) { return (StatusCode::BAD_REQUEST, "invalid volume file name").into_response() }
    let (cache_dir, data_dir) = (CACHE_DIR.join("volume"), DATA_DIR.join("volume"));
    match find_volume_file( &file, &[&cache_dir, &data_dir]) {
        Some(path) => compressable_file_response( path.parent().unwrap(), &file, "volume not found"),
        None => (StatusCode::NOT_FOUND, "volume not found").into_response()
    }
}

/* #endregion service */
