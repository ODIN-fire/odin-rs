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

use std::{boxed, collections::HashMap, sync::Arc, ops::{Deref,DerefMut},
    net::SocketAddr, future::{Future,ready}, time::SystemTime,
    path::{PathBuf}, any::type_name, fmt::Write,
    result::Result, error::Error
};
use axum::{
    body::Body,
    extract::{
        connect_info::ConnectInfo,
        ws::{Message, WebSocket, WebSocketUpgrade},
        FromRef, Path as AxumPath, Query, RawQuery, Request, State
    },
    http::{HeaderMap, StatusCode, Uri},
    response::{Html, IntoResponse, Response},
    middleware::map_request,
    routing::{get,options,head},
    handler::Handler,
    Router,ServiceExt
};
use http::Method;
use axum_server::{service::MakeService, tls_rustls::RustlsConfig};
use bytes::Bytes;
use futures_util::{sink::SinkExt, stream::{StreamExt, SplitSink, SplitStream}};
use http_body::Body as _;
use http_body_util::{Full, BodyExt, combinators::UnsyncBoxBody};
use odin_build::OdinBuildError;
use tower_http::{services::ServeDir,trace::TraceLayer};
use reqwest::{header::{self, SET_COOKIE}, Client, RequestBuilder};
use reqwest_middleware::{ClientBuilder, ClientWithMiddleware, RequestBuilder as MwRequestBuilder};
use http_cache_reqwest::{Cache, CacheMode, CACacheManager, HttpCache, HttpCacheOptions};
use serde::{Deserialize,Serialize};
use async_trait::async_trait;

use odin_build::LoadAssetFp;
use odin_common::{fs::get_file_basename,strings::{self, mk_query_string},collections::empty_vec, datetime::{epoch_millis,secs}};
pub use odin_common::ws::{WsConnection,AddWsConnection,RemoveWsConnection}; // re-export (it's predominantly used for SpaService implementations)
use odin_macro::define_struct;
use odin_actor::prelude::*;

use crate::{load_asset, asset_uri, self_crate, get_asset_response, spawn_server_task, ServerConfig, WsMsg, WsMsgParts, ws_service};
use crate::auth::{self, ServerAuth, ConnUser, MsgAcl, RoleSet, Revalidation, is_authorized};
use crate::errors::{connect_error, init_error, op_failed, OdinServerError, OdinServerResult};

use tokio::time::timeout;

const HEARTBEAT_TIMER_ID: i64 = 1;
const MAX_MISSED_PINGS: i64 = 3; // close connections that did not respond within this many heartbeat intervals
const PING_SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5); // don't block the server on stalled connections


/// the trait that abstracts a single page application service, which normally represents a visualization
/// layer with its own data (either dynamic or static) and document assets (such as Javascript modules
/// and images) or fragments (HTML elements)
#[async_trait]
pub trait SpaService: Send + Sync + 'static {

    /// used to identify this service on the client side
    fn mod_path()->&'static str where Self: Sized {
        type_name::<Self>()
    }

    fn get_mod_path(&self)->&str {
        type_name::<Self>()
    }

    /// override this if the service depends on other services. Default is it doesn't
    fn add_dependencies (&self, sb: SpaServiceList)->SpaServiceList {sb} // defaut is no dependencies

    /// this adds document fragments and route data for this micro service
    /// Called during server construction to accumulate components of all included SpaServices
    fn add_components (&self, spa: &mut SpaComponents) -> OdinServerResult<()>;

    /// is this a service that implements a websocket
    fn is_websocket (&self)->bool {
        false
    }

    /// called from server actor after receiving an AddConnection message from the ws route handler
    /// If data is not owned by service this triggers a data action
    /// NOTE: this is called from within the actor loop of the server, i.e. we should NOT await message sends
    /// to the server from within init_connection() implementations as this might deadlock if the server mailbox is full.
    /// Directly send websocket messages through `conn.send(..)` in this case (which is also more efficient)
    async fn init_connection (&mut self, hself: &ActorHandle<SpaServerMsg>, is_data_available: bool, conn: &mut WsConnection) -> OdinServerResult<()> {
        Ok(())
    }

    /// can be used to broadcast newly available data to all connections. This is normally sent from an init action
    /// of the actor providing service data. It is useful if the ws messages to be sent would be expensive to create
    /// and hence should be avoided if there are no connections yet.
    /// Returns a result with a boolean value indicating if the data required by the service is available
    async fn data_available (&mut self, hself: &ActorHandle<SpaServerMsg>, has_connections: bool,
                             sender_id: &str, data_type: &str) -> OdinServerResult<bool> {
        Ok(true)
    }

    /// called from within the server task. Override if service processes incomingg websocket message.
    /// Although we pass in hself and hence services could send SendWsMsg/BroadcastWsMsg messages to respond we also
    /// use a result type that can bypass additional messages since this is already executing in the SpaServer actor task
    async fn handle_ws_msg (&mut self,
        hself: &ActorHandle<SpaServerMsg>, remote_addr: &SocketAddr, ws_msg_parts: &WsMsgParts
    ) -> OdinServerResult<WsMsgReaction> {
        Ok( WsMsgReaction::None )
    }

    /// role requirements for incoming websocket messages of this service as `(key, role-names)` pairs. Keys are
    /// `"<mod_path>:<msg_type>"` or `"<mod_path>"` (all message types of a JS module). Messages from users without
    /// any of the required roles are not passed to [`Self::handle_ws_msg`]. This is only used if the server has
    /// authentication enabled. Defaults can be overridden by the `ws_msg_roles` field of the server's `AuthConfig`.
    /// Role names have to be configured (or the key overridden) - otherwise the server refuses to start
    fn ws_msg_roles (&self)->Vec<(String,Vec<String>)> {
        Vec::new()
    }

    /// role names required for this service as a whole (empty means the service is public). This is only used if the
    /// server has authentication enabled. For connections of users without any of these roles the server
    /// - does not call [`Self::init_connection`]
    /// - does not send websocket messages of this service's [`Self::get_mod_path`]
    /// - does not pass incoming messages of this service to [`Self::handle_ws_msg`] (unless `ws_msg_roles` says otherwise)
    ///
    /// Defaults can be overridden by the `service_roles` field of the server's `AuthConfig`, which can also protect
    /// individual outgoing message types (`"<mod_path>:<msg_type>"` keys). Note that only `WsMsg` formatted messages
    /// can be filtered and that HTTP routes and assets are not covered - sensitive data URLs have to be sent as WsMsg
    fn service_roles (&self)->Vec<String> {
        Vec::new()
    }

    /// called when a connection is dropped by the client. Use to clean up SpaService instances that have to keep track of connections
    /// This is async so that it can send messages (e.g. to Broadcase WsMsgs to other connections)
    async fn remove_connection (&mut self, hself: &ActorHandle<SpaServerMsg>, remote_addr: &SocketAddr) -> OdinServerResult<()> {
       Ok(())
    }

    /// called when the SpaServer is terminated. Use to store persistent data of a SpaService.
    /// Note this is sync and does not provide a server handle since that server wouldn't process any more messages
    fn terminate_service (&mut self) {
        // no default action
    }
}

/// Service response to incoming websocket messages
#[derive(PartialEq)]
pub enum WsMsgReaction {
    Send(String),
    Broadcast(String),
    None
}

/// SpaServer internal structure to keep track of SpaService objects and their server-specific state
struct SpaSvc {
    service: Box<dyn SpaService>, // we can keep this in a Box since this is not shared and only used from within the actor task
    is_data_available: bool, // this is where we store the data_available() response of the service
    required: Option<RoleSet>, // roles required for this service (None if public or no authentication)
}

impl SpaSvc {
    pub fn new (service: impl SpaService)->Self {
        SpaSvc {
            service: Box::new(service),
            is_data_available: false,
            required: None,
        }
    }
}

impl Deref for SpaSvc {
    type Target = Box<dyn SpaService>;
    fn deref(&self) -> &Self::Target { &self.service }
}

impl DerefMut for SpaSvc {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.service }
}

/// an object to build SpaService lists from services that can recursively depend on other services.
/// Each service type is included just once, in the order of first occurrence
pub struct SpaServiceList {
    seen: Vec<&'static str>,
    services: Vec<SpaSvc>,
}

impl SpaServiceList {
    pub fn new ()->Self { SpaServiceList{seen: Vec::new(), services: Vec::new()} }

    /// this is the version for infallible service ctor construction
    pub fn add<F,T> (self, svc_ctor: F)->Self
        where F: FnOnce()->T, T: SpaService + 'static
    {
        let name = type_name::<T>();
        if !self.seen.contains(&name) {
            let svc = svc_ctor();
            let mut sb = svc.add_dependencies( self);
            sb.seen.push(name);

            let svc_state = SpaSvc::new(svc);
            sb.services.push( svc_state);

            sb
        } else {
            self
        }
    }

    /// use this if the service ctor construction can fail (use the ? operator on the call result)
    /// (alternatively you can use the capture variable section of the build_service! macro to instantiate fallible parts
    /// if it can be evaluated at the point of the add() call)
    pub fn try_add<F,T,E> (self, svc_ctor: F)->OdinServerResult<Self>
        where F: FnOnce()->std::result::Result<T,E>, T: SpaService + 'static, E: std::error::Error
    {
        let name = type_name::<T>();
        if !self.seen.contains(&name) {
            let svc = svc_ctor().map_err(|e| OdinServerError::OpFailed( format!("failed to instantiate service {name}: {e}")))?;
            let mut sb = svc.add_dependencies( self);
            sb.seen.push(name);

            let svc_state = SpaSvc::new(svc);
            sb.services.push( svc_state);

            Ok(sb)
        } else {
            Ok(self)
        }
    }
}

/// this is the state that can be passed into service specific axum handlers
/// note this has to clone efficiently and needs to be invariant
#[derive(Clone)]
pub struct SpaServerState {
    pub name: Arc<String>,
    pub hself: ActorHandle<SpaServerMsg>,
    pub auth: Option<Arc<ServerAuth>>, // None if the server does not use authentication
}

macro_rules! proxy_handler {
    ($http_client:ident, $proxies:ident) => {
        {
            let http_client = $http_client.clone();
            let proxies = $proxies.clone();
            move |path: AxumPath<String>, query: RawQuery, req: Request| { SpaServer::proxy_handler(path, query, req, http_client, proxies) }
        }
    }
}

/// the actor state for a single page application server actor
pub struct SpaServer {
    config: ServerConfig,
    name: String, // this is not from the config so that we can have the same for different apps
    services: Vec<SpaSvc>,

    connections: HashMap<SocketAddr,WsConnection>, // updated when receiving an AddConnection actor message
    server_task: Option<JoinHandle<()>>, // for the server task itself, initialized upon _Start_
    heartbeat_timer: Option<AbortHandle>,

    auth: Option<Arc<ServerAuth>>, // set in start_server() if the config has an `auth` section
    ws_acl: MsgAcl, // role requirements for incoming websocket messages (empty if no auth)
    out_acl: Option<Arc<MsgAcl>>, // role requirements for services and outgoing websocket messages (None if there are none)
}

impl SpaServer {

    pub fn new (config: ServerConfig, name: impl ToString, service_list: SpaServiceList)->Self {
        SpaServer {
            config,
            name: name.to_string(),
            services: service_list.services,
            connections: HashMap::new(),
            server_task: None,
            heartbeat_timer: None,
            auth: None,
            ws_acl: MsgAcl::new(),
            out_acl: None,
        }
    }

    /// the URL of the application document. If passkeys are used with `localhost` as WebAuthn relying party this
    /// uses `localhost` instead of a loopback IP address (passkeys do not work with IP addresses)
    pub fn doc_url (&self)->String {
        let proto = if self.config.tls.is_some() {"https"} else {"http"};
        match &self.config.auth {
            Some(auth) if auth.rp_id == "localhost" && self.config.sock_addr.is_loopback() =>
                format!("{proto}://localhost:{}/{}", self.config.sock_addr.port(), self.name),
            _ => format!("{}/{}", self.config.url(), self.name)
        }
    }

    fn requires_websocket (&self)->bool {
        self.services.iter().find( |s| s.is_websocket()).is_some()
    }

    fn has_connections (&self)->bool {
        !self.connections.is_empty()
    }

    /// called when receiving _Start_ message
    async fn start_server (&mut self, hself: ActorHandle<SpaServerMsg>)->OdinServerResult<()> {
        if self.server_task.is_none() {
            if self.config.access.is_some() {
                return Err( op_failed("'access' (static access keys) is not supported by SpaServer - use 'auth' instead"))
            }
            if let Some(auth_config) = &self.config.auth {
                let auth = ServerAuth::new( &self.config, auth_config).await?;
                let defaults: Vec<(String,Vec<String>)> = self.services.iter().flat_map( |s| s.service.ws_msg_roles()).collect();
                self.ws_acl = auth.ws_msg_acl( &defaults)?;

                let defaults: Vec<(String,Vec<String>)> = self.services.iter()
                    .filter_map( |s| { let roles = s.service.service_roles(); (!roles.is_empty()).then( || (s.service.get_mod_path().to_string(), roles)) })
                    .collect();
                let out_acl = auth.service_acl( &defaults)?;
                for svc in self.services.iter_mut() {
                    let mod_path = svc.service.get_mod_path().to_string();
                    svc.required = out_acl.module_required( &mod_path);
                    if let Some(required) = svc.required { // protected services also protect their incoming messages per default
                        if !self.ws_acl.contains_key( &mod_path) { self.ws_acl.set( &mod_path, required) }
                        println!("service {mod_path} requires roles {:?}", auth.role_map().names_of( required));
                    }
                }
                if !out_acl.is_empty() { self.out_acl = Some( Arc::new( out_acl)) }

                println!("user authentication enabled ({:?})", auth.config().methods);
                self.auth = Some( Arc::new( auth));
            }

            let router = self.build_router( &hself)?;
            self.server_task = Some( spawn_server_task( &self.config, router).await?);
            println!("serving SPA on {}", self.doc_url());

            if let Some(heartbeat_interval) = self.config.heartbeat_interval {
                println!("started connection heartbeat timer ({}sec)", heartbeat_interval.as_secs());
                self.heartbeat_timer = Some( hself.start_repeat_timer( HEARTBEAT_TIMER_ID, heartbeat_interval, false)? );
            }

            Ok(())

        } else {
            Err(op_failed("server task already running"))
        }
    }

    fn open (&self) {
        let url = self.doc_url();
        println!("opening default browser on {}", url);
        open::that( url);
    }

    fn build_router (&self, hself: &ActorHandle<SpaServerMsg>)->OdinServerResult<Router> {
        let comps = SpaComponents::from_svcs( self.name.clone(), &self.services)?;
        let doc = Arc::new(comps.to_html( &self.name));
        let assets = comps.assets.clone();

        let spa_server_state = SpaServerState { // note this is immutable state
            name: Arc::new( self.name.clone()),
            hself: hself.clone(),
            auth: self.auth.clone(),
        };

        //--- the document route
        let doc_path = format!("/{}", self.name);
        let mut router = if let Some(auth) = &self.auth {
            // without a valid session we serve a login document that preloads our assets
            let login_doc = Arc::new( comps.to_auth_html( &self.name, "login", &auth.client_config()));
            let service_roles = Arc::new( self.service_roles_json( auth));
            let auth = auth.clone();
            Router::new().route( &doc_path, get( move |headers: HeaderMap| { Self::auth_doc_handler( headers, doc, login_doc, auth, service_roles) }))
        } else {
            Router::new().route( &doc_path, get( move |req: Request| { Self::doc_handler( req, doc) }))
        };

        //--- authentication routes (login, enrollment, logout, user info)
        if let Some(auth) = &self.auth {
            let enroll_doc = Arc::new( comps.to_auth_html( &self.name, "enroll", &auth.client_config()));
            router = router.route( &format!("/{}/auth/enroll", self.name), get( move || { Self::html_response( enroll_doc) }));

            let hself = hself.clone();
            let on_logout: auth::LogoutHook = Arc::new( move |session| { let _ = hself.try_send_msg( CloseSessionConnections{ session }); });
            router = router.nest( &format!("/{}/auth", self.name), auth::auth_router( auth.clone(), on_logout));
        }

        //--- service specific routes
        for rf in comps.routes {
            router = rf(router, spa_server_state.clone());
        }

        //--- explicitly protected service routes (unprotected if there is no auth)
        for (key, default_roles, rf) in comps.protected_routes {
            if let Some(auth) = &self.auth {
                let required = auth.route_roles( &key, &default_roles)?;
                let protected = auth::protect( rf( Router::new(), spa_server_state.clone()), auth.clone(), required);
                router = router.merge( protected);
            } else {
                router = rf( router, spa_server_state.clone());
            }
        }

        //--- proxies (require an authenticated session unless disabled by config so that we are not an open proxy)
        let http_client = self.create_cached_client();
        let proxies = Arc::new(comps.proxies);  // used in mutiple handlers so we have to make it shareable
        let proxy_url = format!("/{}/proxy/{{*unmatched}}", self.name);
        let proxy_router = Router::new()
            .route( &proxy_url, options( proxy_handler!( http_client, proxies)))
            .route( &proxy_url, head( proxy_handler!( http_client, proxies)))
            .route( &proxy_url, get( proxy_handler!( http_client, proxies)));
            // TODO shall we also support POST ?
        router = match &self.auth {
            Some(auth) if auth.config().protect_proxies => router.merge( auth::protect( proxy_router, auth.clone(), RoleSet::NONE)),
            _ => router.merge( proxy_router)
        };

        //--- assets (always public - they must not contain sensitive data). 'key' is the owning crate
        router = router.route( &format!("/{}/asset/{{key}}/{{*unmatched}}", self.name), get({
            move |uri_elems: AxumPath<(String,String)>, req: Request| { Self::asset_handler(uri_elems, req, assets)}
        }));

        // note this won't do anything unless there also is a tracing subscriber set somewhere
        if cfg!(feature="trace_server") {
            router = router.layer(TraceLayer::new_for_http());
        }

        Ok(router)
    }

    fn create_cached_client (&self)->ClientWithMiddleware {
        let mode = CacheMode::Default;
        let manager = CACacheManager::new( odin_build::cache_dir().join("proxies"), true);
        let options = HttpCacheOptions::default();

        ClientBuilder::new(Client::new())
            .with( Cache( HttpCache {mode, manager, options}))
            .build()
    }

    async fn doc_handler (req: Request, doc: Arc<String>) -> Response {
        (StatusCode::OK, Body::from(doc.to_string())).into_response()
    }

    /// document handler for servers with authentication - serve the application document if the request has a valid
    /// session, otherwise the login document
    async fn auth_doc_handler (headers: HeaderMap, doc: Arc<String>, login_doc: Arc<String>, auth: Arc<ServerAuth>, service_roles: Arc<serde_json::Value>) -> Response {
        match auth.request_user( &headers).await {
            Some(user) => {
                // embed the user and the roles of protected services so that ui.js can provide synchronous
                // isUserAuthorized(role) and isServiceAuthorized(mod) checks during module init
                let info = serde_json::json!({ "name": user.name.as_ref(), "roles": auth.role_map().names_of( user.roles), "services": service_roles.as_ref() });
                let script = format!("<head>\n<script>window.odinUser={};</script>", info.to_string().replace('<', "\\u003c"));
                Self::html_response( Arc::new( doc.replacen( "<head>", &script, 1))).await
            }
            None => Self::html_response( login_doc).await
        }
    }

    /// `{ "<mod_path>": [<role-name>..], ..}` for all protected services (an empty role list means any authenticated user)
    fn service_roles_json (&self, auth: &ServerAuth)->serde_json::Value {
        let map: serde_json::Map<String,serde_json::Value> = self.services.iter()
            .filter_map( |svc| svc.required.map( |r| (svc.service.get_mod_path().to_string(), serde_json::json!( auth.role_map().names_of(r)))))
            .collect();
        serde_json::Value::Object( map)
    }

    async fn html_response (doc: Arc<String>) -> Response {
        ([(header::CONTENT_TYPE, "text/html; charset=utf-8"), (header::CACHE_CONTROL, "no-store")], doc.to_string()).into_response()
    }

    async fn proxy_handler (path: AxumPath<String>, query: RawQuery, req: Request,
                            http_client: ClientWithMiddleware, proxies: Arc<HashMap<String,ProxySpec>>) -> Response {
        if let Some(idx) = path.find('/') {
            let key = &path[0..idx];

            if let Some(proxy_spec) = proxies.get(key) {
                let rel_path = &path[idx+1..];
                let proxy_req = proxy_spec.create_request( &http_client, req.method(), rel_path, &query, req.headers());

                let reqwest_response = match proxy_req.send().await {
                    Ok(res) => res,
                    Err(err) => {
                        return (StatusCode::BAD_REQUEST, Body::empty()).into_response();
                    }
                };

                Response::builder()
                    .status(reqwest_response.status().as_u16())
                    .body(Body::from_stream(reqwest_response.bytes_stream()))
                    .unwrap()

            } else {
                (StatusCode::BAD_REQUEST, "not proxied").into_response()
            }
        } else {
            (StatusCode::BAD_REQUEST, "not proxied").into_response()
        }
    }


    async fn asset_handler (uri_elems: AxumPath<(String,String)>, req: Request,
                            assets: HashMap<&'static str,LoadAssetFp>) -> Response {
        let AxumPath((key,path)) = uri_elems;

        if let Some(lookup_fn) = assets.get( key.as_str()) {
            let filename = path.as_str();
            match lookup_fn( filename) {
                Ok(bytes) => {
                    // assets are revalidated with ETags so that browsers can use cached copies (e.g. preloaded by the
                    // login document) without serving stale assets during development
                    let etag = asset_etag( &bytes);
                    if req.headers().get( header::IF_NONE_MATCH).map( |v| v.as_bytes() == etag.as_bytes()).unwrap_or(false) {
                        return (StatusCode::NOT_MODIFIED, [(header::ETAG, etag), (header::CACHE_CONTROL, "no-cache".to_string())]).into_response()
                    }
                    let mut response = get_asset_response( filename, bytes);
                    let hdrs = response.headers_mut();
                    if let Ok(v) = header::HeaderValue::from_str( &etag) { hdrs.insert( header::ETAG, v); }
                    hdrs.insert( header::CACHE_CONTROL, header::HeaderValue::from_static("no-cache"));
                    response
                }
                Err(e) => {
                    // TODO - this has to discriminate between not found and extraction error
                    (StatusCode::NOT_FOUND, filename.to_string()).into_response()
                }
            }
        } else { // unknown asset crate
            (StatusCode::NOT_FOUND, "unknown asset category").into_response()
        }
    }

    /// called when receiving AddConnection message
    /// note that we shouldn't block in an await for sending to ourselves
    async fn add_connection(&mut self, hself: ActorHandle<SpaServerMsg>, remote_addr: SocketAddr, ws: WebSocket, user: Option<Arc<ConnUser>>)->OdinServerResult<()> {
        let raddr = remote_addr.clone();
        let name = raddr.to_string();
        let (mut ws_sender, mut ws_receiver) = ws.split();

        let last_recv = WsConnection::new_last_recv();
        let ws_receiver_task = {
            let hself = hself.clone();
            let remote_addr = remote_addr.clone();
            let last_recv = last_recv.clone();

            spawn( &name, async move {
                while let Some(Ok(msg)) = ws_receiver.next().await {
                    WsConnection::touch( &last_recv); // any message (including pongs) shows the connection is alive
                    match msg {
                        Message::Text(msg) => {
                            if !msg.is_empty() {
                                hself.send_msg( DispatchIncomingWsMsg{remote_addr,ws_msg: msg.to_string()}).await;
                            }
                        }
                        Message::Close(_) => break,
                        Message::Ping(_) | Message::Pong(_) => {} // pings are answered by axum
                        Message::Binary(_) => println!("ignoring binary message")
                    }
                }
                hself.send_msg( RemoveWsConnection{remote_addr}).await;
            })?
        };

        let user_name = user.as_ref().map( |u| format!(" user '{}'", u.name)).unwrap_or_default();
        let out_acl = if user.is_some() { self.out_acl.clone() } else { None };
        let conn = WsConnection { remote_addr, ws_sender, ws_receiver_task, user, out_acl, last_recv };
        self.connections.insert( raddr, conn);
        println!("connection added: {remote_addr:?}{user_name} ({})", self.connections.len());

        let conn_ref = self.connections.get_mut( &raddr).unwrap();

        for svc in self.services.iter_mut() { // tell services to send their initial data (if the user is authorized)
            if conn_ref.is_authorized_for( svc.required) {
                svc.service.init_connection( &hself, svc.is_data_available, conn_ref).await.map_err(|e| connect_error(e))?;
            }
        }

        Ok(())
    }

    async fn remove_connection (&mut self, hself: ActorHandle<SpaServerMsg>, remote_addr: SocketAddr)->OdinServerResult<()> {
        self.connections.remove(&remote_addr);
        println!("connection removed: {remote_addr:?} ({})", self.connections.len());

        for svc in self.services.iter_mut() {
            svc.service.remove_connection( &hself, &remote_addr).await?;
        }

        Ok(())
    }

    async fn check_connections (&mut self, hself: ActorHandle<SpaServerMsg>)->OdinServerResult<()> {
        if let Some(auth) = self.auth.clone() {
            self.revalidate_connections( hself.clone(), &auth).await?;
        }

        if !self.connections.is_empty() {
            let now = epoch_millis();
            let msg = Message::text( format!("__ping__ {now}")); // client side latency measurement (note this is not JSON)
            let ping = Message::Ping( Bytes::new()); // protocol level ping - browsers automatically respond with a pong

            // connections that silently dropped (no close from the client, e.g. network loss or sleeping laptops) do not
            // end the receiver stream until the TCP connection times out, which can take a long time. Services that keep
            // per-connection state (e.g. subscriptions) rely on `remove_connection` calls, hence we close connections
            // that did not respond to MAX_MISSED_PINGS heartbeats or that we can't send to (within a timeout)
            let max_silence = self.config.heartbeat_interval.map( |d| d.as_millis() as i64 * MAX_MISSED_PINGS).unwrap_or( i64::MAX);
            let mut dropped: Vec<SocketAddr> = Vec::new();
            for conn in self.connections.values_mut() {
                if now - conn.last_recv_millis() > max_silence {
                    warn!("no response from {:?} for {}sec", conn.remote_addr, (now - conn.last_recv_millis()) / 1000);
                    dropped.push( conn.remote_addr);
                    continue
                }

                let sent = timeout( PING_SEND_TIMEOUT, async {
                    conn.ws_sender.feed( msg.clone()).await?;
                    conn.ws_sender.feed( ping.clone()).await?;
                    conn.ws_sender.flush().await
                }).await;
                match sent {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => { error!("failed to send ping to {:?}: {}", conn.remote_addr, e); dropped.push( conn.remote_addr); }
                    Err(_) => { error!("ping send to {:?} timed out", conn.remote_addr); dropped.push( conn.remote_addr); }
                }
            }

            for remote_addr in dropped {
                println!("closing connection {remote_addr:?} (ping failed)");
                self.close_connection( hself.clone(), remote_addr).await?;
            }
        }
        Ok(())
    }

    /// close connections with expired or revoked sessions and update roles of connections whose user roles have
    /// changed (notifying the client with a `__system__` message)
    async fn revalidate_connections (&mut self, hself: ActorHandle<SpaServerMsg>, auth: &ServerAuth)->OdinServerResult<()> {
        auth.refresh().await;

        let mut invalid: Vec<SocketAddr> = Vec::new();
        for conn in self.connections.values_mut() {
            if let Some(user) = &conn.user {
                match auth.revalidate( user) {
                    Revalidation::Valid => {}
                    Revalidation::RolesChanged(roles) => {
                        let old_roles = user.roles;
                        conn.user = Some( Arc::new( ConnUser{ roles, ..(**user).clone() }));
                        let role_names: Vec<&str> = auth.role_map().names_of( roles);
                        let msg = serde_json::json!({ "mod": "__system__", "userChanged": { "roles": role_names } }).to_string();
                        let _ = conn.ws_sender.send( Message::text( msg)).await;

                        // update protected services: initialize newly granted ones, notify the client about revoked ones
                        for svc in self.services.iter_mut() {
                            if let Some(required) = svc.required {
                                match (old_roles.satisfies( required), roles.satisfies( required)) {
                                    (false, true) => {
                                        println!("service {} granted for connection {:?}", svc.service.get_mod_path(), conn.remote_addr);
                                        svc.service.init_connection( &hself, svc.is_data_available, conn).await.map_err(|e| connect_error(e))?;
                                    }
                                    (true, false) => {
                                        println!("service {} revoked for connection {:?}", svc.service.get_mod_path(), conn.remote_addr);
                                        let msg = serde_json::json!({ "mod": "__system__", "serviceRevoked": { "mod": svc.service.get_mod_path() } }).to_string();
                                        let _ = conn.ws_sender.send( Message::text( msg)).await;
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    Revalidation::Invalid => invalid.push( conn.remote_addr)
                }
            }
        }
        for remote_addr in invalid {
            println!("closing connection {remote_addr:?} (session expired or revoked)");
            self.close_connection( hself.clone(), remote_addr).await?;
        }
        Ok(())
    }

    /// close all connections of a (logged out) session
    async fn close_session_connections (&mut self, hself: ActorHandle<SpaServerMsg>, session: Arc<str>)->OdinServerResult<()> {
        let addrs: Vec<SocketAddr> = self.connections.values()
            .filter( |c| c.user.as_ref().map( |u| u.session == session).unwrap_or(false))
            .map( |c| c.remote_addr).collect();
        for remote_addr in addrs {
            println!("closing connection {remote_addr:?} (logout)");
            self.close_connection( hself.clone(), remote_addr).await?;
        }
        Ok(())
    }

    /// server initiated close of a websocket connection
    async fn close_connection (&mut self, hself: ActorHandle<SpaServerMsg>, remote_addr: SocketAddr)->OdinServerResult<()> {
        if let Some(conn) = self.connections.get_mut( &remote_addr) {
            let _ = conn.ws_sender.send( Message::Close(None)).await;
            let _ = conn.ws_sender.close().await;
            conn.ws_receiver_task.abort(); // otherwise it would send a RemoveWsConnection
            self.remove_connection( hself, remote_addr).await?;
        }
        Ok(())
    }

    // FIXME - these should use timeouts (we can't have a connection block the server)

    async fn data_available (&mut self, hself: ActorHandle<SpaServerMsg>, sender_id: Arc<String>, data_type: &'static str)->OdinServerResult<()> {
        let has_connections = self.has_connections();

        for svc in self.services.iter_mut() {
            match svc.data_available( &hself, has_connections, sender_id.as_str(), data_type).await {
                Ok(true) => svc.is_data_available = true,
                Ok(false) => {}
                Err(e) => error!("data available check failed: {e}")
            }
        }
        Ok(())
    }

    /// called when receiving a DispatchIncomingWsMsg actor message
    async fn dispatch_incoming_ws_msg (&mut self, hself: ActorHandle<SpaServerMsg>, remote_addr: SocketAddr, msg: String)->OdinServerResult<()> {
        if let Some( ws_msg_parts ) = ws_service::extract_ws_msg_parts(&msg) {
            if ws_msg_parts.msg_type == "__system__" {  // check for system messages first
                match ws_msg_parts.payload {
                    stringify!("reinitialize") => self.reinitialize_svc(hself, remote_addr, ws_msg_parts.mod_path).await?,
                    _ => {} // nothing else yet
                }

            } else { // this is a service specific application message - dispatch to each service to see if they want to process it
                // check message authorization first (ws_acl is empty if the server does not use authentication)
                if !self.ws_acl.is_empty() {
                    if let Some(required) = self.ws_acl.required( ws_msg_parts.mod_path, ws_msg_parts.msg_type) {
                        let user = self.connections.get( &remote_addr).and_then( |c| c.user.clone());
                        if !is_authorized( user.as_deref(), required) {
                            let msg = serde_json::json!({ "mod": "__system__", "denied": { "mod": ws_msg_parts.mod_path, "msgType": ws_msg_parts.msg_type } }).to_string();
                            return self.send_ws_msg( remote_addr, msg).await;
                        }
                    }
                }

                // this is ugly - we have to sequentialize the service loop and the response processing so that we don't keep the mutable self borrow open,
                // which would prohibit to call broadcast_/send_ws_msg(&mut self,...). The nested loops are just a way to avoid heap allocating the results
                let mut i = 0;
                let n = self.services.len();

                while i < n {
                    let mut response: WsMsgReaction = WsMsgReaction::None;

                    for svc in &mut self.services[i..] {
                        response = svc.handle_ws_msg( &hself, &remote_addr, &ws_msg_parts).await?;
                        i += 1;
                        if response != WsMsgReaction::None { break }
                    }

                    match response {
                        WsMsgReaction::Broadcast(m) => self.broadcast_ws_msg(m).await?,
                        WsMsgReaction::Send(m) => self.send_ws_msg( remote_addr, m).await?,
                        WsMsgReaction::None => {}
                    }
                }
            }
        }
        Ok(())
    }

    async fn reinitialize_svc (&mut self, hself: ActorHandle<SpaServerMsg>, remote_addr: SocketAddr, mod_path: &str)->OdinServerResult<()>{
        if let Some(conn_ref) = self.connections.get_mut( &remote_addr) {
            if let Some(svc) = self.services.iter_mut().find( |svc| svc.service.get_mod_path() == mod_path) {
                if !conn_ref.is_authorized_for( svc.required) { return Ok(()) } // user is not authorized for this service
                println!("reinitializing service {} for connection {remote_addr:?}", mod_path);
                svc.service.init_connection( &hself, svc.is_data_available, conn_ref).await.map_err(|e| connect_error(e))?;
            }
        }
        Ok(())
    }

    /// roles required to receive the (serialized WsMsg) message `m`, None if the message is not protected.
    /// This only inspects the message prefix and is a no-op if there are no protected services/messages
    #[inline]
    fn required_for (&self, m: &str)->Option<RoleSet> {
        self.out_acl.as_ref().and_then( |acl| acl.required_for_ws_msg( m))
    }

    /// send a ws message to all connections.
    /// this does not bail on message delivery failure
    async fn broadcast_ws_msg (&mut self, m: String)->OdinServerResult<()> {
        // TODO - use feed() or send_all() for batches
        let required = self.required_for( &m);
        let ws_msg = Message::text(m);
        for conn in self.connections.values_mut() {
            if !conn.is_authorized_for( required) { continue }
            if let Err(e) = conn.ws_sender.send(ws_msg.clone()).await {
                error!("failed to broadcast ws message to {:?}: {}", conn.remote_addr, e);
            }
        }
        Ok(())
    }

    /// send ws message to all but `except_addr`. Use this for messages that originate from `except_addr`
    /// and should only be distributed to other connections
    async fn send_all_others_ws_msg (&mut self, except_addr: SocketAddr, m: String)->OdinServerResult<()> {
        let required = self.required_for( &m);
        let ws_msg = Message::text(m);
        for conn in self.connections.values_mut() {
            if conn.remote_addr != except_addr && conn.is_authorized_for( required) {
                if let Err(e) = conn.ws_sender.send(ws_msg.clone()).await {
                    error!("failed to distribute ws message to {:?}: {}", conn.remote_addr, e);
                }
            }
        }
        Ok(())
    }

    /// send ws message to the provided group of remote addresses
    async fn send_group_ws_msg (&mut self, addr_group: Vec<SocketAddr>, m: String)->OdinServerResult<()> {
        let required = self.required_for( &m);
        let ws_msg = Message::text(m);
        for remote_addr in &addr_group {
            if let Some(conn) = self.connections.get_mut(remote_addr) {
                if !conn.is_authorized_for( required) { continue }
                if let Err(e) = conn.ws_sender.send(ws_msg.clone()).await {
                    error!("failed to distribute ws message to {:?}: {}", conn.remote_addr, e);
                }
            }
        }
        Ok(())
    }

    /// send each message of the batch to its group of remote addresses. Messages to the same connection are fed and
    /// then flushed once per connection (in batch order)
    async fn send_ws_msg_batch (&mut self, batch: Vec<(Vec<SocketAddr>,String)>)->OdinServerResult<()> {
        let mut fed: Vec<SocketAddr> = Vec::new();
        for (addr_group, m) in batch {
            let required = self.required_for( &m);
            let ws_msg = Message::text(m);
            for remote_addr in &addr_group {
                if let Some(conn) = self.connections.get_mut( remote_addr) {
                    if !conn.is_authorized_for( required) { continue }
                    match conn.ws_sender.feed( ws_msg.clone()).await {
                        Ok(()) => if !fed.contains( remote_addr) { fed.push( *remote_addr) },
                        Err(e) => error!("failed to send ws message to {:?}: {}", conn.remote_addr, e)
                    }
                }
            }
        }
        for remote_addr in &fed {
            if let Some(conn) = self.connections.get_mut( remote_addr) {
                if let Err(e) = conn.ws_sender.flush().await {
                    error!("failed to flush ws messages to {:?}: {}", conn.remote_addr, e);
                }
            }
        }
        Ok(())
    }

    /// send a ws message to `remote_addr`
    async fn send_ws_msg (&mut self, remote_addr: SocketAddr, m: String)->OdinServerResult<()> {
        let required = self.required_for( &m);
        let ws_msg = Message::text(m);
        if let Some(conn) = self.connections.get_mut( &remote_addr) {
            if !conn.is_authorized_for( required) { return Ok(()) }
            if let Err(e) = conn.ws_sender.send( ws_msg).await {
                error!("failed to send ws message to {:?}: {}", conn.remote_addr, e);
            }
        }
        Ok(())
    }

    /// called when receiving _Terminate_ message
    fn stop_server (&mut self)->OdinServerResult<()> {
        if let Some(heartbeat_timer) = &self.heartbeat_timer {
            heartbeat_timer.abort();
            self.heartbeat_timer = None;
        }

        if let Some(jh) = &self.server_task {
            for svc in self.services.iter_mut() {
                svc.service.terminate_service();
            }

            jh.abort();
            self.server_task = None;
            Ok(())
        } else {
            Err(op_failed("server task not running"))
        }
    }
}


/// content based (weak) entity tag for asset data
fn asset_etag (bytes: &[u8])->String {
    use std::hash::{DefaultHasher, Hasher};
    let mut hasher = DefaultHasher::new();
    hasher.write( bytes);
    format!("W/\"{:016x}-{}\"", hasher.finish(), bytes.len())
}

/* #region actor *********************************************************************************************/


#[derive(Debug,Clone)]
pub struct DataAvailable {
    pub sender_id: Arc<String>, // normally the actor id of the sender, hence Arc<String>
    pub data_type: &'static str, // normally a static type name obtained via std::any::type_name<T>()
}
impl DataAvailable {
    pub fn new<T>( sender_id: &Arc<String>)->Self {
        DataAvailable{ sender_id: sender_id.clone(), data_type: type_name::<T>() }
    }
}

#[derive(Debug,Clone)]
pub struct DispatchIncomingWsMsg {
    pub remote_addr: SocketAddr,
    pub ws_msg: String
}

/// send websocket msg to all connections
#[derive(Debug,Clone)]
pub struct BroadcastWsMsg {
    pub ws_msg: String
}

/// send websocket msg to all other connections than `except_addr`
#[derive(Debug,Clone)]
pub struct SendAllOthersWsMsg {
    pub except_addr: SocketAddr,
    pub ws_msg: String,
}

#[derive(Debug,Clone)]
pub struct SendGroupWsMsg {
    pub addr_group: Vec<SocketAddr>,
    pub ws_msg: String,
}

/// send a batch of websocket messages, each one to its own group of remote addresses. This is the N:M version of
/// [`SendGroupWsMsg`] for data that is distributed per connection (e.g. subscriptions), where each message is only
/// serialized once and groups can overlap. Sending a single batch message per update cycle (instead of one actor
/// message per data item) keeps the load on the server mailbox independent of the number of changed items.
/// Addresses of closed connections are ignored
#[derive(Debug,Clone,Default)]
pub struct SendWsMsgBatch {
    pub batch: Vec<(Vec<SocketAddr>,String)>, // (receivers, ws_msg) pairs
}

impl SendWsMsgBatch {
    pub fn new ()->Self { SendWsMsgBatch{ batch: Vec::new() } }
    pub fn push (&mut self, addr_group: Vec<SocketAddr>, ws_msg: String) { self.batch.push( (addr_group, ws_msg)) }
    pub fn is_empty (&self)->bool { self.batch.is_empty() }
    pub fn len (&self)->usize { self.batch.len() }
}

/// send websocket msg to `remote_addr``
#[derive(Debug,Clone)]
pub struct SendWsMsg {
    pub remote_addr: SocketAddr,
    pub ws_msg: String
}

/// open the default web browser on the SpaServer document URL
#[derive(Debug)]
pub struct Open {}

/// close all websocket connections of a session (e.g. after logout)
#[derive(Debug,Clone)]
pub struct CloseSessionConnections {
    pub session: Arc<str>, // the session id (see `ConnUser::session`)
}

define_actor_msg_set! { pub SpaServerMsg =
     AddWsConnection | DataAvailable | DispatchIncomingWsMsg | BroadcastWsMsg | SendAllOthersWsMsg | SendGroupWsMsg | SendWsMsgBatch | SendWsMsg | RemoveWsConnection | Open |
     CloseSessionConnections
}

impl_actor! { match actor_msg for Actor<SpaServer,SpaServerMsg> as
    _Start_ => cont! {
        let hself = self.hself.clone();
        if let Err(e) = self.start_server( hself).await {
            // without its server the application is useless - report and shut down the whole actor system
            error!("failed to start server: {e:?}");
            eprintln!("failed to start server '{}': {e}, terminating", self.name);
            if let Err(e) = self.request_termination( secs(1)).await {
                eprintln!("failed to request termination: {e}");
            }
        }
    }
    _Timer_ => cont!{ // (optional) heartbeat timer messages
        if actor_msg.id == HEARTBEAT_TIMER_ID {
            let hself = self.hself.clone();
            if let Err(e) = self.check_connections(hself).await {
                error!("failed to check connections {e:?}");
            }
        }
    }
    Open => cont! {
        self.open(); // open the default web browser on this url
    }
    AddWsConnection => cont! {
        let hself = self.hself.clone();
        if let Err(e) = self.add_connection( hself, actor_msg.remote_addr, actor_msg.ws, actor_msg.user).await {
            error!("failed to add connection to {:?}: {:?}", actor_msg.remote_addr, e);
        }
    }
    DataAvailable => cont! {
        let hself = self.hself.clone();
        if let Err(e) = self.data_available( hself, actor_msg.sender_id, actor_msg.data_type).await {
            error!("failed to notify data availability: {e:?}");
        }
    }
    DispatchIncomingWsMsg => cont! {
        let hself = self.hself.clone();
        if let Err(e) = self.dispatch_incoming_ws_msg( hself, actor_msg.remote_addr, actor_msg.ws_msg).await {
            error!("failed to dispatch incoming ws message: {e:?}");
        }
    }
    BroadcastWsMsg => cont! {
        if let Err(e) = self.broadcast_ws_msg( actor_msg.ws_msg).await {
            error!("failed to broadcast ws message: {e:?}");
        }
    }
    SendAllOthersWsMsg => cont! {
        if let Err(e) = self.send_all_others_ws_msg( actor_msg.except_addr, actor_msg.ws_msg).await {
            error!("failed to broadcast ws message: {e:?}");
        }
    }
    SendGroupWsMsg => cont! {
        if let Err(e) = self.send_group_ws_msg( actor_msg.addr_group, actor_msg.ws_msg).await {
            error!("failed to send ws message: {e:?}");
        }
    }
    SendWsMsgBatch => cont! {
        if let Err(e) = self.send_ws_msg_batch( actor_msg.batch).await {
            error!("failed to send ws message batch: {e:?}");
        }
    }
    SendWsMsg => cont! {
        if let Err(e) = self.send_ws_msg( actor_msg.remote_addr, actor_msg.ws_msg).await {
            error!("failed to send ws message: {e:?}");
        }
    }
    RemoveWsConnection => cont! {
        let hself = self.hself.clone();
        if let Err(e) = self.remove_connection( hself, actor_msg.remote_addr).await {
            error!("failed to remove connection to {:?}: {:?}", actor_msg.remote_addr, e);
        }
    }
    CloseSessionConnections => cont! {
        let hself = self.hself.clone();
        if let Err(e) = self.close_session_connections( hself, actor_msg.session).await {
            error!("failed to close session connections: {e:?}");
        }
    }
    _Terminate_ => stop! {
        self.stop_server();
    }
}

pub fn open (hserver: &ActorHandle<SpaServerMsg>) {
    hserver.try_send_msg( Open{});
}

/* #endregion actor */

/* #region single page app components ************************************************************************/

#[derive(Debug,PartialEq,Eq)]
pub enum HeaderItem {
    Css(String),
    Script(String),
    Module(String)
}

impl HeaderItem {
    fn append_html (&self, buf: &mut String) {
        match self {
            Self::Css(uri) => write!( buf, "<link rel=\"stylesheet\" type=\"text/css\" href=\"{uri}\"/>\n"),
            Self::Script(uri) => write!( buf, "<script src=\"{uri}\"></script>\n"),
            Self::Module(uri) => write!( buf, "<script type=\"module\" src=\"{uri}\"></script>\n")
        };
    }
}


/// accumulator for components of a single page application, including the parts that make up the document and the routes
/// to serve it (including referenced assets and proxied urls). This data structure is our internal model of
/// the SPA data
define_struct! { pub SpaComponents =
    pub name: String, // doc name of the server (in case SpaService impls need it)

    //--- static document components
    header_items: Vec<HeaderItem> = Vec::new(),
    body_frags: Vec<String>  = Vec::new(),  // HTML elements to add to the body

    //--- components that are used to create the Router

    // service specific routes
    routes: Vec<Box<dyn FnOnce(Router,SpaServerState)->Router + 'static>> = Vec::new(),

    // explicitly protected service routes: (key, default roles, route function)
    protected_routes: Vec<(String, Vec<String>, Box<dyn FnOnce(Router,SpaServerState)->Router + 'static>)> = Vec::new(),

    // the URIs we proxy. The key is the symbolic name for the proxied server, the value is the remote URI prefix to use
    proxies: HashMap<String,ProxySpec> = HashMap::new(), // symbolic-name -> ProxySpec

    // asset data to serve - the key is the crate name and the value is a crate-specific function to
    // get the asset data for a filename. Both crate and filename are extracted from the request URI.
    // Note the filename is symbolic - it is what the respective `load_asset(..)` function of the crate
    // uses for lookup
    assets: HashMap<&'static str, fn(&str)->std::result::Result<Bytes,OdinBuildError>> = HashMap::new()
}

/// struct to define how we create requests for proxied URIs
#[derive(Debug,Clone)]
struct ProxySpec {
    uri: String,                     // the target URI to get the data from
    copy_hdrs: Vec<String>,          // header keys to copy from the incoming request
    add_hdrs: Vec<(String,String)>,  // header key/value strings to add
    copy_query: bool,                // shall we copy the query string from the incoming request
    add_query: Option<String>        // query string to add
}

impl ProxySpec {

    fn create_request (&self, http_client: &ClientWithMiddleware, mth: &Method, rel_path: &str, query: &RawQuery, hdr_map: &HeaderMap) -> MwRequestBuilder {
        let uri = self.get_uri( rel_path, query);
        let request_builder =  http_client.request( mth.clone(), uri);

        self.add_headers( request_builder, hdr_map)
    }

    fn get_uri (&self, rel_path: &str, query: &RawQuery) -> String {
        let qs = if let Some(qs) = &query.0 { qs.as_str() } else { "" };
        let add_qs = if let Some(add_qs) = &self.add_query { add_qs.as_str() } else { "" };

        let mut len = self.uri.len() + rel_path.len() + 1 + qs.len() + 1 + add_qs.len() + 1; // just the upper bound
        let mut uri = String::with_capacity(len);
        uri.push_str( &self.uri);

        if rel_path.len() > 0 {
            if !(rel_path.starts_with('?') || rel_path.starts_with('/')) {
                uri.push('/');
            }
            uri.push_str( rel_path);
        }

        if self.copy_query {
            if qs.len() > 0 {
                uri.push('?');
                uri.push_str(qs)
            }
        }

        if add_qs.len() > 0 {
            if qs.len() == 0 { uri.push('?') } else { uri.push('&') }
            uri.push_str( add_qs)
        }

        uri
    }

    fn add_headers (&self, req_builder: MwRequestBuilder, hdr_map: &HeaderMap) -> MwRequestBuilder {
        let mut req_builder = req_builder;

        if !self.copy_hdrs.is_empty() {
            for (k,v) in hdr_map.iter() {
                let key = k.as_str();
                for s in &self.copy_hdrs {
                    if s.eq_ignore_ascii_case(key) {
                        req_builder = req_builder.header(k, v);
                        break;
                    }
                }
            }
        }

        for (k,v) in &self.add_hdrs {
            req_builder = req_builder.header(k, v);
        }

        req_builder
    }
}

impl SpaComponents {

    fn from_svcs (name: String, services: &Vec<SpaSvc>)->OdinServerResult<SpaComponents> {
        let mut comps = SpaComponents::new(name);
        comps.add_intrinsics();

        for svc in services {
            svc.add_components( &mut comps).map_err(|e| init_error(e))?;
        }
        Ok(comps)
    }

    pub fn from (name: String, svc_list: &SpaServiceList)->OdinServerResult<SpaComponents> {
        Self::from_svcs( name, &svc_list.services)
    }

    fn add_intrinsics (&mut self) {
        self.add_assets( self_crate!(), load_asset); // we always serve odin_server assets
        self.add_module( asset_uri!("main.js")); // we always load main.js
    }

    //--- the functions used to add SpaService components (normally by the `SpaService::add_components()` impl)

    pub fn add_header_item (&mut self, hitem: HeaderItem) {
        if !self.header_items.contains(&hitem) {
            self.header_items.push( hitem);
        }
    }
    pub fn add_css(&mut self, uri: impl ToString) { self.add_header_item( HeaderItem::Css(uri.to_string())) }
    pub fn add_script(&mut self, uri: impl ToString) { self.add_header_item( HeaderItem::Script(uri.to_string())) }
    pub fn add_module(&mut self, uri: impl ToString) { self.add_header_item( HeaderItem::Module(uri.to_string())) }

    pub fn add_body_fragment (&mut self, html: impl ToString) {
        self.body_frags.push( html.to_string())
    }

    pub fn add_route (&mut self, rf: impl FnOnce(Router,SpaServerState)->Router + 'static) {
        self.routes.push( Box::new(rf));
    }

    /// add routes that require an authenticated user with any of the given `default_roles` (any authenticated user
    /// if empty) when the server uses authentication. `key` identifies the routes in the `route_roles` map of the
    /// server's `AuthConfig`, which can override the default roles. The route function receives an empty router and
    /// should only add the routes that are protected. If the server does not use authentication this is the same as
    /// [`Self::add_route`]. Handlers of protected routes can obtain the user with `Extension<Arc<ConnUser>>`
    pub fn add_protected_route (&mut self, key: impl ToString, default_roles: &[&str], rf: impl FnOnce(Router,SpaServerState)->Router + 'static) {
        self.protected_routes.push( (key.to_string(), default_roles.iter().map( |r| r.to_string()).collect(), Box::new(rf)));
    }

    pub fn add_assets (&mut self, key: &'static str, load_asset_fn: LoadAssetFp) {
        self.assets.insert( key, load_asset_fn);
    }

    pub fn add_modified_proxy (&mut self,
        key: impl ToString,
        uri_base: impl ToString,
        copy_hdrs: Vec<String>,          // from incoming request
        add_hdrs: Vec<(String,String)>,  // to hdrs in incoming request
        copy_query: bool,                // from incoming request
        add_query: Vec<(String,String)>  // to query in incoming request
    ) {
        let mut uri = uri_base.to_string();

        if uri.ends_with('/') { // canonicalize so that we don't have to check on every use
            uri.pop();
        }

        // turn tuple vector into properly formatted query string once so that we don't have to do this for every request
        let add_query: Option<String> = if add_query.is_empty() {
            None
        } else {
            Some( mk_query_string(add_query.iter()) )
        };

        let proxy_spec = ProxySpec{uri,copy_hdrs,add_hdrs,copy_query,add_query};
        self.proxies.insert( key.to_string(), proxy_spec);
    }

    /// a proxy without header and/or query modification
    pub fn add_proxy (&mut self, key: impl ToString, uri_base: impl ToString) {
        self.add_modified_proxy( key, uri_base, empty_vec(), empty_vec(), true, empty_vec())
    }

    /// render HTML document. We could use a lib such as build_html but our documents are rather simple so there is no
    /// need for another intermediate doc model
    /// TODO - remove newlines in production
    pub fn to_html(&self, name: &str)->String {
        let mut buf = String::with_capacity(4096);

        write!( buf, "<!DOCTYPE html>\n");
        write!( buf, "<html>\n");
        write!( buf, "<head>\n");

        write!( buf, "<title>{name}</title>\n");
        write!( buf, "<base href=\"{}/\">\n", name);
        write!( buf, "<link rel=\"icon\" type=\"image/png\" sizes=\"32x32\" href=\"./asset/odin_server/odin-icon-32x32.png\">\n");

        for item in &self.header_items {
            item.append_html(&mut buf);
        }

        write!( buf, "</head>\n");
        write!( buf, "<body>\n");

        for frag in &self.body_frags {
            write!( buf, "{frag}\n");
        }

        self.post_init_js_modules(&mut buf, name);

        write!( buf, "</body>\n");
        write!( buf, "</html>\n");

        buf
    }

    /// render a document for authentication (`kind` is "login" or "enroll"). This only executes the theme and the
    /// `odin_server/auth.js` module (which uses `ui.js` and `ui_dialogs.js`). All other local assets of the application
    /// document are preloaded so that the application document loads faster after authentication. Proxied resources
    /// are not preloaded since they require authentication. `client_cfg` is passed to the `auth.<kind>()` function
    pub fn to_auth_html (&self, name: &str, kind: &str, client_cfg: &serde_json::Value)->String {
        let mut buf = String::with_capacity(4096);
        let is_local = |uri: &str| uri.starts_with("./asset/");

        write!( buf, "<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"utf-8\">\n");
        write!( buf, "<title>{name}</title>\n");
        write!( buf, "<base href=\"/{name}/\">\n"); // absolute since we are also served from /<name>/auth/enroll
        write!( buf, "<link rel=\"icon\" type=\"image/png\" sizes=\"32x32\" href=\"./asset/odin_server/odin-icon-32x32.png\">\n");

        for item in &self.header_items {
            match item {
                HeaderItem::Css(uri) if is_local(uri) => write!( buf, "<link rel=\"stylesheet\" type=\"text/css\" href=\"{uri}\"/>\n"),
                HeaderItem::Script(uri) if uri.ends_with("/ui_load_theme.js") => write!( buf, "<script src=\"{uri}\"></script>\n"),
                HeaderItem::Script(uri) if is_local(uri) => write!( buf, "<link rel=\"preload\" as=\"script\" href=\"{uri}\">\n"),
                HeaderItem::Module(uri) if is_local(uri) => write!( buf, "<link rel=\"modulepreload\" href=\"{uri}\">\n"),
                _ => Ok(())
            };
        }
        write!( buf, "</head>\n<body>\n");
        write!( buf, "<script type=\"module\">\n");
        write!( buf, "import * as auth from '/{name}/asset/odin_server/auth.js';\n");
        write!( buf, "auth.{kind}({});\n", client_cfg);
        write!( buf, "</script>\n</body>\n</html>\n");
        buf
    }

    fn post_init_js_modules (&self, buf: &mut String, name: &str) {
        let module_uris: Vec<&str> = self.header_items.iter()
            .filter_map( |e| if let HeaderItem::Module(uri) = e {Some(uri.as_str())} else {None})
            .collect();

        if !module_uris.is_empty() {
            let mut mod_names: Vec<&str> = Vec::with_capacity(module_uris.len());
            // TODO - make sure main and ws are postInitialized last ??? HOW ???

            write!( buf, "<script type=\"module\">\n");

            // note that Safari 18.6 has a bug that does not properly resolve the module imports (Promise.all fires prematurely)

            write!( buf, "const modulePromises=[");
            for i in 0..module_uris.len() {
                if i>0 { write!( buf, ",\n"); } else { write!( buf, "\n"); }
                let uri = module_uris[i];
                mod_names.push( get_file_basename( uri).unwrap());
                write!( buf, "  import('/{}{}')", name, &uri[1..]); // dynamic import needs full path in Safari
            }
            write!( buf, "\n];\n");

            let n = mod_names.len();
            write!( buf, "Promise.all(modulePromises).then( async ([");
            for i in 0..n {
                if i>0 { write!( buf, ","); }
                write!( buf, "{}", mod_names[i]);
            }
            write!( buf, "])=>{{\n");

            write!( buf, "await main.resolvePostInitPromises();\n");

            write!( buf, "console.log('post-initializing', modulePromises.length, 'modules...');\n");

            //for mod_name in &mod_names { write!( buf, "console.log('@@ mod ',{mod_name});\n"); }

            for mod_name in mod_names.iter() {
                write!( buf, "  if (typeof {mod_name}.postInitialize === 'function') {{ try {{ await {mod_name}.postInitialize(); }} catch (e) {{ console.error('error during postInitialize:', e);}} }}\n");
            }

            write!( buf, "console.log('post-initializing',  modulePromises.length, 'modules finished.');\n");
            write!( buf, "}}).catch( (e)=>{{ console.log('module load error:', e);}});\n");

            write!( buf, "</script>\n");
        }
    }
}

/* #endregion single page app components */
