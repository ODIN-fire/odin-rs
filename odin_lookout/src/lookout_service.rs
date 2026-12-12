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

//! the `LookoutService` is a stateless forwarder - all subscription state is kept in the `LookoutActor`, which also
//! needs it to decide which cameras are retrieved

use std::net::SocketAddr;
use axum::{
    http::StatusCode,
    routing::{get,post},
    extract::{Path as AxumPath, Json},
    response::{Response,IntoResponse},
};
use async_trait::async_trait;
use serde::Deserialize;

use odin_actor::prelude::*;
use odin_build::pkg_cache_dir;
use odin_common::BoundingBox;
use odin_server::prelude::*;
use odin_cesium::ImgLayerService;
use odin_dem::{DemSource, RayQuery};

use crate::{
    load_asset, sanitize_filename,
    actor::{AddConnection, LookoutActorMsg, QueryCameras, ReleaseViewshed, RemoveConnection, RequestViewshed, Subscribe, Unsubscribe, UnwatchCameras},
    viewshed::{fixed_vsh_dir, mobile_vsh_dir}
};

/// max number of rays per ray intersection request (to bound server load)
const MAX_RAYS: usize = 256;

pub struct LookoutService {
    hactor: ActorHandle<LookoutActorMsg>,
    dem: Option<DemSource> // for server side viewpoint tracking (see LookoutConfig)
}

#[derive(Deserialize)]
struct KeysPayload { keys: Vec<String> }

#[derive(Deserialize)]
struct KeyPayload { key: String }

#[derive(Deserialize)]
struct QueryPayload { #[serde(default)] bbox: Option<BoundingBox<f64>>, #[serde(default)] watch: bool }

impl LookoutService {
    pub fn new (hactor: ActorHandle<LookoutActorMsg>, dem: Option<DemSource>)->Self {
        LookoutService{hactor, dem}
    }

    /// terrain intersections for camera view rays (POST of JSON `[RayQuery,..]`, returning `[RayHit|null,..]`)
    async fn rays_handler (dem: Option<DemSource>, Json(queries): Json<Vec<RayQuery>>) -> Response {
        let Some(dem) = dem else { return (StatusCode::SERVICE_UNAVAILABLE, "no DEM configured").into_response() };
        if queries.len() > MAX_RAYS { return (StatusCode::BAD_REQUEST, "too many rays").into_response() }

        match dem.ray_intersections( &queries).await {
            Ok(hits) => Json(hits).into_response(),
            Err(e) => (StatusCode::BAD_REQUEST, format!("ray intersection failed: {e}")).into_response()
        }
    }

    /// images are served from our cache dir as `lookout-data/<source>/<file>`
    async fn data_handler (path: AxumPath<String>) -> Response {
        if path.contains("..") { return (StatusCode::BAD_REQUEST, "invalid path").into_response() }
        odin_server::file_response( pkg_cache_dir!().join( path.as_str()), true).await.into_response()
    }

    /// viewshed GeoJSON files are served as `lookout-vsh/<source>/<name>.geojson` (stored gzipped), either from the data
    /// dir (fixed cameras) or the cache dir (mobile cameras)
    async fn viewshed_handler (path: AxumPath<String>) -> Response {
        let Some((source, fname)) = path.split_once('/') else { return (StatusCode::BAD_REQUEST, "invalid viewshed path").into_response() };
        if fname.contains("..") || fname.contains('/') || source != sanitize_filename( source) {
            return (StatusCode::BAD_REQUEST, "invalid viewshed name").into_response()
        }
        let dir = fixed_vsh_dir().join( source);
        if dir.join( format!("{fname}.gz")).is_file() || dir.join( fname).is_file() {
            compressable_file_response( dir, fname, "viewshed not found")
        } else {
            compressable_file_response( mobile_vsh_dir().join( source), fname, "viewshed not found")
        }
    }
}

#[async_trait]
impl SpaService for LookoutService {

    fn add_dependencies (&self, spa_builder: SpaServiceList) -> SpaServiceList {
        spa_builder.add( build_service!( => ImgLayerService::new()))
    }

    fn add_components (&self, spa: &mut SpaComponents) -> OdinServerResult<()>  {
        spa.add_assets( self_crate!(), load_asset);

        spa.add_module( asset_uri!( "odin_lookout_config.js"));
        spa.add_module( asset_uri!( "odin_lookout.js" ));

        spa.add_route( |router, spa_server_state| { // serve image files
            router.route( &format!("/{}/lookout-data/{{*unmatched}}", spa_server_state.name.as_str()), get(Self::data_handler))
        });

        spa.add_route( |router, spa_server_state| { // serve viewshed GeoJSON files
            router.route( &format!("/{}/lookout-vsh/{{*unmatched}}", spa_server_state.name.as_str()), get(Self::viewshed_handler))
        });

        let dem = self.dem.clone();
        spa.add_route( move |router, spa_server_state| { // server side viewpoint tracking
            router.route( &format!("/{}/lookout-rays", spa_server_state.name.as_str()),
                          post( move |queries: Json<Vec<RayQuery>>| Self::rays_handler( dem, queries)))
        });

        Ok(())
    }

    /// new connections get the pre-configured cameras subscribed (and sent) by the actor
    async fn init_connection (&mut self, _hself: &ActorHandle<SpaServerMsg>, _is_data_available: bool, conn: &mut WsConnection) -> OdinServerResult<()> {
        self.hactor.send_msg( AddConnection( conn.remote_addr)).await?;
        Ok(())
    }

    /// this is what makes per-connection subscriptions safe: it is called for closed websockets and (via the heartbeat)
    /// silently dropped connections
    async fn remove_connection (&mut self, _hself: &ActorHandle<SpaServerMsg>, remote_addr: &SocketAddr) -> OdinServerResult<()> {
        self.hactor.send_msg( RemoveConnection( *remote_addr)).await?;
        Ok(())
    }

    async fn handle_ws_msg (&mut self, _hself: &ActorHandle<SpaServerMsg>, remote_addr: &SocketAddr, ws_msg_parts: &WsMsgParts) -> OdinServerResult<WsMsgReaction> {
        if ws_msg_parts.mod_path == Self::mod_path() {
            let remote_addr = *remote_addr;
            let payload = ws_msg_parts.payload;

            match ws_msg_parts.msg_type {
                "subscribe" => if let Ok(p) = serde_json::from_str::<KeysPayload>( payload) {
                    self.hactor.send_msg( Subscribe{ remote_addr, keys: p.keys }).await?;
                }
                "unsubscribe" => if let Ok(p) = serde_json::from_str::<KeysPayload>( payload) {
                    self.hactor.send_msg( Unsubscribe{ remote_addr, keys: p.keys }).await?;
                }
                "queryCameras" => if let Ok(p) = serde_json::from_str::<QueryPayload>( payload) {
                    self.hactor.send_msg( QueryCameras{ remote_addr, bbox: p.bbox, watch: p.watch }).await?;
                }
                "unwatchCameras" => {
                    self.hactor.send_msg( UnwatchCameras( remote_addr)).await?;
                }
                "requestViewshed" => if let Ok(p) = serde_json::from_str::<KeyPayload>( payload) {
                    self.hactor.send_msg( RequestViewshed{ remote_addr, key: p.key }).await?;
                }
                "releaseViewshed" => if let Ok(p) = serde_json::from_str::<KeyPayload>( payload) {
                    self.hactor.send_msg( ReleaseViewshed{ remote_addr, key: p.key }).await?;
                }
                other => println!("ignoring unknown lookout message type: {other}")
            }
        }
        Ok( WsMsgReaction::None )
    }
}
