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

//! the `LookoutActor` owns the camera catalog, the store of active cameras, the per-connection subscriptions and the
//! viewshed states. All client messages are produced here and sent as one [`WsBatch`] per processed actor message
//! through the injected `send_action` (normally sending a `SendWsMsgBatch` to the `SpaServer`), which keeps the actor
//! independent of the server and the server mailbox load independent of the number of changed cameras

use std::{collections::{HashMap,HashSet}, net::SocketAddr, sync::Arc};
use tokio::sync::watch;

use odin_actor::prelude::*;
use odin_actor::{error,warn,info};
use odin_common::{BoundingBox, datetime::EpochMillis, json_writer::{JsonWritable, JsonWriter}};
use odin_server::subscriptions::Subscriptions;

use crate::{
    error_msg, split_camera_key, ws_msg, viewshed::ViewshedManager,
    ActiveCameras, Camera, CameraAttrs, CatalogQuery, CameraConnector, CameraInfo, CameraStore, LookoutConfig, WsBatch
};

//--- messages from the LookoutService (client requests)
#[derive(Debug)] pub struct AddConnection( pub SocketAddr);
#[derive(Debug)] pub struct RemoveConnection( pub SocketAddr);
#[derive(Debug)] pub struct Subscribe { pub remote_addr: SocketAddr, pub keys: Vec<String> }
#[derive(Debug)] pub struct Unsubscribe { pub remote_addr: SocketAddr, pub keys: Vec<String> }
#[derive(Debug)] pub struct QueryCameras { pub remote_addr: SocketAddr, pub bbox: Option<BoundingBox<f64>>, pub pattern: Option<String>, pub watch: bool }
#[derive(Debug)] pub struct UnwatchCameras( pub SocketAddr);
#[derive(Debug)] pub struct RequestViewshed { pub remote_addr: SocketAddr, pub key: String }
#[derive(Debug)] pub struct ReleaseViewshed { pub remote_addr: SocketAddr, pub key: String }

/// the annotation files of an image (`<source>/<file>` relative to the cache dir) have been changed. This is
/// broadcast to all connections
#[derive(Debug)] pub struct AnnotationChanged { pub image: String, pub labels: bool, pub attributes: bool }

/// execute an action with the latest state of a camera (e.g. for server side computations)
#[derive(Debug)] pub struct ExecCameraAction { pub key: String, pub action: DynDataRefAction<Option<Camera>> }

//--- internal messages (from connectors and viewshed jobs)
#[derive(Debug)]
pub struct SourceUpdate {
    pub source: Arc<str>,
    pub catalog: Option<Vec<CameraInfo>>, // complete catalog of source (if it was updated)
    pub updates: Vec<Camera>,             // new states (with images) of active cameras
}

#[derive(Debug)]
pub struct ViewshedResult {
    pub key: Arc<str>,
    pub result: std::result::Result<Option<String>,String>, // Ok(Some(url)), Ok(None) if no visible area, Err(reason)
}

define_actor_msg_set! { pub LookoutActorMsg =
    AddConnection | RemoveConnection | Subscribe | Unsubscribe | QueryCameras | UnwatchCameras |
    RequestViewshed | ReleaseViewshed | ExecCameraAction | AnnotationChanged |
    SourceUpdate | ViewshedResult
}

pub struct LookoutActor<A> where A: DataAction<WsBatch> {
    config: Arc<LookoutConfig>,
    connectors: Vec<Box<dyn CameraConnector>>,
    active_tx: HashMap<String,watch::Sender<ActiveCameras>>, // per source

    configured: HashMap<Arc<str>,CameraAttrs>, // pre-subscribed cameras (always active)
    attrs: HashMap<Arc<str>,CameraAttrs>,      // local attributes of all configured cameras

    catalog: HashMap<Arc<str>,CameraInfo>,     // all available cameras of all sources
    store: CameraStore,                        // states of active cameras

    connections: HashSet<SocketAddr>,          // all current connections (for broadcasts)
    subscriptions: Subscriptions<Arc<str>>,     // camera key <-> subscribed connections
    watchers: HashMap<SocketAddr,CatalogQuery>, // connections that watch catalog changes (in bbox and/or matching name)

    viewsheds: ViewshedManager,

    send_action: A,
}

impl<A> LookoutActor<A> where A: DataAction<WsBatch> {
    pub fn new (config: LookoutConfig, connectors: Vec<Box<dyn CameraConnector>>, send_action: A)->Self {
        let configured = config.configured_cameras();
        let attrs = config.all_camera_attrs();
        let store = CameraStore::new( config.max_history);
        let viewsheds = ViewshedManager::new( config.viewshed.clone(), config.dem.clone());

        LookoutActor {
            config: Arc::new(config), connectors, active_tx: HashMap::new(), configured, attrs,
            catalog: HashMap::new(), store, connections: HashSet::new(), subscriptions: Subscriptions::new(), watchers: HashMap::new(),
            viewsheds, send_action
        }
    }

    fn attrs_of (&self, key: &str)->CameraAttrs {
        self.attrs.get( key).cloned().unwrap_or_else( || self.config.default_attrs())
    }

    fn is_active (&self, key: &str)->bool {
        self.configured.contains_key( key) || self.subscriptions.has_subscribers( &Arc::from( key))
    }

    /// the active camera ids of `source`
    fn active_ids (&self, source: &str)->ActiveCameras {
        let ids: HashSet<Arc<str>> = self.configured.keys().chain( self.subscriptions.keys())
            .filter_map( |key| split_camera_key( key).filter( |(src,_)| *src == source).map( |(_,id)| Arc::from(id)))
            .collect();
        Arc::new(ids)
    }

    fn update_active (&self, source: &str) {
        if let Some(tx) = self.active_tx.get( source) {
            let ids = self.active_ids( source);
            tx.send_if_modified( |cur| if *cur != ids { *cur = ids; true } else { false });
        }
    }

    async fn send (&self, batch: WsBatch) {
        if !batch.is_empty() {
            if let Err(e) = self.send_action.execute( batch).await { warn!("failed to send ws batch: {e:?}"); }
        }
    }

    async fn start_connectors (&mut self, hself: ActorHandle<LookoutActorMsg>) {
        for connector in self.connectors.iter_mut() {
            let source = connector.source().to_string();
            let ids = {
                let ids: HashSet<Arc<str>> = self.configured.keys()
                    .filter_map( |key| split_camera_key( key).filter( |(src,_)| *src == source).map( |(_,id)| Arc::from(id))).collect();
                Arc::new(ids)
            };
            let (tx, rx) = watch::channel( ids);
            if let Err(e) = connector.start( hself.clone(), rx).await {
                error!("failed to start connector {source}: {e:?}");
                eprintln!("failed to start {source} connector: {e}");
            }
            self.active_tx.insert( source, tx);
        }
    }

    /// the subscription message for `keys` (cameras with history if we have their state, otherwise catalog based)
    fn subscribed_msg (&self, keys: &[Arc<str>])->String {
        let mut w = JsonWriter::with_capacity(8192);
        w.write_object( |w| {
            w.write_field("date", EpochMillis::now().millis());
            w.write_array_field("cameras", |w| {
                for key in keys {
                    let configured = self.configured.contains_key( key);
                    if !self.store.write_camera_json( key, w, configured) && let Some(info) = self.catalog.get( key) {
                        let attrs = self.attrs_of( key);
                        write_info_camera_json( w, info, &attrs, configured);
                    }
                }
            });
        });
        ws_msg( "subscribed", w.as_str())
    }

    async fn subscribe (&mut self, remote_addr: SocketAddr, keys: Vec<Arc<str>>, check_limit: bool) {
        let mut batch: WsBatch = Vec::new();
        let mut added: Vec<Arc<str>> = Vec::with_capacity( keys.len());
        let mut sources: HashSet<String> = HashSet::new();

        for key in keys {
            if !self.catalog.contains_key( &key) && !self.store.contains( &key) && !self.configured.contains_key( &key) {
                batch.push( (vec![remote_addr], error_msg( &format!("unknown camera {key}"))));
                continue
            }
            if self.subscriptions.is_subscribed( &remote_addr, &key) { added.push( key); continue } // already subscribed (re-send state)
            if check_limit && self.subscriptions.connection_count( &remote_addr) >= self.config.max_subscriptions {
                batch.push( (vec![remote_addr], error_msg( &format!("max number of subscriptions ({}) reached", self.config.max_subscriptions))));
                break
            }
            let was_active = self.is_active( &key);
            self.subscriptions.subscribe( remote_addr, key.clone());
            if !was_active && let Some((src,_)) = split_camera_key( &key) { sources.insert( src.to_string()); }
            added.push( key);
        }

        if !added.is_empty() {
            batch.push( (vec![remote_addr], self.subscribed_msg( &added)));
            for key in &added { // current viewshed states (if any) for subscribed cameras
                if let Some(msg) = self.viewsheds.current_status_msg( key) { batch.push( (vec![remote_addr], msg)); }
            }
        }
        for src in sources { self.update_active( &src); }
        self.send( batch).await;
    }

    fn unsubscribe (&mut self, remote_addr: &SocketAddr, keys: &[Arc<str>]) {
        let mut sources: HashSet<String> = HashSet::new();
        for key in keys {
            self.subscriptions.unsubscribe( remote_addr, key);
            self.viewsheds.release( remote_addr, key);
            if !self.is_active( key) { // nobody is interested anymore
                self.store.remove( key);
                self.viewsheds.remove_camera( key);
                if let Some((src,_)) = split_camera_key( key) { sources.insert( src.to_string()); }
            }
        }
        for src in sources { self.update_active( &src); }
    }

    fn remove_connection (&mut self, remote_addr: &SocketAddr) {
        self.connections.remove( remote_addr);
        let keys: Vec<Arc<str>> = self.subscriptions.connection_keys( remote_addr);
        self.unsubscribe( remote_addr, &keys);
        self.watchers.remove( remote_addr);
        self.viewsheds.remove_connection( remote_addr);
    }

    fn cameras_msg (&self, query: &CatalogQuery)->String {
        let mut list: Vec<&CameraInfo> = self.catalog.values().filter( |c| query.matches( c)).collect();
        let total = list.len();
        let max = self.config.max_catalog_items;
        if list.len() > max { // keep the ones closest to the bbox center (or the first ones by name if there is no bbox)
            if let Some(b) = &query.bbox {
                let (cx, cy) = ((b.west + b.east)/2.0, (b.south + b.north)/2.0);
                list.sort_by( |a,b| dist2( a, cx, cy).total_cmp( &dist2( b, cx, cy)));
            } else {
                list.sort_by( |a,b| a.name.cmp( &b.name));
            }
            list.truncate( max);
        }
        let bbox = &query.bbox;

        let mut w = JsonWriter::with_capacity( 128 * list.len() + 256);
        w.write_object( |w| {
            w.write_field("date", EpochMillis::now().millis());
            if let Some(b) = bbox { w.write_field_with("bbox", |w| write_bbox( w, b)); }
            w.write_field("total", total);
            w.write_array_field("cameras", |w| {
                for c in list { c.write_json_to( w); }
            });
        });
        ws_msg( "cameras", w.as_str())
    }

    /// update the catalog entries of `source`. Returns the catalog change messages for watchers
    fn update_catalog (&mut self, source: &Arc<str>, infos: Vec<CameraInfo>, batch: &mut WsBatch) {
        let mut added: Vec<CameraInfo> = Vec::new();
        let mut changed: Vec<CameraInfo> = Vec::new();
        let mut new_keys: HashSet<Arc<str>> = HashSet::with_capacity( infos.len());

        for info in infos {
            new_keys.insert( info.key.clone());
            match self.catalog.get( &info.key) {
                Some(old) => if old.is_changed( &info) { changed.push( info.clone()) },
                None => added.push( info.clone())
            }
            self.catalog.insert( info.key.clone(), info);
        }

        let removed: Vec<CameraInfo> = self.catalog.values()
            .filter( |c| c.source == *source && !new_keys.contains( &c.key)).cloned().collect();
        for c in &removed { self.catalog.remove( &c.key); }

        let is_initial = added.len() == new_keys.len(); // don't send the complete catalog as changes
        if is_initial || (added.is_empty() && changed.is_empty() && removed.is_empty()) { return }
        info!("{source} catalog changes: {} added, {} changed, {} removed", added.len(), changed.len(), removed.len());

        for (remote_addr, query) in &self.watchers {
            let in_bbox = |c: &&CameraInfo| query.matches( c);
            let a: Vec<&CameraInfo> = added.iter().filter( in_bbox).collect();
            let c: Vec<&CameraInfo> = changed.iter().filter( in_bbox).collect();
            let r: Vec<&CameraInfo> = removed.iter().filter( in_bbox).collect();
            if !a.is_empty() || !c.is_empty() || !r.is_empty() {
                let mut w = JsonWriter::with_capacity(4096);
                w.write_object( |w| {
                    w.write_field("date", EpochMillis::now().millis());
                    w.write_array_field("added", |w| for x in &a { x.write_json_to(w) });
                    w.write_array_field("changed", |w| for x in &c { x.write_json_to(w) });
                    w.write_array_field("removed", |w| for x in &r { w.write_value( x.key.as_ref()) });
                });
                batch.push( (vec![*remote_addr], ws_msg( "catalogChanges", w.as_str())));
            }
        }
    }

    async fn source_update (&mut self, msg: SourceUpdate, hself: &ActorHandle<LookoutActorMsg>) {
        let mut batch: WsBatch = Vec::new();

        if let Some(infos) = msg.catalog {
            let n = infos.len();
            let is_first = !self.catalog.values().any( |c| c.source == msg.source);
            self.update_catalog( &msg.source, infos, &mut batch);
            if is_first { info!("initialized {} catalog with {n} cameras", msg.source); }
        }

        for mut camera in msg.updates.into_iter() {
            if !self.is_active( &camera.key) { continue } // subscription ended while retrieving
            camera.set_attrs( &self.attrs_of( &camera.key));

            if let Some(info) = self.catalog.get_mut( &camera.key) { // keep catalog in sync with latest state
                let new_info = camera.info();
                if camera.kind.is_mobile() || info.last_update < new_info.last_update { *info = new_info; }
            }

            if let Some(msg) = self.viewsheds.camera_updated( &camera, hself) { batch.push( msg); }

            let mut w = JsonWriter::with_capacity(1024);
            w.write_object( |w| {
                w.write_field("date", EpochMillis::now().millis());
                w.write_array_field("changes", |w| camera.write_json_to( w));
            });
            let receivers: Vec<SocketAddr> = self.subscriptions.subscribers( &camera.key);
            if self.store.update( camera) && !receivers.is_empty() {
                batch.push( (receivers, ws_msg( "update", w.as_str()))); // one msg per camera (serialized once)
            }
        }

        self.send( batch).await;
    }

    async fn request_viewshed (&mut self, remote_addr: SocketAddr, key: &str, hself: &ActorHandle<LookoutActorMsg>) {
        let is_subscribed = self.subscriptions.is_subscribed( &remote_addr, &Arc::from( key));
        let msg = if !is_subscribed {
            error_msg( &format!("viewshed requires subscription of {key}"))
        } else if let Some(camera) = self.store.get( key) {
            self.viewsheds.request( remote_addr, camera, hself)
        } else {
            error_msg( &format!("no state for camera {key} yet"))
        };
        self.send( vec![ (vec![remote_addr], msg) ]).await;
    }
}

fn dist2 (c: &CameraInfo, cx: f64, cy: f64)->f64 { let (dx,dy) = (c.lon - cx, c.lat - cy); dx*dx + dy*dy }

fn write_bbox (w: &mut JsonWriter, b: &BoundingBox<f64>) {
    w.write_object( |w| {
        w.write_field("west", b.west); w.write_field("south", b.south);
        w.write_field("east", b.east); w.write_field("north", b.north);
    })
}

/// camera JSON for a subscribed camera of which we don't have a state yet
fn write_info_camera_json (w: &mut JsonWriter, info: &CameraInfo, attrs: &CameraAttrs, configured: bool) {
    use odin_common::{geo::GeoPoint3, json_writer::NumFormat};
    let position = GeoPoint3::from_lon_lat_degrees_alt_meters( info.lon, info.lat, info.alt);
    let mut pos = position.to_cartesian3();
    pos.round_to_decimals(0);

    w.write_object( |w| {
        w.write_field("key", info.key.as_ref());
        w.write_field("source", info.source.as_ref());
        w.write_field("id", info.id.as_ref());
        w.write_field("kind", info.kind.as_str());
        w.write_field("name", info.name.as_str());
        if let Some(provider) = &info.provider { w.write_field("provider", provider.as_str()); }
        w.write_json_field("position", &position);
        w.write_json_field("pos", &pos);
        w.write_f64_field("maxFov", info.max_fov, NumFormat::Fp2);
        w.write_f64_field("heightAboveGround", attrs.height_above_ground, NumFormat::Fp1);
        w.write_f64_field("tiltOffset", attrs.tilt_offset, NumFormat::Fp2);
        w.write_field("online", info.online);
        if configured { w.write_field("configured", true); }
        w.write_array_field("data", |_| {});
    })
}

impl_actor! { match msg for Actor<LookoutActor<A>, LookoutActorMsg> where A: DataAction<WsBatch> + Sync as
    AddConnection => cont! { // tell the client it has a new connection, then subscribe all pre-configured cameras
        self.connections.insert( msg.0);
        let mut w = JsonWriter::with_capacity(128);
        w.write_object( |w| {
            w.write_field("date", EpochMillis::now().millis());
            w.write_field("maxSubscriptions", self.config.max_subscriptions);
            w.write_field("hasDem", self.config.dem.is_some());
        });
        self.send( vec![ (vec![msg.0], ws_msg( "init", w.as_str())) ]).await;

        let keys: Vec<Arc<str>> = self.configured.keys().cloned().collect();
        if !keys.is_empty() { self.subscribe( msg.0, keys, false).await; }
    }
    RemoveConnection => cont! {
        self.remove_connection( &msg.0);
    }
    Subscribe => cont! {
        let keys: Vec<Arc<str>> = msg.keys.iter().map( |k| self.config.resolve_key( k)).collect();
        self.subscribe( msg.remote_addr, keys, true).await;
    }
    Unsubscribe => cont! {
        let keys: Vec<Arc<str>> = msg.keys.iter().map( |k| self.config.resolve_key( k)).collect();
        self.unsubscribe( &msg.remote_addr, &keys);
    }
    QueryCameras => cont! {
        match CatalogQuery::new( msg.bbox, msg.pattern.as_deref()) {
            Ok(query) => {
                let ws_msg = self.cameras_msg( &query);
                if msg.watch { self.watchers.insert( msg.remote_addr, query); } else { self.watchers.remove( &msg.remote_addr); }
                self.send( vec![ (vec![msg.remote_addr], ws_msg) ]).await;
            }
            Err(e) => self.send( vec![ (vec![msg.remote_addr], error_msg( &e.to_string())) ]).await
        }
    }
    UnwatchCameras => cont! {
        self.watchers.remove( &msg.0);
    }
    RequestViewshed => cont! {
        let hself = self.hself.clone();
        self.request_viewshed( msg.remote_addr, &msg.key, &hself).await;
    }
    ReleaseViewshed => cont! {
        self.viewsheds.release( &msg.remote_addr, &msg.key);
    }
    AnnotationChanged => cont! { // update our camera states (for new subscribers) and notify all connections
        self.store.set_annotation_status( &msg.image, msg.labels, msg.attributes);

        let mut w = JsonWriter::with_capacity(256);
        w.write_object( |w| {
            w.write_field("date", EpochMillis::now().millis());
            w.write_field("image", msg.image.as_str());
            w.write_field("labels", msg.labels);
            w.write_field("attributes", msg.attributes);
        });
        let receivers: Vec<SocketAddr> = self.connections.iter().copied().collect();
        if !receivers.is_empty() { self.send( vec![ (receivers, ws_msg( "annotation", w.as_str())) ]).await; }
    }
    ExecCameraAction => cont! {
        let camera = self.store.get( &msg.key).cloned();
        if let Err(e) = msg.action.execute( &camera).await { warn!("camera action failed: {e:?}"); }
    }
    SourceUpdate => cont! {
        let hself = self.hself.clone();
        self.source_update( msg, &hself).await;
    }
    ViewshedResult => cont! {
        let hself = self.hself.clone();
        let camera = self.store.get( &msg.key).cloned();
        if let Some(r) = self.viewsheds.handle_result( msg, camera.as_ref(), &hself) {
            self.send( vec![r]).await;
        }
    }
    _Start_ => cont! {
        let hself = self.hself.clone();
        self.start_connectors( hself).await;
    }
    _Terminate_ => stop! {
        for c in self.connectors.iter_mut() { c.terminate(); }
    }
}

/// the default send action, which sends the batch as a `SendWsMsgBatch` to the `SpaServer`
pub use odin_server::subscriptions::server_send_action;
