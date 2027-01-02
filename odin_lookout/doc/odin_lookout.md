# odin_lookout

`odin_lookout` imports, monitors and displays still images from wildfire related camera networks, most notably from the 
vast collection of [AlertWest.org](https://www.alertwest.org/) and [ALERTCalifornia](https://alertcalifornia.org/) cameras.

Ultimately the crate is more than just a multi-source importer and visualizer - its server part will include running 
AI models on the imported images to detect incidents (e.g. early smoke patterns), which can then automatically trigger
simulators such as [`odin_elmfire`](../odin_elmfire/odin_elmfire.md) and alert users. It doesn't stop there. We also
intend to use `odin_lookout` to help with AI dataset collection, i.e. label and store respective images to iteratively
train AI models. To that end the crate does not only implement a visual layer but also includes tools to create, label
and select such datasets. While `odin_lookout` can be used as a stand-alone visual interface to heterogenous camera
networks we envision it as part of a larger, automated processing pipeline:

```
   heterogeneous camera networks
   ┌──────────────┐ ┌──────────────┐ ┌──────────────┐
   │ ALERTWest,   │ │ DOT, FAA     │ │ UAS, mobile  │ ...
   │ ALERTCa PTZ  │ │ static cams  │ │ cameras      │
   └──────┬───────┘ └──────┬───────┘ └──────┬───────┘
          │ images, camera state (location, orientation, FOV)
 ┏━━━━━━━━┿━━━━━━━━━━━━━━━━┿━━━━━━━━━━━━━━━━┿━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┓   other ODIN crates
 ┃  ┌─────▼────────────────▼────────────────▼──────┐                            ┃
 ┃  │ source specific connectors                   │                            ┃   ┌───────────────────┐
 ┃  └──────────────────────┬───────────────────────┘                            ┃┌─►│ simulators        │
 ┃  ┌──────────────────────▼───────────────────────┐ images ┌────────────────┐  ┃│  │ (odin_elmfire ..) │
 ┃  │ camera store                                 ├───────►│ AI inference   │  ┃│  └───────────────────┘
 ┃  │ (subscriptions, image history, viewsheds)    │        │ (incident      ├──╂┤  ┌───────────────────┐
 ┃  └──────────────────────┬───────────────────────┘        │  detection)    │  ┃├─►│ incident model    │
 ┃                         │                                └───────▲────────┘  ┃│  │ (odin_fires)      │
 ┃  odin_lookout server    │                                        │ AI models ┃│  └───────────────────┘
 ┃                         │                                        │           ┃│  ┌───────────────────┐
 ┗━━━━━━━━━━━━━━━━━━━━━━━━━┿━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┿━━━━━━━━━━━┛└─►│ user alerts       │
                           │                  ┌──────────────┐ ┌────┴───────────┐   └─────────┬─────────┘
                           │                  │ labeled      ├►│ model training │             │
                           │                  │ datasets     │ │ (offline)      │             │
                           │                  └──────▲───────┘ └────────────────┘             │
                           │ realtime imagery        │ labels, dataset selection              │ alerts
 ──────────────────────────┼─────────────────────────┼────────────────────────────────────────┼─────── server
                           │                         │                                        │        client
 ┌─────────────────────────▼─────────────────────────┴────────────────────────────────────────▼──────┐
 │ odin_lookout.js: camera selection, realtime imagery, viewpoints and viewsheds, incident display,  │
 │                  interactive creation and refinement of AI training datasets (planned)            │
 └───────────────────────────────────────────────────────────────────────────────────────────────────┘
```

Technically, the `odin_lookout` crate is a generalization of (and replacement for) its former `odin_alertca`
predecessor (which only supported a fixed list of ALERTCalifornia cameras and is now the [ALERTCalifornia](#alertcalifornia)
connector), differing from it in four main design decisions:

1. **multi-provider, multi-type cameras** - cameras come from data source specific *connectors* (currently
   [ALERTWest](https://www.alertwest.org/) and [ALERTCalifornia](https://alertcalifornia.org/)) and can be PTZ, static or mobile (airborne, ground) cameras. 
   Yes - we also target still-image processing from drones in `odin_lookout` by means of dedicated (UAS-specific) connectors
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
`zoom`. Computing FOVs from raw zoom values also means we don't need OCR of image overlays since the endpoint reports
pan/tilt/zoom at the image time.

Retrieved images are stored in `$ODIN_ROOT/cache/odin_lookout/alert_west/` under the same canonical names that
`normalize_files` uses (see [Image Overlays and Normalized Image Files](#image-overlays-and-normalized-image-files)),
e.g. `mtchaul__2026-12-09-135048__1x__293deg.jpg`. The camera name is the lower case camera host name without `axis-`
prefix (static cameras: catalog name without spaces), the date is the reported image time and the zoom is the
calibrated magnification (which might differ by one from the overlay zoom factor due to rounding).

Note that ALERTWest camera ids differ from ALERTCalifornia ids (e.g. `mtchual-cam01` is `2154`). The example
`configs/lookout.ron` contains the same SF Bay Area cameras as `configs/lookout_alertca.ron`.

### ALERTCalifornia

ALERTWest also includes the [ALERTCalifornia](https://alertcalifornia.org/) cameras, but ALERTCalifornia runs its own
servers, i.e. the `alert_ca` connector (`AlertCa( AlertCaConfig(..))` source) is mostly used as a backup. It only
needs one public file:

| URL                                                                       | size   | content |
|---------------------------------------------------------------------------|--------|---------|
| `cameras.alertcalifornia.org/public-camera-data/all_cameras-v3.json`      | ~700kB | ~1300 PTZ cameras (GeoJSON) with location, name, sponsor, camera model, current field of view, pan/tilt/zoom (if reported) and the time of the latest frame |

Images are retrieved as `<image_url>/<id>/latest-frame.jpg`. Since the file contains both catalog and camera
states the connector polls it every `update_interval` (1min, but not more often than every 15sec if subscriptions
change) and reports the catalog to the actor every `catalog_interval` (10min). Camera keys are `alert_ca/<id>` (e.g.
`alert_ca/mtchual-cam01`), the provider is the camera sponsor (e.g. `pge`, `calfire`). All cameras are `Ptz` cameras.

The file reports the current (zoom dependent) field of view, i.e. we don't need a zoom calibration - the reported
`zoom` is the magnification `tan(fov_max/2) / tan(fov/2)` relative to the max field of view of the camera model (the
max of all cameras of the same model in the file). The raw `zoom_current` device values are not used. Cameras are
offline if their latest frame is older than `offline_age` (1h) relative to the newest frame in the file (which does
not depend on the local clock). Cameras with `last_frame_ts: 0` have no image.

About 20% of the cameras don't report pan/tilt. For those the file contains a north-facing placeholder field of view,
i.e. their direction is not known. With `ocr: true` (requires the `ocr` feature and the OCR models in
`$ODIN_ROOT/data/odin_image/ocr`) the connector reads pan/tilt/zoom from the image overlay of such cameras (see
[Image Overlays and Normalized Image Files](#image-overlays-and-normalized-image-files)) and renames the image
accordingly. OCR is CPU intensive and therefore disabled by default.

Image names use the camera stream name (e.g. `Axis-MtChaul` -> `mtchaul`), which is the same camera host name that
ALERTWest uses, i.e. images and snapshots of the same camera are consistent between the two sources. If both sources
are configured the same physical camera is shown twice (as `alert_west/<id>` and `alert_ca/<id>`) - we don't merge them
since the purpose of the second source is to be independent of the first one. The example `configs/lookout_alertca.ron`
contains the same SF Bay Area cameras as `configs/lookout.ron`, `compute_vsh` supports both sources.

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
their path), or a name is entered in the "filter" field. The `queryCameras {bbox, pattern, watch}` request returns all
cameras in the area and/or with a name or key matching the (case insensitive) glob `pattern`, up to
`max_catalog_items` (the ones closest to the area center, or the first ones by name if there is no area). With `watch`
set the client subsequently gets `catalogChanges` messages with added, changed (moved, online status, name) and removed
cameras matching its query. This is what supports mobile cameras that come and go.

The "filter" field takes a name/key glob pattern (`*`, `?` and `{a,b}` alternatives) that is matched as a substring.
If an area is set the client uses it to filter the cameras of the area query. If there is no area the pattern is
sent to the server to look up matching cameras from the whole catalog, i.e. cameras can be found and subscribed by
name without knowing where they are. Setting an area or entering a pattern without area automatically enables the
panel. Without area and pattern no query is made since the global catalog can contain many thousands of cameras.

The client also filters by camera type and online status. Catalog cameras are only shown
on the globe (as unrotated `<kind>-avail.png` symbols that can be selected) while the panel is enabled - only
subscribed cameras are always shown (as `<kind>-sym.png` symbols rotated to the view direction).

The "sub all" button below the list subscribes all listed (i.e. matching the filter) cameras. This is rejected as a
whole if it would exceed `max_subscriptions`. "release all" releases the subscriptions of all listed cameras - other
subscriptions are kept (use "release all" of the "subscribed cameras" panel to release all subscriptions).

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

Viewsheds of selected fixed cameras can be pre-computed with the `compute_vsh` tool, which stores them in the same
`vsh/<source>/` files (using the `viewshed` parameters, `dem` and camera heights of the `LookoutConfig`), i.e. the
server uses them instead of computing them on first request:

```shell
compute_vsh                                     # configured cameras (cameras and camera_attrs) of lookout.ron
compute_vsh -k 1978,alert_west/2136 --force     # selected cameras, re-computing stored viewsheds
compute_vsh --bbox -122.5,37.0,-121.5,37.5      # all PTZ cameras in bbox (--include-static adds static cameras)
compute_vsh --list --bbox -122.5,37.0,-121.5,37.5 # only list selected cameras and their viewshed files
```

Camera positions are taken from the current source data (ALERTWest catalog and PTZ states), mobile cameras are
skipped. `--dem` (`odin_dem` server URL or VRT file) overrides the configured DEM. Note that file names only encode
position and height - stored viewsheds are not re-computed if the `viewshed` parameters change (use `--force`).

The computation is implemented in `odin_gdal::viewshed`:

1. a UTM DEM that covers `max_dist` around the camera is obtained through `odin_dem` (and cached, see above)
2. `GDALViewshedGenerate()` computes the visibility raster (including earth curvature and refraction)
3. visible and invisible patches with less than `min_patch` cells (default 50, i.e. 4.5ha at 30m) are merged into
   their surroundings (`GDALSieveFilter()`) - this removes speckles that would only add polygons
4. visible cells are polygonized (`GDALPolygonize()`), simplified with a `simplify` tolerance (default 30m) and
   written as a single WGS84 MultiPolygon feature with 5 decimal coordinates

With the defaults the SF Bay Area cameras have 90-2150 polygons per viewshed (up to 0.3MB per gzipped file). Note the
viewshed only considers terrain - vegetation and buildings are not part of the DEM.

## Viewpoint Tracking

Image windows support viewpoint tracking: the tracked image position is turned into a bearing
line from the camera and - for cameras that report their tilt - a terrain intersection range for
`pitch ± pitchUncertainty`, computed on the server (`lookout-rays`, requires `dem`) or in the browser (Cesium terrain).
Fixed cameras use their configured `height_above_ground` above the DEM terrain as ray origin, mobile cameras their
reported altitude.

## Image Annotations

Image windows are `AnnotationImageWindow`s (see `odin_server/assets/ui_windows.js`) that combine viewpoint tracking,
label rectangles (e.g. bounding boxes of smoke columns), YAML attributes and a "save" button. The attributes input
shows the configured template (`config.annotation.attributesTemplate`, default
`odin_lookout/assets/annotation_template.yaml`) as grayed placeholder that is turned into input with Alt+Enter.

Saving an annotation

1. stores the label rectangles in YOLO format (`<class> <x-center> <y-center> <width> <height>`, relative coordinates)
   as `<img-basename>.txt` and the attributes as `<img-basename>.yaml` alongside the image in the cache dir
   (`POST lookout-annotation` with `{image, rects, attributes}`). Empty rectangle lists or attributes remove the
   respective file. The new annotation status is broadcast to all connections (`annotation` message), and the
   `labels`/`attributes` flags of camera data entries are shown in the "ann" column of the data list
2. opens (or raises) the non-modal "Copy to Dataset" `SnapshotWindow` (`odin_server/assets/ui_windows.js`) for the
   saved image. The window shows the tree of dataset paths below `$ODIN_ROOT/data/odin_lookout/snapshot/` (max
   `MAX_SNAPSHOT_PATH_DEPTH` = 2 levels, e.g. `early_incident/2026-11-09__Nimshew__fire`), lets the user add new paths
   (`add-path/odin_lookout::lookout_service::LookoutService/snapshot`, broadcast to all clients as `paths` message, see
   `odin_server::add_snapshot_path_routes`) and has the canonical image name as filename suggestion. Paths and
   filenames are canonical relative paths (`[A-Za-z0-9_-]` names, see `odin_common::fs::is_canonical_rel_path`). "copy"
   copies the image together with its label and attribute files to the selected dataset path (`POST lookout-snapshot`
   with `{image, path, filename}`), i.e. datasets always contain consistent image/label/attribute triples. Existing
   snapshots are never replaced (the "copy" button is disabled with a "file exists" tooltip, the server rejects them with 409, see
   `odin_server::check_new_snapshot`) since other users might have annotated them - stored snapshots are only changed
   through their own annotation windows (see below). The window can stay open while annotating other images - it always refers to the
   last saved image (shown in its status line). Not copying keeps the annotation only in the cache

Stored snapshots are shown in the "snapshots" panel (below "data"), which is a `ui_windows.SnapshotTree` (see
[client](../odin_server/client.md) docs) of dataset paths and snapshot images. Directory rows show if the directory has
attributes (✎) and how many of the snapshots below it (all levels) are annotated (e.g. `12/15`), snapshot rows show their
annotation status. The tree is sent on connection (`snapshots` message with `{snapshots: [{file, url, labels,
attributes, stamp}]}`, `file` being `<dataset-path>/<filename>`) and updated by broadcasts of new or changed snapshots
(`snapshot` message with a single entry) and of paths/directory attributes (`paths` message). Snapshot files are served
as `lookout-snapshot/<dataset-path>/<filename>.<ext>`.

Double clicking a snapshot opens an `AnnotationImageWindow` on it, whose "save" stores the annotation files of the
snapshot itself (`POST lookout-snapshot-annotation` with `{file, rects, attributes, stamp}`), not the cache. Since
snapshots don't have camera information these windows have no viewpoint tracking. Double clicking a directory opens an
`AttributesWindow` for its `_dir.yaml` file (e.g. to describe the event, placeholder template:
`config.annotation.dirAttributesTemplate`, default `odin_lookout/assets/dir_template.yaml`), which is kept inside of the directory so that
it is not lost when the directory is copied or moved (`_dir` is not a valid snapshot filename). Open windows are updated
if another user changes the annotation or directory attributes. Windows with unsaved changes keep them and show a
notice - their "save" is rejected by the server (409, the `stamp` of the loaded version does not match) and the user is
asked if the other changes should be overwritten. The context menu of the tree removes the selected snapshot (image and
annotation files) or dataset path (with all its contents) after confirmation (`POST lookout-snapshot-remove` with
`{file}` or `{path}`, broadcast as `snapshotRemoved` / `snapshotPathRemoved` plus new `paths`). Removals only update
the tree, open image windows of removed snapshots stay open

The "enhance" panel of these windows has display-only enhancements (brightness, contrast, saturation, sharpness and
dehaze, see `EnhanceableImg` in the [UI library](../odin_server/ui_library.md)). If there are super resolution models
for `"webcam"` targets in `$ODIN_ROOT/data/odin_image/super_res/` (see [odin_image](../odin_image/odin_image.md) for the model configuration and the data directory structure) they are announced in the `snapshots`
message (`enhancements`) and can be selected in the "img" choice of the panel. Super resolution images are created on
the first request (`POST lookout-snapshot-enhance` with `{file, name}`, returns `{url}`) and stored next to the
snapshot as `<file>__sr-<name>.<ext>` (served as `lookout-snapshot/..`, removed together with the snapshot)

Image windows have a "✂︎" (cut) button that stores the visible area of the image (the caption line shows the image size
and the visible area in pixels) as a new snapshot, e.g. to get images that are small enough for super resolution or to
collect training images of a smoke plume. The user is prompted for a filename suffix (one or more `__<group>` filename
groups, default `__<n>`). The label rectangles that are at least 25% within the cut (clipped and converted to relative
coordinates of the cut) and the attributes of the window are transferred to the cut, which is a new snapshot, i.e.
unsaved changes of the original window stay unsaved. Cuts of stored snapshots are stored in the same dataset path as
`<file><suffix>.<ext>` (`POST lookout-snapshot-cut` with `{file, suffix, rect, rects, attributes}`, `rect` being
`{x, y, width, height}` in pixels, see `odin_server::SnapshotCutPayload`). Cuts of cached camera images are always
stored as dataset snapshots - they open the "Cut to Dataset" `SnapshotWindow` with the image name plus suffix as
filename suggestion ("store cut" sends `POST lookout-snapshot` with an additional `cut: {rect, rects, attributes}`).
Existing snapshots are never replaced (409). New cuts are broadcast like other new snapshots and opened in their own
window

`show_lookout` can be used as a stand-alone labeling server for large numbers of stored snapshots: with a `LookoutConfig`
that has no pre-configured cameras and an `odin_lookout_config.js` (e.g. in `$ODIN_ROOT/assets/odin_lookout/`) that
sets the initial panel states (`panels: {subscribedCameras, data, snapshots}`) and an enlarged snapshot tree
(`snapshotRows`, the initial max number of rows of the tree), the window starts with the "snapshots" panel. Cameras
can still be looked up by name and subscribed on demand in the "available cameras" panel (see above)

Existing annotations are loaded when an image window is opened. In "show latest" mode the window is only re-used for a
new image if it has no unsaved changes (`ImageWindow.isModified()`). Otherwise it becomes the explicit window of its
image (so that the user can continue to edit it) and a new "show latest" window is shown below it. Windows with
unsaved changes are also kept open when "show latest" is turned off or another camera is selected. Closing a window
with unsaved changes (close button, unchecking its "show" checkbox or "clear") has to be confirmed.

Note that the cache dir is subject to cache scrubbing (`odin_scrub`, e.g. started by `show_lookout`), i.e. cached images
*and their annotation files* are deleted once they exceed the configured max age (by default 8h, see
`odin_scrub/configs/scrub.ron`). Only images that have been copied
to a dataset (`snapshot/` dir) are kept permanently. This is intentional - the max age should be long enough to finish labeling and
attribute entry of an image, annotations that are not copied to a dataset within that time are considered abandoned.
If labeling sessions take longer the max age of the scrub config has to be increased accordingly. The first column of the data list is reserved for
fire/smoke detection alerts (🔥, set by future inference models).

## Image Overlays and Normalized Image Files

ALERTWest (AlertCalifornia) PTZ images have a single line text overlay at the bottom, e.g.
`axis-blackmtscc elev:2812' X:-54.88 Y:-1.78 Z:1.0 .ALERT OPS.. 2026/11/03 13:38:53.52` with camera name, elevation
[ft], pan, tilt, zoom factor and local (Pacific Time) image date. The `overlay` module reads these values by means of
OCR (`odin_image::ocr` with the PP-OCR models in `$ODIN_ROOT/data/odin_image/ocr`, enabled by the default `ocr`
feature). The live connector does not need this since the ALERTWest endpoints report PTZ values (see above), but the
overlay is the authoritative source to identify recorded images (screenshots, downloads). The `normalize_files` tool
uses it to store images under canonical, unambiguous names that serve as the standard source for image labeling tools
and AI datasets (e.g. `$ODIN_ROOT/data/odin_lookout/snapshot/early_incident/`):

```
<camera>__<YYYY-mm-dd-HHMMSS>__<zoom>x__<azimuth>deg.<ext>     e.g. oregonmt__2026-10-21-114657__3x__37deg.jpg
```

The camera name is stored without the common `axis-` prefix, the date is in Pacific Time (local time, hence without
'z' suffix) and zoom and azimuth (degrees) are rounded to integers (see the
[ODIN filename convention](../conventions.md#data-file-name-pattern)).

```shell
normalize_files                                   # *.jpg|png|webp in current dir -> jpg in current dir
normalize_files --format webp --quality 80 --delete in_dir out_dir
normalize_files --recursive --format webp ~/datasets/unprocessed ~/datasets/normalized  # all immediate subdirs
```

With `--recursive` the input and output directories are root directories: images in each immediate subdirectory
`<input_dir>/<subdir>` are stored in `<output_dir>/<subdir>` (subdirectories without images are ignored, the output
directory is excluded if it is inside of the input directory). Output directories are created if they do not exist.

`--format` is `jpg` (default), `png` or `webp`. `--quality` [1-100] applies to `jpg` (default 90) and `webp` (default
85, quality 100 is lossless). Lossy WEBP is encoded through GDAL since the `image` crate only writes lossless WEBP. For
1454x815 screenshots WEBP 85 is about half the size of JPG 90 (lossless WEBP is about 3.5x the JPG size). Note that
converting JPG input to WEBP adds a second lossy compression. Input files that already have the output format are copied
without re-encoding. `--delete` removes processed input files (inputs that are already normalized files in the output
directory are never deleted). If an output file already exists and is newer than the input it is skipped. This also
eliminates duplicates, e.g. several screenshots of the same frame. Stored paths are printed to stdout, skipped and
failed files to stderr.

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
| server    | `annotation`     | `{date, image, labels, attributes}` - broadcast to all connections |
| server    | `paths`          | `{root, maxDepth, paths: [..], attributes: {path: stamp}}` - snapshot dataset paths and directory attribute stamps, on connection and broadcast if changed |
| server    | `snapshots`      | `{snapshots: [{file, url, labels, attributes, stamp}], enhancements: [{name, label, scale, info}]}` - stored snapshots and super resolution models, sent for each new connection |
| server    | `snapshot`       | `{file, url, labels, attributes, stamp}` - new or updated stored snapshot, broadcast to all connections |
| server    | `snapshotRemoved` | `{file}` - removed stored snapshot, broadcast to all connections |
| server    | `snapshotPathRemoved` | `{path}` - removed dataset path (with all its contents), broadcast to all connections |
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
$> compute_vsh [-c <lookout.ron>] [-k <keys>] [--bbox w,s,e,n] [--include-static] [--force] [--list] [--dem <url|vrt>]
$> normalize_files [--format jpg|png|webp] [--quality <n>] [--delete] [--recursive] [<input_dir>] [<output_dir>]
```

`compute_vsh` pre-computes viewsheds (see [Viewsheds](#viewsheds)), `normalize_files` stores recorded images under
canonical names (see [Image Overlays](#image-overlays-and-normalized-image-files)).

`get_alertwest` lists (filtered) ALERTWest cameras with their current state, shows the zoom->FOV calibration (`-c`)
and optionally retrieves the latest images.
