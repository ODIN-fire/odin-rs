# odin_lookout

`odin_lookout` imports and displays fire lookout cameras. It is a generalization of (and eventually the replacement for)
[`odin_alertca`](../odin_alertca/odin_alertca.md) and differs from it in four main design decisions:

1. **multi-provider, multi-type cameras** - cameras come from data source specific *connectors* (initially
   [ALERTWest](https://www.alertwest.org/), which includes the AlertCalifornia PTZ cameras) and can be PTZ, static or
   mobile (airborne, ground) cameras
2. **on-demand, explicit user subscriptions with automatic cleanup** - instead of a fixed list of cameras that is
   broadcast to all users, each user (connection) subscribes to the cameras it wants to see, in addition to an optional
   configured list of pre-subscribed cameras
3. **N:M websocket message distribution** - per-camera updates are sent to their (overlapping) subscriber sets
   through a single `SendWsMsgBatch` server message per update cycle
4. **on-demand, bounded viewshed computation** - viewsheds (which are required to judge computed viewpoint locations)
   are computed when users ask for them, which also works for cameras that move

## Data Model

Each camera has a globally unique key `<source>/<id>` (e.g. `alert_west/2154`), with `source` referring to the
connector that provides the camera and `id` being unique within that source. The `CameraKind` is one of

| kind       | description                                              | examples                                    |
|------------|----------------------------------------------------------|---------------------------------------------|
| `Ptz`      | fixed location, pan-tilt-zoom (direction and FOV change) | ALERTWest/AlertCalifornia fire cameras      |
| `Static`   | fixed location and direction                             | DOT road cameras, FAA airport weather cams  |
| `Airborne` | mobile (position is part of the time dependent state)    | drones, aircraft                            |
| `Ground`   | mobile                                                   | vehicle cameras                             |

There are two representations of cameras:

- `CameraInfo` - the compact catalog entry (key, kind, name, provider, location, online status, last direction) of
  *available* cameras. The catalog of all sources can contain many thousands of cameras (ALERTWest alone has
  ~13,500), which are only sent to clients on request, filtered by area
- `Camera` - the full time dependent state of an *active* (subscribed) camera, including direction, tilt, zoom, the
  current horizontal field of view and the retrieved image. The `CameraStore` keeps the last `max_history` states of
  each active camera. Mobile camera states include the position

## Connectors

Connectors implement the `CameraConnector` trait, are created from the `sources` list of the `LookoutConfig` and run
their own retrieval tasks. They report to the `LookoutActor` with `SourceUpdate` messages that contain the
(optional) updated catalog of the source and the new states of active cameras for which an image was retrieved. The
actor tells connectors which cameras are active through a `tokio::sync::watch` channel per source, i.e. connectors
only download images for cameras somebody is interested in, and they react immediately to new subscriptions (not
only at the next poll).

New sources (e.g. drone feeds) are added by implementing a connector and adding a `SourceConfig` variant - the actor,
service and client do not need to change.

### ALERTWest

ALERTWest provides two public REST endpoints (both are gzipped by the CDN):

| endpoint                                                      | size (gzip) | content |
|---------------------------------------------------------------|-------------|---------|
| `api.cdn.prod.alertwest.com/api/firecams/v0/cameras`          | ~170kB      | ~1950 PTZ cameras with pan/tilt/zoom of the latest image and its URL, but no field of view |
| `api.cdn.prod.alertwest.com/api/getCameraDataByLoc`           | ~700kB      | ~13,500 PTZ and static cameras with location, provider, offline flag, latest image filename and current (zoom dependent) field of view |

The connector polls the small endpoint every `update_interval` (30s) and the large one every `catalog_interval`
(10min), or every `static_update_interval` (2min) while static cameras are active (their images are only listed in
the large endpoint). Static camera image URLs are constructed as `<image_url>/<id>/<yyyy>/<mm>/<dd>/<img>` with the
date taken from the epoch seconds in the image filename.

Since the small endpoint does not contain the field of view we compute it from the zoom value. For each camera type
the magnification `tan(fov_max/2) / tan(fov/2)` is close to linear in zoom, i.e. we fit

    fov(zoom) = 2·atan( tan(fov_max/2) / (1 + k·(zoom-1)) )

per camera type from the zoomed cameras of the catalog (e.g. type 6: `fov_max` 65.33°, `k` 0.0044 from ~350 samples,
max error 2.4%).

The zoom values of both endpoints are raw device values (e.g. 1..9999 for Axis cameras), not zoom factors. The
`zoom` of `odin_lookout` cameras is therefore the magnification `1 + k·(zoom-1)` from the calibrated model (e.g.
raw 1154 → 6.1x), which is comparable between camera types and providers. Cameras of uncalibrated types have no
`zoom`. Computing FOVs from raw zoom values also means we don't need OCR of image overlays (as in `odin_alertca`) since the endpoint reports
pan/tilt/zoom at the image time.

Note that ALERTWest camera ids differ from AlertCalifornia ids (e.g. `mtchual-cam01` is `2154`). The example
`configs/lookout.ron` contains the same SF Bay Area cameras as `odin_alertca/configs/sf_bay_area.ron`.

## Subscriptions

Subscriptions are per connection. Each user explicitly subscribes to cameras, either from the "available cameras"
list or by selecting cameras on the globe. Subscriptions are persisted in the browser (`localStorage`) and re-sent
when the client gets a new connection (`init` message). Cameras configured in the `cameras` list of the
`LookoutConfig` are *pre-subscribed*: they are always retrieved (so that they have history) and subscribed for every
new connection. Users can unsubscribe them for their own session.

```
   browser                 LookoutService (in SpaServer)      LookoutActor                       connector
      │ subscribe {keys}  ──►  Subscribe{addr,keys}       ──►  subscribers[key] += addr
      │                                                        conn_subs[addr] += key
      │                                                        active set changed?          ──►  watch: active ids
      │ ◄── subscribed {cameras with history}  (SendWsMsgBatch)                                   download images
      │                                                                                           of active cameras
      │ ◄── update {camera}  ◄── SendWsMsgBatch [(subscribers(c1),msg1),(subscribers(c2),msg2)..] ◄── SourceUpdate
      ╳ (tab closed / connection dropped)
                               remove_connection(addr)    ──►  RemoveConnection(addr): unsubscribe all keys of addr
                                                               cameras without subscribers become inactive
```

We considered a simpler model with a global `subscribed` flag per camera that is set by any user and broadcast to
all. That would only marginally simplify the store but it can't tell which user still needs which camera, i.e. we
would have to keep retrieving all cameras ever subscribed for as long as there is a single connection. Per-connection
subscriber sets let us start image retrieval with the first subscriber and stop it after the last one is gone.

This depends on reliably detecting dropped connections. The `SpaServer` calls `SpaService::remove_connection(..)`
when a websocket is closed (e.g. browser tab closed) and - since `odin_server` now tracks the last receive time of each
connection and sends protocol level pings (answered automatically by browsers) with its heartbeat - also for
connections that silently dropped (network loss, sleeping laptops) after `3 × heartbeat_interval`. See
[Connection Liveness](../odin_server/odin_server.md#connection-liveness).

The subscription state is owned by the `LookoutActor`, not by the `LookoutService`. The actor needs it anyway to
determine the active cameras, so keeping it in one place avoids duplicated state - the service is a stateless
forwarder of client requests. Subscriptions are bounded by `max_subscriptions` per connection since they trigger
downloads (servers with authentication can additionally restrict the `subscribe` message to roles via `ws_msg_roles`
of the `AuthConfig`).

## N:M Message Distribution (`SendWsMsgBatch`)

With per-connection subscriptions each camera update has its own set of receivers, and those sets overlap. This is
the first ODIN service with per-connection data distribution (all others broadcast). Sending one `SendGroupWsMsg`
per changed camera would put one actor message per camera into the server mailbox for each update cycle. Instead
the actor produces a single `WsBatch` (`Vec<(Vec<SocketAddr>,String)>`) per processed message - one entry per changed
camera with the camera JSON serialized only once - which is sent as one
[`SendWsMsgBatch`](../odin_server/odin_server.md#per-connection-data-distribution) message to the `SpaServer`.

The actor is not directly coupled to the server. It gets a `DataAction<WsBatch>` (`send_action`) injected at
construction (`server_send_action(hserver)` in normal applications), which is used for all client messages (updates,
subscription replies, catalog query results and changes, viewshed status, errors).

## Available Cameras (Catalog)

Clients don't get the camera catalog on connection but on demand, when the "available cameras" panel is enabled and
an area is set (interactively, from the current view, from text input or from shared `GeoRect` items with `bbox` in
their path). The `queryCameras {bbox, watch}` request returns all cameras in the area (up to `max_catalog_items`, the
ones closest to the area center), and with `watch` set the client subsequently gets `catalogChanges` messages with
added, changed (moved, online status, name) and removed cameras within its area. This is what supports mobile cameras
that come and go.

The client filters the result by name/key glob pattern, camera type and online status. Catalog cameras are only shown
on the globe (as unrotated `<kind>-avail.png` symbols that can be selected) while the panel is enabled - only
subscribed cameras are always shown (as `<kind>-sym.png` symbols rotated to the view direction).

Symbols are replaced by points above a per-kind distance, and fixed cameras (mostly traffic and airport cameras)
are not shown at all above 80km camera height. Images and `DistanceDisplayCondition`s are configured per camera kind
in the `kinds` entry of `odin_lookout_config.js`.

## Viewsheds

Viewsheds are required to judge locations computed from image viewpoints (e.g. if the terrain intersection of a view
ray could be hidden behind a ridge). Pre-computing them for all cameras does not scale: on a 16-core M4 Max the
computation for a 40km radius on a 30m grid (from the 10m 3DEP DEM) takes:

| | time | peak memory |
|---|---|---|
| cold (DEM area extraction) | 4.4-5.2s | 3.2-3.9GB |
| warm (cached DEM area)     | 0.2-0.6s | 90-145MB  |

For all ~13,500 ALERTWest cameras this would be ~19 CPU hours and ~1.3GB of results, mostly for road and airport
cameras with fixed views where a 360° viewshed is of little value - and it would not help mobile cameras at all.

`odin_lookout` therefore computes viewsheds on demand:

- the first time a user checks the "vsh" box of a subscribed camera the client sends `requestViewshed {key}`, and gets
  `viewshed {key, status, url}` messages (`computing`, `available` or `unavailable` with reason). The viewshed is
  loaded from `url` (served as `lookout-vsh/<source>/<file>.geojson`). Unchecking sends `releaseViewshed`
- interest is tracked per connection (like subscriptions) and cleaned up when connections are removed
- computations run in blocking tasks outside of the actor, bounded by `viewshed.max_jobs` (default 1 since cold DEM
  extractions are memory intensive). The DEM can be a local VRT or a remote `serve_dem` (`dem` in `LookoutConfig`)
- results of fixed cameras are stored in `$ODIN_ROOT/data/odin_lookout/vsh/<source>/` with position and height in
  the file name, i.e. over time this builds a static dataset of only the cameras that are actually used, and
  re-computation only happens if a camera moves or its configured height changes
- mobile camera viewsheds are re-computed while there is interest, if the camera moved more than `move_threshold`
  (250m) or changed its height by more than 10%, and the last computation is at least `min_interval` (60s) old.
  Results are transient (cache dir) and URLs contain a timestamp so that clients know when to reload
- DEM areas are anchored at a `max_dist/2` grid in UTM coordinates, each one covering `max_dist` from all positions
  within its cell. This makes DEM areas reusable by nearby cameras and by mobile cameras that move within a cell, i.e.
  most mobile re-computations take the warm path

Cameras outside of the DEM coverage (e.g. Hawaii with a CONUS DEM) get an `unavailable` status.

## Viewpoint Tracking

Image windows support viewpoint tracking as in `odin_alertca`: the tracked image position is turned into a bearing
line from the camera and - for cameras that report their tilt - a terrain intersection range for
`pitch ± pitchUncertainty`, computed on the server (`lookout-rays`, requires `dem`) or in the browser (Cesium terrain).
Fixed cameras use their configured `height_above_ground` above the DEM terrain as ray origin, mobile cameras their
reported altitude.

## Server Load Bounds

`odin_lookout` is the first ODIN service where server-side work is driven by individual users. Other services
retrieve and process a fixed, configured set of data no matter how many clients are connected, so their cost does
not depend on clients. Here every subscription can start image downloads and every viewshed request can start an
expensive computation. The general strategy is therefore:

1. **No work without explicit interest.** Nothing is retrieved or computed for a camera unless a connection
   subscribed to it (or it is pre-subscribed in the config). Interest is tracked per connection and released when the
   connection goes away, including silently dropped ones (connection liveness). This makes server load a function of
   current users rather than of the catalog size.
2. **Shared work.** Work is done per camera, not per subscriber. An image is downloaded once per change no matter how
   many connections subscribed the camera, and an update is serialized once and distributed with `SendWsMsgBatch`.
   A viewshed is computed once and its result is shared by all interested connections.
3. **Bounded fan-in per connection.** Each limit is a config value:
   - `max_subscriptions` (default 50) per connection;
   - `max_catalog_items` (default 5000) per catalog query, keeping the cameras closest to the area center;
   - viewsheds only for cameras the requesting connection has subscribed.
4. **Bounded concurrency.** Expensive operations run outside the actor, with a fixed number of concurrent jobs.
   Additional requests queue up instead of adding load:
   - `viewshed.max_jobs` (default 1), via a semaphore. Cold viewsheds can take several GB of memory;
   - `max_jobs` per connector (ALERTWest default 4) for concurrent image downloads.
5. **Bounded job size.** Each viewshed is limited by `viewshed.max_dist` (default 40km) and `viewshed.res`, which caps
   DEM area size, compute time and memory per job.
6. **Rate limits for re-computation.** A request that matches the current result (same observer position and height)
   does not start a new job. A request for a camera that is already being computed joins that computation. Mobile camera
   viewsheds are only re-computed after the camera moved `move_threshold` (or changed height by more than 10%), and at
   most once every `min_interval`. Movement during a computation is coalesced into one pending re-computation.
7. **Persistence of fixed results.** Viewsheds of fixed cameras are stored and never re-computed unless the camera
   position or configured height changes. Repeated requests over time cost nothing.
8. **Fixed retrieval cadence.** Connectors poll their sources at configured intervals:
   - `update_interval` for PTZ states;
   - `static_update_interval` for static images;
   - `catalog_interval` for the catalog.

   These intervals do not depend on the number of users. Client requests only change *which* cameras are retrieved,
   not how often.
9. **Client-side display bounds.** The browser limits the catalog cameras it lists (`catalog.maxListed`) and shows
   on the globe (`catalog.maxShown`).

Remaining exposure:

- The number of connections is not bounded by `odin_lookout`. Use the `odin_server` authentication (`ws_msg_roles`
  for `subscribe`/`requestViewshed`) on public servers.
- The worst case for concurrent subscriptions is therefore `connections × max_subscriptions`. In practice users share
  cameras in their area of interest, which reduces this considerably.
- Queued viewshed jobs are not cancelled when all interest is released before they start. For fixed cameras the
  result is still stored, so the work is not lost. A mobile camera that is no longer of interest still gets one
  (bounded) computation.
- `lookout-rays` (viewpoint terrain intersections) is not rate limited. These are a few ray queries per mouse rest
  (`viewTrack.delay`), which is cheap compared to viewsheds.

## Client Messages

| direction | type             | payload |
|-----------|------------------|---------|
| client    | `subscribe`      | `{keys: [..]}` |
| client    | `unsubscribe`    | `{keys: [..]}` |
| client    | `queryCameras`   | `{bbox: {west,south,east,north}, watch: bool}` |
| client    | `unwatchCameras` | `{}` |
| client    | `requestViewshed`| `{key}` |
| client    | `releaseViewshed`| `{key}` |
| server    | `init`           | `{date, maxSubscriptions, hasDem}` - sent for each new connection |
| server    | `subscribed`     | `{date, cameras: [camera with data history]}` |
| server    | `update`         | `{date, changes: [camera with new state]}` |
| server    | `cameras`        | `{date, bbox, total, cameras: [catalog info]}` |
| server    | `catalogChanges` | `{date, added: [..], changed: [..], removed: [keys]}` |
| server    | `viewshed`       | `{key, status, url?, reason?, date?}` |
| server    | `error`          | `{msg}` |

## Configuration

See `configs/lookout.ron` for a documented example. The main fields of `LookoutConfig` are

- `sources` - the connectors to use (e.g. `AlertWest( AlertWestConfig(..))`)
- `cameras` - pre-subscribed cameras, either plain keys (`"<source>/<id>"` or `"<id>"` for the `default_source`)
  or `(key: "..", height_above_ground: <m>, tilt_offset: <deg>)` structs with local camera attributes
- `camera_attrs` - local attributes for cameras that are not pre-subscribed
- `max_history`, `max_subscriptions`, `max_catalog_items` - resource bounds
- `dem` - DEM for server side viewpoint tracking and viewsheds
- `viewshed` - viewshed computation parameters (`max_dist`, `res`, `max_jobs`, `move_threshold`, `min_interval`..)

## Tools

```shell
$> show_lookout [-c <lookout.ron>]       # stand-alone web server (http://localhost:9009/lookout)
$> get_alertwest [--bbox w,s,e,n] [-n <name>] [--ptz] [-c] [--images <dir>] [--max <n>]
```

`get_alertwest` lists (filtered) ALERTWest cameras with their current state, shows the zoom->FOV calibration (`-c`)
and optionally retrieves the latest images.
