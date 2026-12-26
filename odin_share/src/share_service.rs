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

//! [`SpaService`] that gives browser clients query based access to a [`SharedStore`], and that manages user roles
//! with their published messages.
//!
//! There is no initial bulk transfer of items. Clients request what they need:
//!
//! | client → server                                         | server → client                                   |
//! |---------------------------------------------------------|---------------------------------------------------|
//! | `queryShared {id, query}`                               | `queryResult {id, items}`                         |
//! | `childrenShared {id, prefix}`                           | `childrenResult {id, prefix, nodes}`              |
//! | `watchShared {id, query}`                               | `queryResult {id, items}`, then `sharedChanged`   |
//! | `unwatchShared {id}`                                    |                                                   |
//! | `setShared {id?, key, type, data, comment?, overwrite?}`| `setResult {id, key, ok, error?}`                 |
//! | `removeShared {id?, key}`                               | `removeResult {id, key, ok, removed, error?}`     |
//!
//! Watches push `sharedChanged {ids, op, key, type, item?}` messages for all store changes that match their query
//! (including changes made by server components or external tools), and `watchReset {ids}` if changes were lost (clients
//! should re-query). Failed requests are answered with `requestFailed {id, error}`.
//!
//! Item owners are set by the server (the name of the authenticated user, if the server uses authentication). Items
//! that have an owner can only be modified or removed by the same user.
//!
//! Role messages (`requestRole`, `publishMsg`, ..) are the same as before. Published messages are appended to daily
//! text log files (`messages__<date>.txt`).

use std::{collections::HashMap, fs::{self, OpenOptions}, io::Write, net::SocketAddr, path::{Path, PathBuf}, sync::{Arc, Mutex}};
use serde::{Serialize, Deserialize};
use serde_json::{json, Value as JsonValue};
use async_trait::async_trait;
use tokio::{sync::{broadcast::error::RecvError, mpsc}, task::JoinHandle};
use chrono::Utc;
use odin_build::pkg_data_dir;
use odin_actor::prelude::*;
use odin_server::prelude::*;
use odin_cesium::CesiumService;
use crate::{
    errors::{OdinShareError, Result},
    load_asset,
    store::{Change, ChangeOp, ItemMeta, Query, RawItem, SharedStore},
    key::KeyPattern,
    value::{is_geo_type, json_bounds},
};

/// the (stable) module path used by clients and ACL configs
pub const MOD_PATH: &str = "odin_share::share_service::ShareService";

//--- incoming request payloads

#[derive(Debug,Deserialize)]
pub struct QueryRequest {
    pub id: String,
    #[serde(default)]
    pub query: Query,
}

#[derive(Debug,Deserialize)]
pub struct ChildrenRequest {
    pub id: String,
    #[serde(default)]
    pub prefix: String,
}

#[derive(Debug,Deserialize)]
pub struct UnwatchRequest {
    pub id: String,
}

#[derive(Debug,Deserialize)]
pub struct SetRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub key: String,
    #[serde(rename="type")]
    pub item_type: String,
    pub data: JsonValue,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default="default_true")]
    pub overwrite: bool,
}

fn default_true()->bool { true }

#[derive(Debug,Deserialize)]
pub struct RemoveRequest {
    #[serde(default)]
    pub id: Option<String>,
    pub key: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PublishCmd {
    pub role: String,
    pub cmd: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PublishMsg {
    pub role: String,
    pub msg: String, // the (single line) message header
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>, // optional (multi-line) message content
}

//--- watches and request processing (independent of the server actor so that it can be tested and reused)

struct Watch {
    query: Query,
    pattern: Option<KeyPattern>,
}

type Watches = HashMap<SocketAddr, HashMap<String,Watch>>;

/// processes shared item requests and computes the messages for store changes. Clones share the same watches
#[derive(Clone)]
pub struct SharedItemHandler {
    store: SharedStore,
    watches: Arc<Mutex<Watches>>,
}

impl SharedItemHandler {
    pub fn new (store: SharedStore)->Self {
        SharedItemHandler { store, watches: Arc::new( Mutex::new( HashMap::new())) }
    }

    pub fn store (&self)->&SharedStore { &self.store }

    /// is `msg_type` one of the shared item requests handled by [`SharedItemHandler::handle_request`]
    pub fn is_item_request (msg_type: &str)->bool {
        matches!( msg_type, "queryShared" | "childrenShared" | "watchShared" | "unwatchShared" | "setShared" | "removeShared")
    }

    /// process an item request from `remote_addr` (authenticated as `user`), returning the response message (if any)
    pub async fn handle_request (&self, remote_addr: SocketAddr, user: Option<&str>, msg_type: &str, payload: &str)->Option<String> {
        let res = match msg_type {
            "queryShared" => self.query( payload).await,
            "childrenShared" => self.children( payload).await,
            "watchShared" => self.watch( remote_addr, payload).await,
            "unwatchShared" => self.unwatch( remote_addr, payload),
            "setShared" => self.set( user, payload).await,
            "removeShared" => self.remove( user, payload).await,
            _ => return None
        };
        match res {
            Ok(response) => response,
            Err(e) => { // payload did not parse or query failed
                let id = serde_json::from_str::<JsonValue>( payload).ok().and_then( |v| v.get("id").cloned()).unwrap_or(JsonValue::Null);
                warn!("shared item request {msg_type} from {remote_addr} failed: {e}");
                ws_json( "requestFailed", json!({ "id": id, "error": e.to_string() }))
            }
        }
    }

    async fn query (&self, payload: &str)->Result<Option<String>> {
        let req: QueryRequest = serde_json::from_str( payload)?;
        let items = self.store.query_raw( &req.query).await?;
        Ok( ws_json( "queryResult", json!({ "id": req.id, "items": items })))
    }

    async fn children (&self, payload: &str)->Result<Option<String>> {
        let req: ChildrenRequest = serde_json::from_str( payload)?;
        let nodes = self.store.children( &req.prefix).await?;
        Ok( ws_json( "childrenResult", json!({ "id": req.id, "prefix": req.prefix, "nodes": nodes })))
    }

    async fn watch (&self, remote_addr: SocketAddr, payload: &str)->Result<Option<String>> {
        let req: QueryRequest = serde_json::from_str( payload)?;
        let pattern = req.query.key_pattern()?;
        // register before querying so that we don't miss changes in between (worst case they are reported twice)
        self.watches.lock().unwrap().entry( remote_addr).or_default()
            .insert( req.id.clone(), Watch { query: req.query.clone(), pattern });

        match self.store.query_raw( &req.query).await {
            Ok(items) => Ok( ws_json( "queryResult", json!({ "id": req.id, "items": items }))),
            Err(e) => {
                self.remove_watch( remote_addr, &req.id);
                Err(e)
            }
        }
    }

    fn unwatch (&self, remote_addr: SocketAddr, payload: &str)->Result<Option<String>> {
        let req: UnwatchRequest = serde_json::from_str( payload)?;
        self.remove_watch( remote_addr, &req.id);
        Ok(None)
    }

    fn remove_watch (&self, remote_addr: SocketAddr, id: &str) {
        let mut watches = self.watches.lock().unwrap();
        if let Some(conn_watches) = watches.get_mut( &remote_addr) {
            conn_watches.remove( id);
            if conn_watches.is_empty() { watches.remove( &remote_addr); }
        }
    }

    /// drop all watches of a closed connection
    pub fn remove_connection (&self, remote_addr: &SocketAddr) {
        self.watches.lock().unwrap().remove( remote_addr);
    }

    pub fn n_watches (&self)->usize {
        self.watches.lock().unwrap().values().map( |w| w.len()).sum()
    }

    /// check if `user` is allowed to modify the existing item with given key
    async fn check_owner (&self, key: &str, user: Option<&str>)->Result<()> {
        if let Some(item) = self.store.get_raw( key).await? {
            if let Some(owner) = &item.owner {
                if Some(owner.as_str()) != user {
                    return Err( OdinShareError::OpFailed( format!("item '{}' is owned by '{owner}'", item.key)))
                }
            }
        }
        Ok(())
    }

    async fn set (&self, user: Option<&str>, payload: &str)->Result<Option<String>> {
        let req: SetRequest = serde_json::from_str( payload)?;
        let res = async {
            if req.overwrite { self.check_owner( &req.key, user).await? }
            let meta = ItemMeta::new( req.comment.clone(), user.map( |u| u.to_string()));
            self.store.set_raw( &req.key, &req.item_type, req.data, meta, req.overwrite).await
        }.await;

        Ok( ws_json( "setResult", match res {
            Ok(()) => json!({ "id": req.id, "key": req.key, "ok": true }),
            Err(e) => json!({ "id": req.id, "key": req.key, "ok": false, "error": e.to_string() })
        }))
    }

    async fn remove (&self, user: Option<&str>, payload: &str)->Result<Option<String>> {
        let req: RemoveRequest = serde_json::from_str( payload)?;
        let res = async {
            self.check_owner( &req.key, user).await?;
            self.store.remove( &req.key).await
        }.await;

        Ok( ws_json( "removeResult", match res {
            Ok(removed) => json!({ "id": req.id, "key": req.key, "ok": true, "removed": removed }),
            Err(e) => json!({ "id": req.id, "key": req.key, "ok": false, "error": e.to_string() })
        }))
    }

    /// compute the `sharedChanged` messages for a store change as (receivers, ws_msg) pairs
    pub async fn change_msgs (&self, change: &Change)->Vec<(Vec<SocketAddr>,String)> {
        // collect matching watch ids per connection without holding the lock across awaits
        let matches: Vec<(SocketAddr, Vec<(String,bool)>)> = { // (watch id, has bbox constraint)
            let watches = self.watches.lock().unwrap();
            watches.iter().filter_map( |(addr, conn_watches)| {
                let ids: Vec<(String,bool)> = conn_watches.iter()
                    .filter( |(_,w)| w.query.matches_change( w.pattern.as_ref(), change))
                    .map( |(id,w)| (id.clone(), w.query.bbox.is_some()))
                    .collect();
                if ids.is_empty() { None } else { Some( (*addr, ids)) }
            }).collect()
        };
        if matches.is_empty() { return Vec::new() }

        let item: Option<RawItem> = if change.op == ChangeOp::Set {
            match self.store.get_raw( &change.key).await {
                Ok(Some(item)) => Some(item),
                Ok(None) => return Vec::new(), // already removed again - the remove change will follow
                Err(e) => { warn!("failed to retrieve changed item {}: {e}", change.key); return Vec::new() }
            }
        } else { None };
        let bounds = item.as_ref().filter( |i| is_geo_type( &i.item_type)).and_then( |i| json_bounds( &i.data));

        let mut msgs = Vec::new();
        for (addr, ids) in matches {
            let (mut set_ids, mut remove_ids) = (Vec::new(), Vec::new());
            {
                let watches = self.watches.lock().unwrap();
                let Some(conn_watches) = watches.get( &addr) else { continue }; // connection gone in the meantime
                for (id, has_bbox) in ids {
                    let in_area = !has_bbox || match (conn_watches.get( &id).and_then( |w| w.query.bbox), bounds) {
                        (Some(bbox), Some(b)) => bbox.intersects( &b),
                        (Some(_), None) => false,
                        _ => true
                    };
                    if item.is_some() && in_area { set_ids.push(id) } else { remove_ids.push(id) }
                }
            }
            if !set_ids.is_empty() {
                if let Some(msg) = ws_json( "sharedChanged", json!({ "ids": set_ids, "op": "set", "key": change.key, "type": change.item_type, "item": item })) {
                    msgs.push( (vec![addr], msg));
                }
            }
            if !remove_ids.is_empty() {
                if let Some(msg) = ws_json( "sharedChanged", json!({ "ids": remove_ids, "op": "remove", "key": change.key, "type": change.item_type })) {
                    msgs.push( (vec![addr], msg));
                }
            }
        }
        msgs
    }

    /// `watchReset` messages for all watches (sent if changes were lost)
    pub fn reset_msgs (&self)->Vec<(Vec<SocketAddr>,String)> {
        let watches = self.watches.lock().unwrap();
        watches.iter().filter_map( |(addr, conn_watches)| {
            let ids: Vec<&String> = conn_watches.keys().collect();
            ws_json( "watchReset", json!({ "ids": ids })).map( |msg| (vec![*addr], msg))
        }).collect()
    }
}

fn ws_json (msg_type: &'static str, payload: JsonValue)->Option<String> {
    WsMsg::json( MOD_PATH, msg_type, payload).ok()
}

//--- message log

/// appends published role messages to daily text files in a directory
#[derive(Debug,Clone)]
pub struct MessageLog {
    dir: PathBuf,
}

impl MessageLog {
    pub fn new (dir: impl Into<PathBuf>)->Self { MessageLog { dir: dir.into() } }

    pub fn default_dir ()->PathBuf { pkg_data_dir!().join("logs") }

    pub fn dir (&self)->&Path { &self.dir }

    /// the log file for the current (UTC) date
    pub fn current_file (&self)->PathBuf {
        self.dir.join( odin_common::fname::FilenameBuilder::new().push_str( "messages").push_date( &Utc::now()).finish( "txt"))
    }

    /// append a message. Content lines are indented
    pub fn log (&self, role: &str, user: Option<&str>, msg: &str, content: Option<&str>)->std::io::Result<()> {
        fs::create_dir_all( &self.dir)?;
        let mut file = OpenOptions::new().create(true).append(true).open( self.current_file())?;
        let time = Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ");
        let user = user.map( |u| format!(" ({u})")).unwrap_or_default();
        let mut text = format!("{time} [{role}]{user} {msg}\n");
        if let Some(content) = content {
            for line in content.lines() { text.push_str("    "); text.push_str( line); text.push('\n'); }
        }
        file.write_all( text.as_bytes())
    }
}

//--- user roles

/// keep track of publisher/subscribers for user roles
struct RoleEntry {
    remote_addr: SocketAddr,
    is_publishing: bool,
    subscribers: Vec<SocketAddr>, // conceptually this is a HashSet but the main use is iteration and cloning
}

impl RoleEntry {
    fn new (remote_addr: SocketAddr)->Self {
        RoleEntry { remote_addr, is_publishing: false, subscribers: Vec::new() }
    }

    fn json_value (&self, role: &str)->JsonValue {
        json!({ "role": role, "isPublishing": self.is_publishing, "nSubscribers": self.subscribers.len() })
    }
}

//--- the service

/// micro service to share data between users and other micro-services, backed by a [`SharedStore`].
/// The (Cesium based) data/role UI is included by default and can be turned off with [`ShareService::with_ui`]
pub struct ShareService {
    handler: SharedItemHandler,
    with_ui: bool,
    users: HashMap<SocketAddr,Option<Arc<str>>>, // authenticated user names of connections
    user_roles: HashMap<String,RoleEntry>,
    msg_log: Option<MessageLog>,
    tasks: Option<ServiceTasks>,
}

/// item requests are processed sequentially (in order of arrival) by a worker task so that db access does not block the
/// server actor but requests of the same client are not reordered
enum WorkItem {
    Request { remote_addr: SocketAddr, user: Option<Arc<str>>, msg_type: String, payload: String },
    RemoveConnection( SocketAddr ),
}

struct ServiceTasks {
    work_tx: mpsc::UnboundedSender<WorkItem>,
    worker: JoinHandle<()>,
    change_task: JoinHandle<()>,
}

impl ShareService {
    /// a new service for the given store that logs published messages into the default dir
    pub fn new (store: SharedStore)->Self {
        ShareService {
            handler: SharedItemHandler::new( store),
            with_ui: true,
            users: HashMap::new(),
            user_roles: HashMap::new(),
            msg_log: Some( MessageLog::new( MessageLog::default_dir())),
            tasks: None,
        }
    }

    /// set the message log (None disables logging)
    pub fn with_message_log (mut self, msg_log: Option<MessageLog>)->Self { self.msg_log = msg_log; self }

    /// include (default) or omit the data/role UI (odin_share.js), which requires the CesiumService. Without UI the
    /// service only provides the client side backend for the shared item API in main.js
    pub fn with_ui (mut self, with_ui: bool)->Self { self.with_ui = with_ui; self }

    pub fn store (&self)->&SharedStore { self.handler.store() }

    fn get_user_roles_json (&self)->JsonValue {
        JsonValue::Array( self.user_roles.iter().map( |(role,e)| e.json_value( role)).collect())
    }

    /// the RoleEntry for `role` if it is owned by the connection with `remote_addr`. Requests for roles that
    /// exist but are owned by another connection are logged and ignored
    fn owned_role (&mut self, role: &str, remote_addr: &SocketAddr, op: &str)->Option<&mut RoleEntry> {
        match self.user_roles.get_mut( role) {
            Some(e) if e.remote_addr == *remote_addr => Some(e),
            Some(_) => {
                warn!("rejected {op} of role '{role}' by non-owner {remote_addr}");
                None
            }
            None => None
        }
    }

    fn user (&self, remote_addr: &SocketAddr)->Option<Arc<str>> {
        self.users.get( remote_addr).cloned().flatten()
    }

    /// start the worker task for item requests and the task that turns store changes into ws messages for watching
    /// clients (once we have a server handle)
    fn ensure_tasks (&mut self, hself: &ActorHandle<SpaServerMsg>) {
        if self.tasks.is_some() { return }

        let (work_tx, mut work_rx) = mpsc::unbounded_channel::<WorkItem>();
        let worker = {
            let handler = self.handler.clone();
            let hself = hself.clone();
            tokio::spawn( async move {
                while let Some(item) = work_rx.recv().await {
                    match item {
                        WorkItem::Request { remote_addr, user, msg_type, payload } => {
                            if let Some(ws_msg) = handler.handle_request( remote_addr, user.as_deref(), &msg_type, &payload).await {
                                if hself.send_msg( SendWsMsg{ remote_addr, ws_msg }).await.is_err() { break } // server is gone
                            }
                        }
                        WorkItem::RemoveConnection(remote_addr) => handler.remove_connection( &remote_addr)
                    }
                }
            })
        };

        let change_task = {
            let handler = self.handler.clone();
            let hself = hself.clone();
            let mut rx = handler.store().subscribe();
            tokio::spawn( async move {
                loop {
                    let batch = match rx.recv().await {
                        Ok(change) => handler.change_msgs( &change).await,
                        Err(RecvError::Lagged(n)) => {
                            warn!("share service missed {n} store changes, resetting watches");
                            handler.reset_msgs()
                        }
                        Err(RecvError::Closed) => break
                    };
                    if !batch.is_empty() {
                        if hself.send_msg( SendWsMsgBatch{ batch }).await.is_err() { break } // server is gone
                    }
                }
            })
        };

        self.tasks = Some( ServiceTasks { work_tx, worker, change_task });
    }

    fn queue_work (&self, item: WorkItem) {
        if let Some(tasks) = &self.tasks {
            if tasks.work_tx.send( item).is_err() { warn!("share service worker terminated") }
        }
    }

    async fn handle_role_msg (&mut self, hself: &ActorHandle<SpaServerMsg>, remote_addr: &SocketAddr, ws_msg_parts: &WsMsgParts<'_>)->OdinServerResult<()> {
        match ws_msg_parts.msg_type {
            "requestRole" => {
                if let Ok(new_role) = serde_json::from_str::<String>( ws_msg_parts.payload) {
                    if !self.user_roles.contains_key( &new_role) {
                        let role_entry = RoleEntry::new( *remote_addr);
                        let jv = role_entry.json_value( &new_role);
                        self.user_roles.insert( new_role.clone(), role_entry);

                        let ws_msg = WsMsg::json( MOD_PATH, "roleAccepted", jv.clone())?;
                        hself.send_msg( SendWsMsg{ remote_addr: *remote_addr, ws_msg}).await?;

                        let ws_msg = WsMsg::json( MOD_PATH, "extRoleAdded", jv)?;
                        hself.send_msg( SendAllOthersWsMsg{ except_addr: *remote_addr, ws_msg}).await?;
                    } else {
                        let ws_msg = WsMsg::json( MOD_PATH, "roleRejected", new_role)?;
                        hself.send_msg( SendWsMsg{ remote_addr: *remote_addr, ws_msg}).await?;
                    }
                }
            }
            "releaseRoles" => {
                if let Ok(roles) = serde_json::from_str::<Vec<String>>( ws_msg_parts.payload) {
                    let released_roles: Vec<String> = roles.into_iter().filter( |r| self.owned_role( r, remote_addr, "release").is_some()).collect();
                    if !released_roles.is_empty() {
                        for role in &released_roles { self.user_roles.remove( role); }
                        let ws_msg = WsMsg::json( MOD_PATH, "rolesDropped", released_roles)?;
                        hself.send_msg( BroadcastWsMsg{ ws_msg}).await?;
                    }
                }
            }
            "startPublishRole" | "stopPublishRole" => {
                let start = ws_msg_parts.msg_type == "startPublishRole";
                if let Ok(role) = serde_json::from_str::<String>( ws_msg_parts.payload) {
                    if let Some(e) = self.owned_role( &role, remote_addr, ws_msg_parts.msg_type) {
                        e.is_publishing = start;
                        let ws_msg = WsMsg::json( MOD_PATH, if start { "startPublish" } else { "stopPublish" }, role)?;
                        hself.send_msg( SendAllOthersWsMsg{ except_addr: *remote_addr, ws_msg}).await?;
                    }
                }
            }
            "publishCmd" => { // pass msg verbatim to all subscribers of the publishing role
                if let Ok(publish_cmd) = serde_json::from_str::<PublishCmd>( ws_msg_parts.payload) {
                    if let Some(e) = self.owned_role( &publish_cmd.role, remote_addr, "publishCmd") {
                        hself.send_msg( SendGroupWsMsg{ addr_group: e.subscribers.clone(), ws_msg: ws_msg_parts.ws_msg.to_string() }).await?;
                    }
                }
            }
            "publishMsg" => { // pass to all subscribers and log
                if let Ok(publish_msg) = serde_json::from_str::<PublishMsg>( ws_msg_parts.payload) {
                    let user = self.user( remote_addr);
                    let msg_log = self.msg_log.clone();
                    if let Some(e) = self.owned_role( &publish_msg.role, remote_addr, "publishMsg") {
                        hself.send_msg( SendGroupWsMsg{ addr_group: e.subscribers.clone(), ws_msg: ws_msg_parts.ws_msg.to_string() }).await?;
                        if let Some(msg_log) = msg_log {
                            if let Err(err) = msg_log.log( &publish_msg.role, user.as_deref(), &publish_msg.msg, publish_msg.content.as_deref()) {
                                eprintln!("failed to log shared message to {:?}: {err}", msg_log.current_file());
                            }
                        }
                    }
                }
            }
            "subscribeRole" | "unsubscribeRole" => {
                let subscribe = ws_msg_parts.msg_type == "subscribeRole";
                if let Ok(role) = serde_json::from_str::<String>( ws_msg_parts.payload) {
                    if let Some(e) = self.user_roles.get_mut( &role) {
                        let idx = e.subscribers.iter().position( |a| *a == *remote_addr);
                        let changed = match (subscribe, idx) {
                            (true, None) => { e.subscribers.push( *remote_addr); true }
                            (false, Some(i)) => { e.subscribers.remove(i); true }
                            _ => false
                        };
                        if changed {
                            let ws_msg = WsMsg::json( MOD_PATH, "updateRole", e.json_value( &role))?;
                            hself.send_msg( BroadcastWsMsg{ ws_msg}).await?;
                        }
                    }
                }
            }
            other => warn!("ignoring unknown websocket message {other}")
        }
        Ok(())
    }
}

#[async_trait]
impl SpaService for ShareService {
    fn mod_path ()->&'static str { MOD_PATH }
    fn get_mod_path (&self)->&str { MOD_PATH }

    fn add_dependencies (&self, spa_builder: SpaServiceList)->SpaServiceList {
        let spa_builder = spa_builder
            .add( build_service!( => UiService::new()))
            .add( build_service!( => WsService::new()));
        if self.with_ui {
            spa_builder.add( build_service!( => CesiumService::new()))
        } else {
            spa_builder
        }
    }

    fn add_components (&self, spa: &mut SpaComponents)->OdinServerResult<()> {
        // the client side item API is part of odin_server (main.js) - this module registers the server store as its backend
        spa.add_module( asset_uri!("odin_share_store.js"));
        if self.with_ui {
            spa.add_module( asset_uri!("odin_share_config.js"));
            spa.add_module( asset_uri!("odin_share.js"));
        }
        spa.add_assets( self_crate!(), load_asset);
        Ok(())
    }

    async fn init_connection (&mut self, hself: &ActorHandle<SpaServerMsg>, _is_data_available: bool, conn: &mut WsConnection)->OdinServerResult<()> {
        self.ensure_tasks( hself);
        self.users.insert( conn.remote_addr, conn.user.as_ref().map( |u| u.name.clone()));

        // we are called from within the server actor - send directly through the connection (see SpaService doc)
        let ws_msg = WsMsg::json( MOD_PATH, "initExtRoles", self.get_user_roles_json())?;
        if let Err(e) = conn.send( ws_msg).await { warn!("failed to send initExtRoles to {}: {e}", conn.remote_addr) }
        Ok(())
    }

    async fn remove_connection (&mut self, hself: &ActorHandle<SpaServerMsg>, remote_addr: &SocketAddr)->OdinServerResult<()> {
        self.queue_work( WorkItem::RemoveConnection( *remote_addr)); // after pending requests of this connection
        self.users.remove( remote_addr);

        let dropped_roles: Vec<String> = self.user_roles.iter().filter( |(_,e)| e.remote_addr == *remote_addr).map( |(r,_)| r.clone()).collect();
        self.user_roles.retain( |_,e| e.remote_addr != *remote_addr);
        if !dropped_roles.is_empty() {
            let ws_msg = WsMsg::json( MOD_PATH, "rolesDropped", dropped_roles)?;
            hself.send_msg( BroadcastWsMsg{ ws_msg}).await?; // remote_addr is already removed from connections
        }

        // update the remaining roles that had remote_addr as a subscriber
        for (role, e) in self.user_roles.iter_mut() {
            if let Some(idx) = e.subscribers.iter().position( |a| *a == *remote_addr) {
                e.subscribers.remove( idx);
                let ws_msg = WsMsg::json( MOD_PATH, "updateRole", e.json_value( role))?;
                hself.send_msg( SendWsMsg{ remote_addr: e.remote_addr, ws_msg}).await?;
            }
        }
        Ok(())
    }

    async fn handle_ws_msg (&mut self, hself: &ActorHandle<SpaServerMsg>, remote_addr: &SocketAddr, ws_msg_parts: &WsMsgParts)->OdinServerResult<WsMsgReaction> {
        if ws_msg_parts.mod_path == MOD_PATH {
            if SharedItemHandler::is_item_request( ws_msg_parts.msg_type) {
                self.queue_work( WorkItem::Request {
                    remote_addr: *remote_addr,
                    user: self.user( remote_addr),
                    msg_type: ws_msg_parts.msg_type.to_string(),
                    payload: ws_msg_parts.payload.to_string()
                });
            } else {
                self.handle_role_msg( hself, remote_addr, ws_msg_parts).await?;
            }
        }
        Ok( WsMsgReaction::None)
    }

    fn terminate_service (&mut self) {
        if let Some(tasks) = self.tasks.take() {
            tasks.worker.abort();
            tasks.change_task.abort();
        }
    }
}
