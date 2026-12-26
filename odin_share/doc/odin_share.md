# odin_share

The `odin_share` system crate provides a persistent store for *shared items* - typed values that are identified by
path-like keys - and the `ShareService` micro service that makes this store available to the users of an ODIN server.
Shared items are used both to share data between components (actors, micro services and their JS modules) and to share
interactively created data such as areas of interest, view positions or incident geometries between users.

## Data Model

A shared item consists of

- a **key**: a path-like string with non-empty, `/` separated elements (e.g. `incident/czu/origin`). Keys must not
  contain glob meta characters (`*?[]{}`)
- a **type** name: one of the built-in types `GeoPoint`, `GeoPoint3`, `GeoLine`, `GeoLineString`, `GeoRect`,
  `GeoPolygon`, `GeoCircle`, `GeoEllipse`, `String`, `I64`, `F64`, `Bool` and `Json` - or a client defined type name
  (values of unknown types only have to be valid JSON)
- the **data** (stored as JSON, using the serialization format of the respective `odin_common::geo` types)
- an optional **comment** and **owner** (the authenticated user that created the item)
- **created** and **modified** times (epoch milliseconds)

The built-in type names match the client side data model of [`main.js`](../odin_server/client.md). For geographic values
the store also keeps the lon/lat bounding box so that queries can be constrained to an area.

Items are selected through **key patterns**, which use SQLite `GLOB` semantics (case sensitive, `*` matches any sequence
including `/`, `?` any single character, `[..]` character classes) extended by

- `**` - like `*`, but `**/` and `/**` also match zero path elements (e.g. `**/view/**` matches `view/a` and `incident/czu/view/b`)
- `{a,b,..}` - alternatives

A `Query` combines a key pattern with optional type names, a geographic bounding box the item bounds have to intersect,
a minimum modification time and a result limit.

## `SharedStore`

The store is a [SQLite](https://sqlite.org/) database that is accessed through `tokio_rusqlite`, i.e. all operations are
`async` and do not block the caller. `SharedStore` is a cheap-to-clone handle that can be passed to any number of actors
and micro services - there is no store actor:

```rust
use odin_share::prelude::*;
use odin_common::geo::GeoRect;
...
let store = SharedStore::open( &odin_share::load_config( "shared_store.ron")?).await?;

store.set( "incident/czu/rect", &GeoRect::from_wsen_degrees( -122.3, 37.0, -122.0, 37.3), ItemMeta::comment("CZU")).await?;
let rect: Option<GeoRect> = store.get_value( "incident/czu/rect").await?;
let rects: Vec<SharedItem<GeoRect>> = store.query( &Query::key("incident/**").of_type::<GeoRect>()).await?;
let n = store.remove_matching( &Query::key("tmp/**")).await?;
```

Apart from the typed accessors (`get`, `get_value`, `set`, `create`, `query` for types implementing the `ShareValue`
trait) there are untyped JSON variants (`get_raw`, `set_raw`, `query_raw`), `children(prefix)` to navigate the key
hierarchy, `count`, `remove` and JSON `import_json` / `export_json`. Other crates can register their own value types
with `odin_share::value::register_value_type::<T>()`.

Clients that need to know about store changes call `store.subscribe()` to obtain a `tokio::sync::broadcast::Receiver<Change>`.
Changes are recorded by database triggers, i.e. they also include modifications by other processes using the same
database file (e.g. the `share_db` tool), which are picked up within the configured `change_poll_interval`.

The store is configured with `odin_share/shared_store.ron`:

```rust
SharedStoreConfig(
    db: "shared_items.db",             // relative paths are resolved against the odin_share data dir
    import: Some("shared_items.json"), // only imported when the db is created
    change_poll_interval: "2s",
    max_change_age: "24h",
    change_queue: 1024,
)
```

The `import` file has the format `{ <key>: { type, data, comment?, owner? }, .. }`, which is also the format of the
`shared_items.json` files used by previous `odin_share` versions, i.e. existing data is migrated automatically when the
database is created.

The `share_db` tool can be used to inspect and maintain shared item databases from the command line
(`share_db list|query|children|get|export|import|remove`).

## `ShareService`

`ShareService` is the [`SpaService`](../odin_server/odin_server.md) that makes a `SharedStore` available to browser
clients. It is created with a store handle:

```rust
use odin_actor::prelude::*;
use odin_server::prelude::*;
use odin_share::prelude::*;

run_actor_system!( actor_system => {
    let shared_store = SharedStore::open( &odin_share::load_config( "shared_store.ron")?).await?;
    ...
    let hserver = spawn_actor!( actor_system, "server", SpaServer::new(
        odin_server::load_config("spa_server.ron")?,
        "main",
        SpaServiceList::new()
            ...
            .add( build_service!( let shared_store = shared_store.clone() => ShareService::new( shared_store)))
    ))?;
    Ok(())
});
```

The service adds three JS modules:

- `odin_share_store.js` registers the server store as the share backend of the [`main.js`](../odin_server/client.md)
  item API (`queryShared`, `watchShared`, `putSharedItem` etc.), i.e. other JS modules don't need to import anything
  from `odin_share`. Without a `ShareService` the same API only supports local (document internal) items
- `odin_share.js` is the UI with a "Shared Data" window (a tree of the items matching a key filter, item editing, rendering
  of geographic items on the globe and storing/loading of local items in browser storage) and a "Messages" window for roles
- `odin_share_config.js` configures the rendering of the UI

`ShareService::with_ui(false)` omits the UI modules and the `CesiumService` dependency they require (e.g. for
applications that only use the shared item API). The `share_store_server` example shows both variants (`--ui`).

Item requests from clients are processed in order of arrival. Clients that watch items get change notifications for
all modifications of the store - regardless of whether they were made by other clients or by server side code.
Items can only be modified or removed by their owner (if they have one). Access to the websocket messages of the
service (e.g. `setShared` or `removeShared`) can be restricted with the [authorization](../odin_server/auth.md)
configuration (module path `odin_share::share_service::ShareService`).

## Roles and Synchronized Operations

In addition to sharing data values `ShareService` also supports synchronizing operations between users. It is important 
to note this is not unidirectional like screen sharing in video conferencing but allows to perform certain actions such as
view selection remotely. Although such actions are confined to the browser sandbox this is of course security relevant and hence
only takes place if the user explicitly allows it and specifies from whom such shared commands are accepted. This is based
on the *role* concept - if not already taken a user can identify/register for a role and then - separately - choose to 
publish under that role. Other users will automatically see new roles (with their publishing status) and then - through
opt-in - subscribe to certain roles, at which point they will receive published messages from that role. A user can
register for multiple roles.

Roles carry two types of items: text messages and commands (such as view changes). Since commands have a direct effect on
the receiving user's display they require a second, explicit opt-in on both ends. The role lists of the `odin_share` UI
therefore have separate "cmd" checkboxes: an own role only sends commands if it is publishing *and* its "cmd" box is
checked, commands from an external role are only executed if the user is subscribed *and* has checked its "cmd" box.
Checking "cmd" implies publishing/subscribing, un-checking "pub"/"sub" also clears "cmd". Command opt-ins are never
enabled by default or by "sub all".

Messages consist of a single line header that is shown in the message list, and optional multi-line content (marked
with '≡' in the list). The "msg content" panel of the messages window serves both purposes: if a message is selected it
shows its content (read-only), otherwise it is used to enter content for the next message to send. Clearing the message
selection ("∅") restores the content that was entered before a message was selected. New messages are only selected
automatically if the user is not composing a message.

It is up to the JS modules of respective `SpaServices` which sync commands they support, both incoming through 

```javascript
import * as main from "../odin_server/main.js";
...
main.addSyncHandler( handleSyncMessage);
...
function handleSyncMessage (msg) {
    if (msg.updateCamera) {...} // example: reaction to remote view changes (if subscribed)
    ...
}
```

or outgoing through 
```javascript
   ... 
   main.publishCmd( { updateCamera: {lon, lat, alt} });  // example: execute view change remotely (if publishing)
   ...
```

Sync commands are published through `main.publishCmd(cmd)`, which forwards to the command publisher that `odin_share.js`
registers with `main.setCmdPublisher(..)` (`publishCmd` is a no-op if there is none). The role state itself is kept in
`odin_share.js`, which provides the role UI and implements

- `requestRole (role)` - try to obtain a role (will fail if already registered on the server)
- `releaseRole (role)` - the converse (will fail if this is not an own role)
- `publishRole (role, isPublishing)` - start/stop publishing under specified role
- `subscribeToExtRole (role, isSubscribed)` - start/end subscription to an external role
- `setRoleCmdEnabled (role, isCmdEnabled)` - enable/disable sending (own role) or accepting (external role) commands
- `publishCmd (cmd)` - send command to other users if there is a publishing own role with enabled commands and at least
  one remote subscriber (which only executes it if it has enabled commands for this role)
- `publishMsg (role, msg, content)` - send a text message (with optional multi-line content) to subscribers of an own role

General JS modules only use `main.publishCmd(..)` and `main.addSyncHandler(..)`.

Messages published under a role are logged by the server into daily text files `messages__YYYY-MM-DD.txt` in the
`logs/` sub-directory of the `odin_share` data dir (`ShareService::with_message_log(None)` turns this off).
