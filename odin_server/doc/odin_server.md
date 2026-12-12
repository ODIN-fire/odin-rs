# odin_server

The `odin_server` system crate provides the infrastructure to create servers. The primary server type is the 
`SpaServer` which implements a [*Single Page Application*](https://en.wikipedia.org/wiki/Single-page_application) 
web server with composable `SpaService` ([*micro service*](https://en.wikipedia.org/wiki/Microservices)) stacks.
The crate it based on the [Axum](https://docs.rs/axum/latest/axum/) framework and hence seamlessly integrates with
the [Tokio](https://docs.rs/tokio/latest/tokio/index.html) async runtime that is also used for our actor system
implementation in the [odin_actor](../odin_actor/odin_actor.md) crate.

The general use case for our servers is to support soft-realtime updates of sensor and tracking data down to 1Hz
latency. To achieve this we push data updates over websockets to all connected clients and hence assume a limited
number of simultaneous users (< 1000). 

The primary constructs of `odin_server` are

- the `SpaServer` actor
- the `SpaService` trait

There is one `SpaServer` actor and an open number of `SpaService` trait implementations, hence the latter is the main
abstraction of `odin_server`. `SpaService` instances often act as display layers for a multitude of dynamic data types
such as tracked objects, weather info and satellite observations.  

A `SpaService` has two main purposes:

- provide the components that are served via http. 
  The main resource component of a `SpaService` is usually a Javascript module that contains the client-side code to communicate with the server and to display data received from it. Those *assets* make full use of the [odin_build](../odin_build/odin_build.md) crate, i.e.
  they can be inlined (for stand-alone servers) or looked up in a number of file system locations
- trigger the initial data download via websocket when a new client (browser) connects.

Dynamic data such as tracked objects normally comes from a separate *DataActor* that is associated with a `SpaService`. Although this is a role (not a type) it has a common message interface to `SpaServer`:

- announce availability of data
- provide a current data snapshot to be sent to new clients (connected browsers)
- provide data updates to be sent to all clients when the internal state changes

```
                     ┌────────────────────────┐                      
                     │      SpaServer         │                assets
                     │                        │      ┌─────────────┐ 
                     │  ┌──────────────────┐  │   ┌──┤  js-module  │ 
                     │  │  SpaServiceList  │  │   │  └─────────────┘ 
                     │  │                  │  │   │  ┌─────────────┐ 
┌───────────┐        │  │ ┏━━━━━━━━━━━━┓◄──┼──┼───┼──┤     ...     │ 
│ DataActor ├─┐ ◄────┼──┼─┃ SpaService ┃─┐ │  │   │  └─────────────┘ 
└─┬─────────┘ │      │  │ ┗━┯━━━━━━━━━━┛ │ │  │   │                  
  └─────┬─────┘      │  │   └────────────┘ │  │   │           proxies
        │            │  └──────────────────┘  │   └──── name | url   
        │            │                        │         ...  | ...   
        │            │      connections       │                      
        │  init      │  ┌──────────────────┐  │                      
        └───────────►│  │ip-addr  websocket│  │                      
           update    │  │  ...      ...    │  │                      
                     │  └──────────────────┘  │                      
                     │                        │                      
                     └────┬─────────────▲─────┘                      
                          │             │                            
                 - - - - -│- - - - - - -│- - - - - -                 
                   http://│             │wss://                      
                          ▼   clients   ▼                                                
```


The `SpaServer` actor encapsulates two pieces of information:

- the static `SpaServiceList` that contains an ordered sequence of `SpaService` trait objects for the web application.
  This list is provided as a `SpaServer` contstructor parameter (e.g. created in `main()`) but uses its own type since `SpaService` instances can depend on other SpaServices.
- the dynamic list of client connections (client IP address and associated websocket)

`SpaServer` has an internal and external message interface. The internal interface is used to update the connection list (which
is not shared with the `SpaServices`). The external interface includes two generic message types sent by *DataActors*:

- `SendWsMsg(ip_addr,data)` to send data snapshots to a new connection (address provided in the message)
- `BroadcastMsg(data)` to broadcast data updates to all current connections

We use [JSON](https://www.json.org/json-en.html) for all websocket communications.

`SpaServer`, `SpaService` and *DataActor* implementations do not need to know each other, they can reside in different crates and
even domains (system or application). This is mostly achieved through `SpaService` trait objects and 
[`odin_action` data actions](../odin_action/odin_action.md) which are set in the only code that needs to know the concrete types - the
actor system instantiation site (e.g. `main()`).

Each web application actor system is implemented as a single executable. In general, development of new web applications therefore
involves two steps:

1. creating *DataActor* and associated `SpaService` implementations for new data sources
2. writing code that instantiates the required actors and connects them through *data actions* 
   (see [odin_action](../odin_action/odin_action.md))


## Creating `SpaService` Implementations

As a `SpaService` has the two main functions of (1) initializing the server and then (2) initializing clients through their
websockets. We look at these steps in sequence.

### Initializing the Server

`SpaService` objects are `SpaServer` constructor arguments. They have to be created first but instead of passing them directly
into the `SpaServer` constructor we use a `SpaServiceList` accumulator to do so. The rationale is that `SpaServices` can depend
on each other, e.g. a track service depending on the framework provided websocket and virtual globe rendering services. 
`SpaServiceList` is used to make sure only one service of each type name is included. It is initialized like so:

```rust
SpaServiceList::new()
    .add( build_service!( GoesrService::new(...)) )
    ...
```

The `odin_server::build_service!(expr)` macro is just syntactic sugar that wraps the provided expr into a closure to defer the actual creation of the service until we know its typename has not been seen yet. The `SpaServiceList::add()` funtion then calls the `SpaService::add_dependencies(..)` implementation, which can recursively repeat the process:

```rust
    fn add_dependencies (&self, svc_list: SpaServiceList) -> SpaServiceList {
        svc_list
            .add( build_service!( UiService::new()))
            .add( build_service!( WsService::new()))
    }
```

While `SpaServiceList` is used to accumulate the required `SpaService` instances it is not used to store them in the `SpaServer`.
Instead, we extract these instances and wrap them as trait objects in an internal `SpaSvc` type that allows us to add some
service specific state.  Once a `SpaServer` actor receives a `_Start_` system message it begins to assemble the served document by traversing the stored `SpaService` trait objects.

There are two component types each `SpaService` can add:

- document fragments (HTML elements such as scripts)
- routes (HTML GET/POST handlers that respond to service specific asset requests)

Again, the `SpaServer` does not add such components directly to the generated HTML document and Axum handlers but accumulates them in a 
`SpaComponents` struct that can filter out redundant components (e.g. external script references). The `SpaComponets` type is
essentially our single page document model that includes:

- header items (CSS links, external script links, `odin_server` Javascript modules)
- body fragments (HTML elements)
- routes (the HTML URIs we serve)
- proxies (a map of symbolic external server names to their respective base URIs)
- assets (a map from symbolic asset filenames to `SpaService` crate specific `load_asset()` lookup functions)

`SpaComponents` includes methods to add each of those components from within `SpaService::add_components(..)` implementations like so:

```rust
    fn add_components (&self, spa: &mut SpaComponents) -> OdinServerResult<()>  {
        spa.add_assets( self_crate!(), load_asset);
        spa.add_module( asset_uri!("odin_sentinel_config.js"));
        spa.add_module( asset_uri!("odin_sentinel.js"));

        spa.add_route( |router, spa_server_state| {
            router.route( &format!("/{}/sentinel-image/*unmatched", spa_server_state.name.as_str()), get(Self::image_handler))
        });

        Ok(())
    }
```

`SpaService` implementor crates use the [odin_build](../odin_build/odin_build.md) crate to generate respective `load_asset(..)` functions
from their `lib.rs` modules like so:

```rust
use odin_build::define_load_asset;
...
define_load_asset!{}
...
```

Although our own `SpaService` specific Javascript modules are looked up/served through this `load_asset()` function we have to
add them explicitly through calling `add_asset(..)` since our document model supports post-initialization hooks that are automatically
called at the end of the BODY element and we have to ensure that all (possibly asynchronous) Javascript modules are initialized
at this point.

`SpaService` implementations only have to add the components they need. Once all services have added their components the `SpaServer`
calls the `SpaComponents::to_html(..)` function to generate the served document and generates required Axum 
[routers](https://docs.rs/axum/latest/axum/index.html#routing) with their respective 
[handler](https://docs.rs/axum/latest/axum/index.html#handlers) functions. 

```                                                                                         
                                               ┌──────────────┐                           
                                               │ OtherService │                   configs 
                                               └──────┬───────┘         ┌──────────────┐  
                  ┌──────────────┐                    │       ┌─────────┤my_service.ron│  
                  │SpaServiceList│                    │       │   init  └──────────────┘  
                  └──┬──▲────────┘                    │       │                           
                     │  │   ┌─────────────────────────┼───────▼──┐                 assets 
 _Start_             │  │   │ MyService : SpaService  │          │       ┌─────────────┐  
                     │  │   │                         ▼          │    ┌──┤my_service.js│  
    start()_server() │  └───┼─ add_dependencies(svc_list)        │    │  └─────────────┘  
                     ▼      │                                    │    │  ┌─────────────┐  
           build_router()  ◄┼─ add_components(spa_components)◄───┼────┼──┤     ...     │  
                     │      │                         │          │    │  └─────────────┘  
                     │      │  ...                    │          │    │                   
                     │      └─────────────────────────│──────────┘    │           proxies 
                     ▼                                ▼               └──── name | url    
               doc_handler()  ◄────────────────── document                  ...  | ...    
                                                                                          
               asset_handler()                                                            
                                                                                          
               proxy_handler()                                                            
                     │                                                                    
                     ▼                                                                    
                 http://                                                                  
```

At this point `SpaServer::start_server()` spawns the Axum `TcpListener` task and we are ready to serve client requests.


### Initializing and Updating Clients

Most application domain `SpaService` implementations involve dynamic data that needs to be pushed to connected browsers. That
data typically does not get generated by the `SpaService` itself but by some dedicated *DataActor* that is only concerned about
maintaining that data, not about distributing or rendering it. To make this available in a web server context we use
interaction between the respective `SpaService`, its *DataActor* and the `SpaServer`.

There are two types of interaction

- initialization of new clients
- update of all connected clients

Since we need to push data both work by sending JSON messages over the websocket associated with a client.

New connections are deteced by a request for the websocket URI that is handled by the framework provided `WsService` (which
is a dependency for all dynamic data services). Once the protocol upgrade (http -> ws) is accepted the `WsService` handler sends
an internal `AddConnection` message to the `SpaServer` which in response stores the new remote address and websocket in its 
connection list and then calls the `init_connection(..)` method of all its `SpaServices`. 

The `SpaService::init_connection(..)` implementations then send a message to their *DataActor* that contains a 
[`odin_action::DynDataRefAction`](odin_action/odin_action.md) object which captures both the handle of the `SpaServer` actor
and the ip address of the new connection. When the *DataActor* processes that message it executes the `DynDataRefAction`
passing in a reference to its internal data. The action body itself generates a JSON message from the data reference and 
sends it as a `SendWsMsg` message to the `SpaServer` actor, which then uses the remote ip address of the message to look up
the corresponding websocket in its connection list and then sends the JSON message payload over it.

```
                                   ┌────────────────────────────────────────────────┐
                                   │                  SpaServer                     │
                                   │                                                │
                                   │  ┌─────────────────────────────────────┐       │
                                   │  │ MyService : SpaService              │       │
┌─────────────────┐                │  │                                     │       │
│    DataActor    │                │  │  ...                                │       │
│                 │ DataAvailable  │  │                                     │       │
│ [init_action]  ─┼────────────────┼──┼► data_available(hself,has_conn,..)  │       │
│                 │                │  │                                     │       │
│ exec( action) ◄─┼────────────────┼──┼─ init_connection(hself,has_data,..)◄─────────────┐
│        │        │                │  │                                     ├────┐  │    │AddConnection
│        │        │                │  └─────────────────────────┬───────────┘    │  │    │
│        │        │   SendWsMsg    │                            │     WsService  ────────┘ 
│        └────────┼────────────────┼──► send_ws_msg()           └────────────────┘  │
│                 │                │                              ┌───────────┐     │
│ [update_action]─┼────────────────┼──► broadcast_ws_msg() ◄──────┤connections│     │
│                 │ BroadcastWsMsg │         │                    └───────────┘     │
└─────────────────┘                │         │                                      │
                                   └─────────┼──────────────────────────────────────┘
                                             │                                    
                                             │                                    
                                             ▼                                    
                                           wss://                                 
```

A typical `SpaService::init_connection(..)` implementation looks like this:

```rust
async fn init_connection (&mut self, hself: &ActorHandle<SpaServerMsg>, is_data_available: bool, conn: &mut SpaConnection) 
  -> OdinServerResult<()> {
        ...
        if is_data_available {
            let action = dyn_dataref_action!( hself.clone(): ActorHandle<SpaServerMsg>, remote_addr: SocketAddr => |data: &MyData| {
                let data = ws_msg!( JS_MOD_PATH, data).to_json()?;
                let remote_addr = remote_addr.clone();
                Ok( hself.try_send_msg( SendWsMsg{remote_addr,data})? )
            });
            self.h_data_actor.send_msg( ExecSnapshotAction(action)).await?;
        }
        Ok(())
    }
```

Since the `SpaService` needs to send a message to its *DataActor* this implies that a handle to the actor is stored in the
`SpaService`, usually from a `PreActorHandle` of the *DataActor* passed into the `SpaService` constructor.

Many *DataActors* have to obtain input from remote servers according to specific schedules hence there is a chance the first
clients are going to connect before the *DataActor* is ready. To avoid the overhead of creating, sending and executing superfluous
data actions and websocket messages we keep track of the `data_available` state of *DataActors* within the `SpaServer`. This works
by using a `init_action` field in the *DataActor* that has its actions executed once the data is initialized. The actor system
instantiation site (e.g. `main()`) then sets this action to send a `DataAvailable` message to the `SpaServer`, which passes it on
to matching `SpaServices` by calling their `data_available(..)` functions. Those functions can use the *DataActor* name and/or
the data type to determine if this is a relevant data source. If it is, and if the server already has connections, the `data_available()`
implementation sends a `DataRefAction` containing message to the *DataActor* just like in the `init_connection()` case above. The
`SpaServer` then stores the `data_available` status for that service, to be passed into subsequent `init_connection(..)` calls.

While the data availability tracking adds some overhead to both *DataActors* and `SpaService` implementations it is an effective
way to deal with the intrinsic race condition between connection requests and external data acquisition. In many cases the
implementations of `data_available()` and `init_connection()` share common code which should be factored out into separate functions.
There is a prominent exception to this symmetry rule. If the `SpaService` uses several *DataActors* and clients have to get a list of 
entities (e.g. satellites) they can expect data for then this list will be sent only - and un-conditionally - by `init_connection()` 
(e.g. see `odin_goesr::goesr_service::GoesrService` or `odin_orbital::hotspot_service::OrbitalHotspotService`).

This leaves us with data updates, which are always initiated by the *DataActor*. When its internal data model changes the *DataActor*
executes a `DataAction` that is stored in one of its fields which is set from the actor system instantiation site (`main()`) to an
action that creates a JSON message from the updated data and sends it as a `BroadcastWsMsg` message to the `SpaServer`. The
server then distributes the JSON message over the websockets of all of its current connections.

### Per-Connection Data Distribution

Broadcasting is the default since it is simple and efficient, but some services have to distribute data per connection,
e.g. if users explicitly subscribe to data items (see [`odin_lookout`](../odin_lookout/odin_lookout.md#subscriptions)).
The `SpaServer` supports the following targeted send messages:

| message            | receivers |
|--------------------|-----------|
| `SendWsMsg`        | one connection (`remote_addr`) |
| `SendAllOthersWsMsg` | all connections except one (e.g. the originator of a shared item) |
| `SendGroupWsMsg`   | one group of connections (`addr_group`) for one message |
| `SendWsMsgBatch`   | N:M - a batch of `(addr_group, ws_msg)` pairs, each message to its own group |

`SendWsMsgBatch` is meant for *DataActors* that produce a set of changed items per update cycle, each with its own
(overlapping) set of subscribers. Sending one `SendGroupWsMsg` per item would put one message per changed item into
the server mailbox for each cycle. With a batch the *DataActor* serializes each item only once and the mailbox load
does not depend on the number of changed items:

```rust
let mut batch = SendWsMsgBatch::new();
for item in changed_items {
    let receivers: Vec<SocketAddr> = subscribers_of( &item);
    if !receivers.is_empty() { batch.push( receivers, item_ws_msg( &item)); }
}
hserver.try_send_msg( batch)?;
```

The server feeds all messages of a batch to their connections (in batch order) and then flushes each connection once.
Role based filtering of outgoing messages (see [Authentication and Authorization](#authentication-and-authorization))
is applied per message, and addresses of connections that were closed in the meantime are ignored.

Who owns the subscription state is up to the application. In `odin_lookout` it is the *DataActor*, which needs it
anyway to decide what to retrieve, while the `SpaService` only forwards subscription requests and connection removals
(`SpaService::remove_connection(..)`) to it.

### Connection Liveness

Services that keep per-connection state rely on `SpaService::remove_connection(..)` calls to clean it up. This is
called when the websocket receiver stream of a connection ends, which happens immediately if the browser closes the
connection (e.g. the tab is closed). Connections can also drop silently though (network loss, sleeping laptops), in
which case the TCP connection might not time out for a long time.

If the server config has a `heartbeat_interval` the server therefore

- sends a protocol level websocket `Ping` with each heartbeat (in addition to the text `__ping__` message that clients
  use for latency measurement). Browsers answer pings automatically (RFC 6455), even for background tabs
- records the time of the last message received on each connection (including `Pong` frames) in `WsConnection::last_recv`
- closes connections that have not sent anything for 3 heartbeat intervals, or whose ping could not be sent within 5s
  (which also prevents stalled connections from blocking the server actor). Closing calls `remove_connection(..)` of all
  services


## Instantiating the Web Application Actor System

What ties all this together is the site where we create the `SpaServices`, *DataActors* and the `SpaServer` - usually the `main()`
function of the application binary.

The following code is an example from the [`odin_sentinel`](../odin_sentinel/odin_sentinel.md) crate. The `SentinelActor` takes
the *DataActor* role, The `SentinelService` is the associated `SpaService`.

We use a `PreActorHandle` for the `SentinelActor` (*DataActor*) since we need to pass it into the `SentinelService` 
(`SpaService`) constructor, which is required to create the `SpaServer`, which is then in turn used to initialize the init/update
action fields when instantiating the `SentinelActor` (see [actor communication](../odin_actor/actor_communication.md) in 
`odin_actor`).

```rust
use std::any::type_name;
use odin_build;
use odin_actor::prelude::*;
use odin_server::prelude::*;
use odin_sentinel::{SentinelStore,SentinelUpdate,WsConnector,SentinelActor,load_config, web::SentinelService};

run_actor_system!( actor_system => {

    let hsentinel = PreActorHandle::new( &actor_system, "updater");

    let hserver = spawn_actor!( actor_system, "server", SpaServer::new(
        odin_server::load_config("spa_server.ron")?,
        "sentinels",
        SpaServiceList::new()
            .add( build_service!( hsentinel.to_actor_handle() => SentinelService::new( hsentinel)))
    ))?;

    let _hsentinel = spawn_pre_actor!( actor_system, hsentinel, SentinelActor::new(
        WsConnector::new( load_config( "sentinel.ron")?), 
        dataref_action!( hserver.clone(): ActorHandle<SpaServerMsg> => |_store: &SentinelStore| {
            Ok( hserver.try_send_msg( DataAvailable{sender_id:"updater",data_type: type_name::<SentinelStore>()} )? )
        }),
        data_action!( hserver: ActorHandle<SpaServerMsg> => |update:SentinelUpdate| {
            let data = ws_msg!("odin_sentinel/odin_sentinel.js",update).to_json()?;
            Ok( hserver.try_send_msg( BroadcastWsMsg{data})? )
        }),
    ))?;
    
    Ok(())
});
```

## Server Configuration

The `SpaServer` (and other servers built with `odin_server::spawn_server_task(..)`) are configured with a
`ServerConfig`, which is normally loaded from a `spa_server.ron` file with `odin_server::load_config("spa_server.ron")`.
As with all [odin_build](../odin_build/odin_build.md) configs this file is either embedded into the executable or
looked up in the `configs/odin_server/` directory of the ODIN root dir (`$ODIN_ROOT`, the parent of the workspace,
`~/.odin`), with bin specific overrides in `configs/<bin-crate>/<bin-name>/odin_server/`. If there is no external
config the default `odin_server/configs/spa_server.ron` of the repository is used:

```rust,ignore
ServerConfig(
    sock_addr: "127.0.0.1:9009", // <host>:<port> with IP address, DNS or mDNS/bonjour name (e.g. "beast.local:9009")
    tls: None,
    heartbeat_interval: Some( Duration( secs: 60, nanos: 0) ),

    // optional user authentication/authorization (all resources are public without it)
    //auth: Some( AuthConfig(
    //    roles: ["viewer", "editor", "admin"],
    //    methods: [Passkey, Totp],
    //    session_ttl: "12h",
    //    service_roles: { "odin_sentinel::sentinel_service::SentinelService": ["editor","admin"] },
    //)),
)
```

`spawn_server_task(..)` loads the TLS config and binds the configured address(es) before spawning the server task and
returns an error if none of them can be bound (e.g. because the port is already used by another ODIN application). The
`SpaServer` reports this on the console and terminates the actor system, i.e. the application exits instead of running
without a server.

| field | description |
|-------|-------------|
| `sock_addr` | address the server listens on (see [Server Address](#server-address)) |
| `tls` | if set the server uses HTTPS: `Some( TlsConfig( cert_path: "..", key_path: ".."))` with paths to PEM encoded certificate and key files (paths can contain environment variables such as `$ODIN_ROOT`). Certificates have to match the host name used by clients, i.e. TLS servers should use a DNS name for `sock_addr` |
| `heartbeat_interval` | optional interval for periodic connection checks, which send `__ping__` messages to all websocket clients (keeping connections alive through proxies and detecting closed connections) and - if authentication is enabled - close connections with expired or revoked sessions and update user roles. `None` disables the checks |
| `auth` | optional user authentication/authorization (`AuthConfig`), see [Authentication and Authorization](#authentication-and-authorization). Fields include `methods`, `roles`, `rp_id` (passkey relying party, i.e. the DNS name clients use), `session_ttl`, `service_roles`, `route_roles`, `ws_msg_roles` and `allow_insecure` (authentication over plain HTTP on non-loopback addresses) - see [auth.md](auth.md) for the complete list |

Applications can modify the loaded config before passing it to the `SpaServer` constructor (e.g. `odin_live` sets the
enabled authentication methods based on build features).

### Server Address

The `sock_addr` of the `ServerConfig` (e.g. in `spa_server.ron`) is a `<host>:<port>` spec, with `<host>` being either
an IP address (`"127.0.0.1:9009"`, `"[::1]:9009"`, `"0.0.0.0:9009"` for all interfaces), a DNS name
(`"odin.example.com:443"`) or a local network (mDNS/bonjour) name such as `"beast.local:9009"`. Names are resolved
when the config is loaded (`odin_common::net::ServerAddr`). If a name resolves to several addresses - the bonjour name
of the local machine usually resolves to the loopback address and the addresses of all network interfaces - the server
listens on all of them (except of IPv6 link-local addresses), since clients can get any of them from their resolver.
Server URLs (e.g. as printed on startup) use the configured name, which is required for TLS certificates and passkeys.

Note that resolution of `.local` names on Linux requires an mDNS resolver (e.g. avahi with nss-mdns), and that DHCP
assigned addresses can change - names are only resolved when the server starts.

## Authentication and Authorization

Servers can optionally authenticate users (with passkeys, authenticator apps or passwords) and authorize access based on
configurable user roles. This is enabled by adding an `auth` section to the `ServerConfig` - without it all resources
are public and there is no overhead. If enabled, the application document and its websocket require an authenticated
session, proxied URLs require a session by default, and `SpaService` implementations can protect additional routes
(`SpaComponents::add_protected_route(..)`), incoming websocket messages (`SpaService::ws_msg_roles()`) and whole
services (`SpaService::service_roles()`), which are then neither initialized for nor send websocket messages to
connections of unauthorized users. Users are managed with the `auth_admin` tool.

Services that might be protected (by their own `service_roles()` or by the `service_roles` of the server config) have
to observe the following constraints:

- potentially protected data has to be sent as `WsMsg` with the service `mod_path` - free-form websocket messages can
  not be filtered
- sensitive data URLs have to be sent through the websocket (as `WsMsg`), since HTTP data routes are public by default
- JS modules, their configs and HTML fragments are public assets and must not contain sensitive data

Please refer to [Authentication and Authorization](auth.md) for details about concept, configuration and implementation.

## Client Interaction

Please refer to the [Server-Client Interaction](client.md) section for details of how to write
client (browser side) code that interacts with the `SpaServer` and `SpaService` instances. 

These clients are represented by Javascript modules (served as service specific [**assets**](../odin_build/odin_build.md)) that do
direct DOM manipulation and use JSON message sent over websockets to communicate with the server.

## Delta Edge Servers

Besides the `SpaServer` for user servers `odin_server` provides edge server types that make data products of
compute- or bandwidth-intensive importers available to downstream (user) servers. Common server infrastructure
(`ServerConfig`, `spawn_server_task()`, response utilities) is in `lib.rs`, the specific server types are in their
own modules.

The `delta_edge` module implements an edge server for *temporally sparse* data products such as satellite hotspots,
for which neither push mechanisms (websockets, SSE) nor naive polling of static URLs are a good fit. Data is organized
as **products** (e.g. `S2C-hotspots`) that consist of **partitions** (fixed units of observation time such as an
overpass). Each partition has a state (`pending`, `partial`, `complete` or `expired`) and a list of immutable
**chunk** files. Chunks are either deltas (items added since the previous chunk) or snapshots (replacing all previous
items of the partition, e.g. if items were reclassified or removed). Each change increments a product sequence
number (`seq`) that serves as the client cursor.

The following diagram shows how complete item sets sent by publishers are turned into delta and snapshot chunks of
a partition, and which chunks clients get depending on their cursor:

```
  publisher: UpdatePartition( <complete item set of partition> )

     {a,b}                     {a,b,c,d}                  {a,b',d}
     state: partial            state: partial             state: complete   (b changed, c removed)
       │                          │                          │
  ═════╪══════════════════════════╪══════════════════════════╪═════════════════════ DeltaEdgeStore
       ▼                          ▼                          ▼
  ┌─ product "S2C-hotspots" (seq: 4) ────────────────────────────────────────────────────────────┐
  │                                                                                              │
  │ partition "66111_20261129T153900"   start, end, state, progress, next_update, seq: 4         │
  │                                                                                              │
  │   ┌──────────────────┐       ┌──────────────────┐       ┌──────────────────┐                 │
  │   │ snapshot   seq 2 │       │ delta      seq 3 │       │ snapshot   seq 4 │                 │
  │   │ [a, b]           │──────▶│ [c, d]           │       │ [a, b', d]       │                 │
  │   └──────────────────┘       └──────────────────┘       └──────────────────┘                 │
  │   └──── superseded (files kept until pruned) ───┘       └──── current ─────┘                 │
  │                                                                                              │
  │ partition "66111_20261130T151200"   ...                                                      │
  │                                                                                              │
  └──────────────────────────────────────────────────────────────────────────────────────────────┘

  client cursor   before seq 4                 after seq 4
  ─────────────   ──────────────────────────   ──────────────────────────
  none (new)      snapshot 2 + delta 3         snapshot 4        (replace)
  since=2         delta 3           (append)   snapshot 4        (replace)
  since=3         304 Not Modified             snapshot 4        (replace)
```

Clients use a two stage protocol:

1. `GET /<name>/<product>/manifest?from=<date>&to=<date>&since=<seq>&epoch=<epoch>` returns a `Manifest` with
   the partitions that overlap the `[from,to]` interval and changed after the client cursor, including only their
   new chunk keys. If nothing changed the server responds with `304 Not Modified`. All responses have a `Retry-After`
   header (and manifest field) that is computed from the estimated next update of unfinished partitions and the
   estimated start of the next partition (`next_partition`), clamped to configured bounds. If the cursor is invalid
   (different store `epoch` or future `seq`) the manifest has `reset: true` and contains all data
2. `GET /<name>/<product>/data/<key>` serves the chunk files as static files with `Cache-Control: immutable`. Since
   chunks do not depend on clients they can be cached or mirrored

A typical protocol sequence (including a publisher) looks like this:

```
  DeltaEdgeClient                                      DeltaEdgeServer                        publisher
      │                                                       │                                   │
      │                                                       │ UpdatePartition{a,b} partial      │
      │                                                       │◀──────────────────────────────────┤
      │                                                       │ → snapshot chunk k2 (seq 2)       │
      │                                                       │                                   │
      │ GET /<name>/<product>/manifest?from=<date>            │                                   │
      ├──────────────────────────────────────────────────────▶│                                   │
      │◀──────────────────────────────────────────────────────┤                                   │
      │ 200 Manifest {epoch, seq: 2, partitions:              │                                   │
      │   [p1: partial, chunks: [k2]]}, Retry-After: 1800     │                                   │
      │ GET /<name>/<product>/data/k2                         │                                   │
      ├──────────────────────────────────────────────────────▶│                                   │
      │◀──────────────────────────────────────────────────────┤                                   │
      │ 200 [a,b]   (Cache-Control: immutable)                │                                   │
      │ cursor := (epoch, 2)                                  │                                   │
      ┆                                                       │                                   │
      ┆ ... wait Retry-After ...                              │                                   │
      ┆                                                       │                                   │
      │ GET manifest?since=2&epoch=<epoch>                    │                                   │
      ├──────────────────────────────────────────────────────▶│                                   │
      │◀──────────────────────────────────────────────────────┤                                   │
      │ 304 Not Modified, Retry-After: 1800                   │                                   │
      ┆                                                       │                                   │
      │                                                       │ UpdatePartition{a,b,c,d} complete │
      │                                                       │◀──────────────────────────────────┤
      │                                                       │ → delta chunk k3 [c,d] (seq 3)    │
      ┆                                                       │                                   │
      │ GET manifest?since=2&epoch=<epoch>                    │                                   │
      ├──────────────────────────────────────────────────────▶│                                   │
      │◀──────────────────────────────────────────────────────┤                                   │
      │ 200 Manifest {seq: 3, partitions:                     │                                   │
      │   [p1: complete, chunks: [k3]]}, Retry-After: 3600    │                                   │
      │ GET data/k3                                           │                                   │
      ├──────────────────────────────────────────────────────▶│                                   │
      │◀──────────────────────────────────────────────────────┤                                   │
      │ 200 [c,d]                                             │                                   │
      │ append to p1, cursor := (epoch, 3)                    │                                   │
      │                                                       │                                   │
      │ (edge store was re-created)                           │                                   │
      │ GET manifest?since=3&epoch=<old-epoch>                │                                   │
      ├──────────────────────────────────────────────────────▶│                                   │
      │◀──────────────────────────────────────────────────────┤                                   │
      │ 200 Manifest {reset: true, epoch: <new>, ..}          │                                   │
      │ drop all data, reload                                 │                                   │
```

Publishers don't have to compute deltas themselves - they send `UpdatePartition` messages with the *complete* current
item set of a partition (as pre-serialized `EdgeItem`s with partition-unique keys) to the `DeltaEdgeServer` actor.
The `DeltaEdgeStore` compares this set with the published items: new keys produce a delta chunk, changed or removed
items produce a snapshot. The store index (including item hashes) is persisted in `<dir>/<product>/index.json`, i.e.
server restarts do not invalidate client cursors. Partitions older than the configured `max_age` are pruned.

The `DeltaEdgeClient` implements the client side for a single product. It keeps the cursor, retrieves new chunks and
returns per-partition updates (`replace` flag and items). The cursor is only advanced if all chunks of a manifest could
be retrieved.

There is no long-poll support since common intermediaries (proxies, load balancers) limit idle requests to about a
minute, which does not help for products with update intervals in the tens of minutes. Low latency products should use
a push based edge server instead.
