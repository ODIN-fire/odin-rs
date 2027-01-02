# odin_nexrad

`odin_nexrad` imports NEXRAD WSR-88D and TDWR Level II radar data from the public AWS S3 bucket
`unidata-nexrad-level2` (see [NOAA NEXRAD on AWS](https://registry.opendata.aws/noaa-nexrad/)), computes
geo-referenced (EPSG:4326) products such as base and composite reflectivity with the
[`nexrad`](https://github.com/danielway/nexrad) crate and stores them as GeoTIFFs, which are served as time step layers
of a WMS endpoint for display on the [odin_cesium](../odin_cesium/odin_cesium.md) virtual globe.

Stations are imported on demand: clients subscribe the stations they want to see (individually or as named regions),
and the server only imports stations that are pre-configured or subscribed by at least one client (see
[subscriptions](#subscriptions) and [server load bounds](#server-load-bounds)).

## data source

Level II volumes are stored per station and UTC date as

```
<YYYY>/<MM>/<DD>/<station>/<station><YYYYMMDD>_<HHMMSS>_V06
```

where the time is the scan start (which we use as the unique time stamp of a volume). The bucket also contains
`..._V06_MDM` model data files, which are ignored. A volume contains all elevation sweeps of a scan with the
reflectivity, velocity, spectrum width and dual-pol moments (see the
[WSR-88D ICD](https://archive.unidata.ucar.edu/data/WSR-88D_ICD.pdf) and
[Level II data types](https://www.roc.noaa.gov/level-two-data-types.php)). Volumes are 2-10MB.

Stations scan with different, weather dependent intervals (the volume coverage pattern, e.g. VCP 35 in clear air
mode or VCP 212 in precipitation mode) and volumes are published after the scan is complete, i.e. the publication
delay is about the scan interval. A snapshot of all 198 stations showed median intervals of 3.5-10min (median 7min)
and similar publication delays. Update times therefore have to be estimated from the listings of each station
(`odin_nexrad::VolumeTiming`): the next volume is expected at

```
last scan start + last interval + median publication delay (+ check_delay)
```

Station positions are taken from the site registry of the `nexrad` crate (the 156 WSR-88D sites), with an optional CSV
file (`stations_csv`, e.g. `$ODIN_ROOT/data/odin_nexrad/Weather_Radar_Stations.csv`) for stations that are not in the
registry. The CSV `radarType` column distinguishes `NEXRAD` (WSR-88D) and `TDWR` stations.

### data rates

Measured over 24h (Dec 11-12 2026, all volumes in the bucket):

| stations | count | volumes/h per station | avg volume | per station | total |
|----------|-------|-----------------------|------------|-------------|-------|
| CONUS WSR-88D | 140 | 8.6 | 3.6MB | median 26MB/h (p90 51, max 100) | 103GB/day (~4.3GB/h, ~10Mbit/s) |
| other WSR-88D (AK, HI, PR, Guam) | 14 | | | ~45MB/h | |
| TDWR | ~44 | 10 | 0.9MB | ~9MB/h | |

Computing both products of a volume takes ~0.9sec (release build), i.e. all CONUS WSR-88D stations need ~20min of
CPU time per hour. This is why stations are only imported on demand, and why CONUS-wide subscriptions are limited to
few users (see [server load bounds](#server-load-bounds)).

### TDWR

Terminal Doppler Weather Radars (C-band, near large airports) are in the same bucket and Level II format (ids starting
with `T`, e.g. `TDEN`, message type 31 volumes with VCP 90). Their first sweep is a long range surveillance sweep
(300m gates, 417km, 1° radials), the following sweeps have 150m gates up to ~89km and are repeated frequently. TDWR has
higher resolution near airports but suffers from attenuation in heavy precipitation (C-band), and range folding. TDWR
stations are available for subscription if `include_tdwr` is set (default) and the `stations_csv` contains them, but
excluded from mosaics by default (`mosaic.include_tdwr`) since mosaics prefer the nearest station.

We provide the `list_nexrad --stations` tool to query available stations (see below).
Stations can also be looked up interactively on [NEXRADView](https://www.weather.gov/nl2/NEXRADview).

## products

| product | name | description |
|---------|------|-------------|
| `BaseReflectivity` | `bref` | reflectivity of the lowest elevation sweep(s) - the first sweep of each distinct gate interval / max range combination at the lowest elevation (within 0.25°), which skips SAILS repeats and combines the long and short range TDWR sweeps |
| `CompositeReflectivity` | `cref` | max reflectivity over all sweeps |

Product GeoTIFFs store reflectivity as 8 bit codes with the encoding of Level II reflectivity data (dBZ =
(code - 66) / 2, code 0 is below threshold and 1 range folded), i.e. this does not lose any precision of the source
data (all Level II reflectivity values are on a 0.5 dBZ grid, -32..94.5 dBZ). Product files are stored as
`$ODIN_ROOT/cache/odin_nexrad/<station>/<product>/<station>_<product>_<scan-time>.tif`, which is also the WMS layer
name (e.g. `KMUX__bref__2026-11-17-001157z`).

Analysis that requires the original polar data or other moments (e.g. tracking wildfires with reflectivity maxima
along radials, see [Lareau et al. 2022](https://doi.org/10.1029/2021JD036158)) should use the Level II volumes,
which can be kept in the cache (`keep_volumes`) as `$ODIN_ROOT/cache/odin_nexrad/<station>/volumes/<volume-name>`.

Products are resampled from the polar sweep data onto a geographic grid that covers the max range of the used
sweeps (±460km for WSR-88D, ±417km for TDWR). Cell sizes are configured in meters (`resolution_m`, default 250m = the Level II gate interval) and
converted into degrees per station so that cells are square at the station latitude (at 250m this is a ~3670x3670
grid). Since the azimuthal gate width grows with range (0.5° super-resolution radials are 87m wide at 10km, 960m at
110km and 4km at 460km) no fixed grid resolution matches the polar data everywhere. Each cell therefore gets the max
valid reflectivity of the used sweeps from two passes:

1. sampling of the nearest gate at each cell center - this gives each cell a value where gates are larger than cells
   (far range)
2. mapping of each gate center into its cell - this makes sure no gate is lost where gates are smaller than cells
   (near range). Without it a 0.005° grid would skip about half of the gates within 110km (3 out of 4 within 30km),
   which can miss small cores close to the radar in composite reflectivity

For base reflectivity this is just the value of the lowest sweep. `resolution_m` is therefore only a trade-off between
display detail and file size / computation time - larger cells do not lose max values. Computing both products of a
volume at 250m takes about 0.9sec (release build, 5sec debug build). The GeoTIFFs are tiled, compressed (~0.6-0.9MB at 250m) and have
overviews and a color table with the reflectivity scale of `nexrad-render`. Reflectivity below `min_dbz` (default 5
dBZ, rendered black by `nexrad-render`) is transparent.

## overview mosaic

If `mosaic` is configured the actor periodically (`interval`, only for regions that had updates since their last
mosaic) computes mosaics of station **regions** for each product, which are distributed as GeoJSON polygons of
reflectivity bands. This is meant for wide area / low resolution display - the station layers remain the source for
high resolution display and value lookup.

Regions are the connected groups of active (pre-configured or subscribed) stations, where stations are connected if
they are less than `region_link_m` (default 500km) apart (transitively). This keeps mosaic grids small even if clients
subscribe stations in different parts of the country, and each region has its own grid (covering the range of its
stations). Region ids are derived from the sorted station ids (`r<FNV-1a hash>`), i.e. they are stable across restarts.
Regions get the label of a configured named region with the same stations, or `<first station>+<n>`. Mosaics are only
computed for the `max_regions` regions with the most subscribers that don't have more than `max_region_stations`
stations. When a new region is created its mosaic history is computed from the stored station time steps once all of
its stations have finished their backfill (up to `max_mosaics` mosaics, `interval` apart).

Inputs of a mosaic are the latest time steps of the region stations that are not older than `max_age` relative to the
newest one. The mosaic is computed in five steps (see `odin_nexrad::mosaic`):

1. the station grids are reduced to about the mosaic resolution (`resolution_m`, default 1km) by averaging linear
   reflectivity (Z = 10^(dBZ/10), the physical area mean, which is dominated by strong echoes). Cells that are mostly
   range folded are missing data
2. the reduced grids are blended onto the mosaic grid (which covers the max range of all region stations),
   preferring the station nearest to each cell (candidate stations are pre-selected per 64x64 cell tile). Stations that are less than `blend_m` (default 20km) farther away than
   the nearest one contribute with linearly decreasing weights, and weights also taper off towards the max range of a
   station. This avoids seams where the preferred station changes, which would otherwise show up as contour edges
3. gaussian smoothing (`smooth_m` sigma, default 1.5km)
4. GDAL contouring into polygons for each band between `levels` (default 10, 20, 30, 40, 50 dBZ - widespread
   stratiform rain is mostly 10-25 dBZ, hence the low first level)
5. polygon simplification (`simplify_m` tolerance, default 250m) and removal of polygons and holes smaller than
   `min_area_km2` (default 4km²)

Blending and smoothing are done in dBZ with "no echo" being 5 dBZ below the lowest level. Each band is a GeoJSON
MultiPolygon feature with `lo`, `hi` (dBZ, `hi` is null for the top band) and `color` (reflectivity scale, clients can
override it) properties. The FeatureCollection has an additional `stations` member with the used station time steps.

Mosaics are the overview time steps of a region. Each one is stored as
`<cache>/mosaic/<product>__mosaic__<region>__<date>.geojson`, where `<date>` is the newest scan time of the used station
time steps. A new mosaic with the same date as a previous one (e.g. because a delayed time step of another station
came in) replaces it. The actor keeps the last `max_mosaics` (default 12) per region and product, removes the files of
dropped ones (and of dropped regions) and restores the mosaics of the pre-configured station regions on startup.

For a widespread storm over five stations (Nov 18 2026, ~8-10% of the 1326x1385km mosaic area above
10 dBZ) a mosaic takes ~130-145ms per product on an M4 Max (release build): reading and reducing the station grids
~50ms, blending ~4ms, smoothing ~3ms, contouring ~45ms and simplification ~30ms. The result has ~300-360 polygons
with ~15-19k vertices (~50-60k without simplification), i.e. 300-375KB of GeoJSON (~250KB with `simplify_m: 500`).
Reduced station grids are cached by the actor, so only new time steps have to be read. Use the `nexrad_mosaic` tool
to tune parameters.

## operation

The `NexradActor` initializes its store from the product files in the cache (removing files that are not needed
anymore) and executes its `init_action` (registering WMS layers). It then starts one import task per active station
(pre-configured stations right away, subscribed stations when they are first subscribed), which

1. lists the recent volumes of the station and imports the last `backfill` ones we don't have yet (newest first)
2. waits until the expected availability time of the next volume (see above) and then lists the new volumes
   (S3 `start-after` listing), retrying every `retry_delay` until there is a new volume

Imported volumes are downloaded into memory (and stored if `keep_volumes` is set), decoded and processed into product
GeoTIFFs (in a blocking task, at most `max_jobs` volumes at a time over all stations). The actor keeps the last `max_downloads` time steps of each product and station. If a
new volume drops older time steps the actor first executes its `update_action` (which removes their WMS layers) and
then deletes their files (and kept volumes that are not referenced anymore). Updates are sent to the subscribers of
the station.

## subscriptions

Subscriptions are per websocket connection and kept by the `NexradActor` (the `NexradService` is a stateless
forwarder, it uses the generic `odin_server::subscriptions::Subscriptions` map). New connections get an `init`
message with all available stations (the configured `available` list or all registry and CSV stations, plus the
pre-configured and region stations), the named `regions`, the `default_region` and the subscription limits. The
client then subscribes its stations - the ones it stored in localStorage, the stations of the default region, or the
pre-configured `stations` - and gets their time steps in the `subscriptions` reply.

- **regions** - named station sets (`regions` config). Selecting a region in the "available stations" panel only
  filters the station list. "subscribe all" adds subscriptions for all listed stations, provided the list does not
  have more than `catalog.maxSubscribeAll` entries (`odin_nexrad_config.js`, default 10) and the result does not
  exceed the server subscription limit. Stored subscriptions that match a region (and the `default_region`) use the
  current (configured) stations of that region
- **individual stations** can be added and removed through the "available stations" panel. Its "show" checkbox
  displays the listed (not yet subscribed) stations on the map, independent of the NEXRAD layer visibility
- **pre-configured stations** (`stations`) are always imported, i.e. they have a history (`backfill`, mosaics) when
  clients subscribe them

Stations that lose their last subscriber keep being imported for `linger` (default 15min) to avoid re-imports for page
reloads, region round trips and short disconnects. After that their import task is stopped and their time steps (and
files) are dropped. Stations that are cached from a previous run but are not pre-configured start out lingering.
Closed websockets and silently dropped connections (heartbeat) remove all subscriptions of the connection.

## server load bounds

All limits are configurable in the `NexradConfig` (defaults in parentheses):

| limit | default | bounds |
|-------|---------|--------|
| `max_subscriptions` | 20 | stations per connection (a region should not exceed this) |
| `max_large_subscriptions` | 200 | stations per "large" connection (e.g. CONUS), which exceeds `max_subscriptions` .. |
| `max_large_connections` | 1 | .. and is only granted to this many connections at a time (0 disables large subscriptions) |
| `max_active_stations` | 200 | imported stations (pre-configured, subscribed and lingering). Lingering stations are evicted (oldest first) to make room, subscriptions are rejected if there are not enough non-lingering slots |
| `max_jobs` | 4 | concurrently processed volumes (download, decode and product computation) over all stations |
| `linger` | 15m | import continuation after the last subscriber is gone |
| `mosaic.max_regions` | 8 | regions with mosaics (most subscribed first) |
| `mosaic.max_region_stations` | 200 | stations of a region with mosaics |
| `mosaic.region_link_m` | 500km | max station distance within a region (smaller values give smaller mosaic grids) |

Subscription requests that would exceed a limit are rejected as a whole (no partial regions) with an `error` message,
followed by the unchanged subscriptions of the connection. Given the measured [data rates](#data-rates) a typical
region of 5-10 WSR-88D stations is ~130-310MB/h of downloads and ~40-80sec of CPU time per hour (8.6 volumes/h at
~0.9sec each), plus ~10sec/h for its mosaics (2 products, ~30 mosaics/h at ~140ms). CONUS is ~4.3GB/h and ~20min/h, which
is why large subscriptions are limited to `max_large_connections`.

The `NexradService` serves all product time steps as dynamic layers of [`odin_gdal::wms_srv::WmsService`](../odin_gdal/odin_gdal.md).
Layers are colorized with the color table and support `GetFeatureInfo` value lookup (e.g. "35.5 dBZ").

## user interface

The "NEXRAD Radar" window has the following panels:

<img class="left" src="../img/odin_nexrad-ui.png" width="40%">

- **subscribed stations** - the subscribed stations with the age of their (displayed or available) time step at the time cursor
  in minutes and the scan time of their latest time step. The "show" checkbox of a station (set by default) controls
  if the station contributes to the display, i.e. if its time steps are listed, displayed and queried by "pick". Since
  stations overwrite each other where they overlap this is how users select the stations that are relevant for a
  region (closer stations have lower beams and higher resolution). The age column shows which stations are current.
  De-selected stations keep their time step as a hidden layer. Stations are also shown on the map, selecting a station
  symbol selects the station in the list, double click in the list zooms to the station. Zooming in on a station
  shows an info label with its name, displayed time step and age, and latest scan time. "release all" unsubscribes
  all stations
- **available stations** - the region choice (selecting a named region replaces all subscriptions), the station
  catalog with a "sub" checkbox per station, radar type (◉ WSR-88D, ◇ TDWR) and a mark for pre-subscribed stations.
  The list can be filtered by id/name glob pattern, radar type and subscription status. The "show" checkbox in the panel
  header shows the (filtered) available stations on the map. Subscriptions are stored in localStorage
  (`odin_nexrad.subscriptions`) and restored on page load / reconnect
- **time cursor** - what is displayed is determined by a time cursor T (shown left of the "latest showing"
  checkbox): each shown station displays its newest time step <= T of the active product, unless that is older than
  T - max age (display panel). With "latest showing" T is the newest time step of the shown stations and
  follows new imports
- **time steps** - one tab per product ("base", "composite") with the time steps of all shown stations (newest on
  top), with station id and a "show" checkbox for each, i.e. the checked entries are what is displayed. The list
  controls below the tabs step the time cursor through the time steps of the active tab (resetting "latest showing"),
  the clear button hides all time steps. Explicitly checking/unchecking a time step (manual mode) only changes the
  display of its station
- **display** - "nearest station on top" (default on) re-stacks the displayed layers after each camera move so that
  where stations overlap the station closest to the view center is on top (it has the lowest beam and the highest
  resolution). Together with "max age" (default 15min, 5-60min) this approximates a mosaic of the shown stations
  without additional server side products, while users can still exclude stations explicitly. Opacity applies to
  all layers. Initial values are set in `odin_nexrad_config.js` (`nearestOnTop`, `maxAge`, `opacity`)
- **value** - the value of all displayed time steps at a map position can be looked up with the "pick" button or
  shift+click (WMS GetFeatureInfo). The pick position is permanent (marked on the map) and its values are looked up
  again whenever the display changes (new time steps, time cursor, overview), until it is reset with the "∅" button.
  The age column shows the age of the respective time step at the time cursor. The selected value (the first one,
  or the one of the previously selected station) shows rain estimates below the list:
  - the rain rate in mm/h and in/h (for overview bands the rate range of the band)
  - the accumulated rain ("Σ") over the time steps of the station up to the selected one (i.e. over up to
    `max_downloads` time steps, about an hour for precipitation scan modes), integrated between consecutive time steps.
    Gaps of more than 20 minutes are not integrated. Mosaic bands are too coarse for accumulations

  The "Z-R" choice selects the Z = a R^b relationship (Z = 10^(dBZ/10) in mm⁶/m³, R in mm/h): "convective"
  (WSR-88D default, Z = 300 R^1.4), "Marshall-Palmer" (200 R^1.6), "tropical" (250 R^1.2) and "cool stratiform"
  (75 R^2.0, cool season in the West). Reflectivity is capped at 53 dBZ since higher values are mostly hail (shown as
  "≥ 103.8 mm/h" for the default relationship), and values below 15 dBZ are counted as no rain. Rates are
  instantaneous at the height of the radar beam, not necessarily at the surface, and Z-R estimates can be off by a
  factor of two or more (e.g. for snow or the melting layer "bright band"). Composite reflectivity is the column
  maximum, hence its estimates are marked as upper bounds ("≤")
- **overview** - the "overview" checkbox (right of "latest showing") shows server mosaics of the active product
  instead of the station layers (which are hidden but kept). Selecting it checks all stations as shown since mosaics
  include all of them (unchecking a station turns the overview off). In overview mode the product tabs list the
  mosaics of all regions of the subscribed stations (labeled with the region, newest on top) instead of the station
  time steps. Each region displays its newest mosaic at or before the overview time (not older than max age), or its
  latest mosaic with "latest showing". The list controls step the overview time through the mosaics, checking a
  mosaic moves the overview time to it, unchecking hides its region. The time cursor shows the overview time, the
  station list and ages refer to the station time steps used in the displayed mosaics. Without "latest
  showing" switching between overview and station display keeps the time, i.e. the overview shows the newest mosaic
  at or before the station time cursor and vice versa. GeoJSON files are only loaded when displayed. Pick shows the
  reflectivity band at the position. `odin_nexrad_config.js` sets the initial state (`overview`, default on) and the band fill
  colors (`overviewColors` - `[dBZ, color]` pairs, a band gets the color of the highest entry <= its lower bound)

## server routes and messages

| route | description |
|-------|-------------|
| `<app>/nexrad/wms` | WMS (GetCapabilities, GetMap, GetFeatureInfo) for all product time steps |
| `<app>/nexrad/mosaic/<file>` | overview mosaic GeoJSON files |
| `<app>/nexrad/volume/<file>` | transient (cache) or permanent (data) volumetric reflectivity grid files (gzip encoded `u8` codes, see [volumetric reflectivity](#volumetric-reflectivity-display)) |

Server to client websocket messages:

| message | content |
|---------|---------|
| `init` | products, all available stations (`{id,name,kind,lat,lon,extent,configured}`), pre-subscribed station ids, named `regions`, `defaultRegion`, `maxSubscriptions`, `maxLargeSubscriptions`, `mosaic` (enabled), `volume` (grid parameters if enabled) - sent to new connections |
| `subscriptions` | `{stations, all}` - the newly subscribed stations with their time steps and the ids of all subscribed stations (reply to subscribe/unsubscribe) |
| `update` | added and removed time steps of a subscribed station |
| `regions` | `{regions:[{id,label,stations,mosaics},..]}` - the mosaic regions of the subscribed stations and their mosaics (sent when they change) |
| `mosaic` | region, product, date, file and the used station time steps of a new mosaic plus the dates of mosaics it dropped |
| `volumes` | `{volumes:[<volume>,..]}` - all available (shared) volume grids, newest scan first (sent after `init` and to all connections when a grid was added, saved or removed) |
| `volume` | `{name,file,date,created,west,south,east,north,nx,ny,nz,z0,dz,sources:[{station,date}],nValid,nObserved,maxDbz,computeMillis,permanent}` - a computed volume grid (reply to `computeVolume`, `date` is the newest scan time) |
| `error` | `{msg}` - rejected requests (e.g. exceeded subscription limits) or failed volume computations |

Client to server messages are `subscribe` (`{stations:[id,..], replace:bool}`), `unsubscribe` (`{stations:[id,..]}`),
`computeVolume` (`{name, bbox:[west,south,east,north], date:<epoch millis>}`, `date` is optional and defaults to now),
`saveVolume` (`{file}`, makes a transient volume grid permanent) and `removeVolume` (`{file}`).

## configuration

`configs/norcal_nexrad.ron` (`NexradConfig` for Northern California stations):

```rust,ignore
NexradConfig (
    bucket: "unidata-nexrad-level2",
    region: "us-east-1",
    stations: [ "KMUX", "KDAX", "KBBX", "KHNX", "KBHX", "KRGX", "KMAX", "KVBX" ], // pre-subscribed (always imported)
    include_tdwr: true,  // TDWR stations (from stations_csv) are available for subscription (`available: Some([..])` restricts)
    regions: [           // named station sets clients can switch between
        ( name: "norcal", stations: [ "KMUX", "KDAX", "KBBX", "KHNX", "KBHX", "KRGX", "KMAX", "KVBX" ] ),
        ( name: "pnw", stations: [ "KATX", "KLGX", "KRTX", "KPDT", "KOTX", "KMAX" ] ),
        // ..
    ],
    default_region: Some("norcal"), // initial subscriptions of new clients
    max_subscriptions: 20, max_large_subscriptions: 200, max_large_connections: 1, // load bounds (defaults)
    max_active_stations: 200, max_jobs: 4, linger: "15m",
    products: [ BaseReflectivity, CompositeReflectivity ],
    resolution_m: 250.0, // product grid cell size [m]
    min_dbz: 5.0,        // reflectivity below this is transparent
    max_downloads: 12,   // time steps we keep per station and product
    backfill: 6,         // most recent volumes per station retrieved on startup
    check_delay: "30s",  // added to the expected availability time of the next volume
    retry_delay: "1m",   // retry interval if the volume is not available yet
    keep_volumes: false,
    stations_csv: Some("$ODIN_ROOT/data/odin_nexrad/Weather_Radar_Stations.csv"),
    mosaic: Some(( interval: "2m", max_age: "15m", max_mosaics: 12, resolution_m: 1000.0, smooth_m: 1500.0, blend_m: 20000.0,
                   simplify_m: 250.0, min_area_km2: 4.0, levels: [10.0, 20.0, 30.0, 40.0, 50.0],
                   region_link_m: 500000.0, max_regions: 8, max_region_stations: 200, include_tdwr: false )), // None: no mosaic
    volume: Some(( max_station_range_km: 230.0, max_stations: 4, include_tdwr: false, resolution_m: 500.0, layer_height_m: 250.0,
                   max_height_m: 12000.0, max_cells: 6000000, max_age: "15m", beam_width_deg: 0.95,
                   max_interpolation_gap_deg: 4.0, max_files: 20 )), // None: no volume grids
    wms: ( title: "ODIN NEXRAD WMS", max_cache: 268435456, max_renders: 4, max_downsample: 64.0 ),
)
```

## volumetric reflectivity and plume model

The products above are 2D projections of the volume scan data. The goal of the volumetric model is to represent
smoke plumes (and secondary pyrocumulonimbus clouds and convective storm cells) in 3D, as a basis for subsequent fire
analysis. This is developed in phases:

1. **volumetric reflectivity display** - for a user defined bounding box the relevant stations are identified (all
   stations within range), their latest volumes are resampled from polar sweeps onto a common 3D grid (using the
   4/3 earth radius beam propagation model) and merged. Cells within the cone of silence, beyond the max range and
   (not yet implemented) in blocked beams are marked as unobserved (not as zero reflectivity). The grid is displayed with a Cesium
   `VoxelPrimitive`
2. **plume objects** - 3D connected component segmentation of the reflectivity volume, using dual-pol moments to
   separate pyrometeors (low correlation coefficient) from precipitation. Each plume object is rooted at its lowest
   observed level, which together with the plume tilt provides an estimate of the source (fire) location. Plume
   tilt is compared with ambient upper air winds from [`odin_wx::profile::WindProfiles`](../odin_wx/odin_wx.md)
   (provided by [`odin_openmeteo`](../odin_openmeteo/odin_openmeteo.md) or [`odin_hrrr`](../odin_hrrr/odin_hrrr.md)),
   which is mostly unaffected by the fire above the boundary layer. Multiple stations observing the same plume from
   different directions and beam heights constrain the plume geometry
3. **spotting estimates** (later phase) - lofting height and downwind fallout regions of the plume combined with the
   wind profile, fuel models ([`odin_landfire`](../odin_landfire/odin_landfire.md)), the vegetation ember relative
   mass index (VERM, `$ODIN_ROOT/data/verm/`) and fire spread simulation ([`odin_elmfire`](../odin_elmfire/odin_elmfire.md))
4. **multi-sensor fire perimeter construction and tracking** (later phase) - a separate tracking module that fuses
   plume objects with hotspots of [`odin_orbital`](../odin_orbital/odin_orbital.md) and
   [`odin_goesr`](../odin_goesr/odin_goesr.md), [`odin_lookout`](../odin_lookout/odin_lookout.md) camera imagery and
   potentially other sources

To support the later phases the model has two representation levels:

- the **volume grid** (dense reflectivity and optional dual-pol fields with grid geometry and per station scan times)
  is mostly used for display and as input for segmentation. It is large and short lived
- the **plume object** is the compact, serializable interface for other modules (in particular the fire tracking
  module). It does not depend on `odin_nexrad` internals and contains
  - an id that is kept for the same plume across subsequent volumes (tracking)
  - the observation time interval and the contributing stations
  - the root (source) location estimate with uncertainty
  - per height layer centroid, horizontal extent, max reflectivity and correlation coefficient statistics
  - top height, volume and tilt (including the deviation from the ambient wind profile)

Fusion of different sensors requires that each source provides observations with explicit time, location
uncertainty and detection confidence - the plume object is designed accordingly so that it can be combined with
hotspots and camera derived detections without sensor specific knowledge.

### volumetric reflectivity display

Phase 1 is implemented in `odin_nexrad::volume`. Clients request a named grid ("snapshot") for a bounding box
(`computeVolume`, the "compute" button of the "volume" panel in the NEXRAD window, which asks for the name - the grid
is computed at the time cursor unless "latest showing" is set). The server

1. selects the WSR-88D stations within `max_station_range_km` of the bbox (nearest first, at most `max_stations`)
2. gets the newest volume of each station within `max_age` of the requested time (from the cache if `keep_volumes` is
   set and the station is imported, otherwise from S3)
3. samples the reflectivity sweeps of each station at the cell centers of a geographic grid (square `resolution_m`
   cells at the bbox center latitude, `layer_height_m` layers from MSL up to `max_height_m`). For each cell the
   elevation angle and slant range of the beam through it are computed with the 4/3 effective earth radius model.
   Cells within half the `beam_width_deg` of a sweep (sweeps within 0.25° are combined, e.g. split cuts) get its value,
   cells between sweeps with a gap of at most `max_interpolation_gap_deg` get the linearly interpolated dBZ value,
   all other cells are not observed
4. merges the station grids (max code) and stores the result as gzip compressed `u8` file in
   `$ODIN_ROOT/cache/odin_nexrad/volume/volume__<name>__<newest scan>__<bbox>.bin.gz` together with a JSON
   metadata file `volume__..__<bbox>.json` (the `volume` message content). These grids are transient - at most
   `max_files` are kept in the cache (oldest are purged first)

Name and date (the newest scan time of the used station volumes) identify a volume grid. If there already is a
transient or permanent grid with the same name and date it is returned without re-computation. Sequences of grids
(e.g. to follow the evolution of a plume) are computed with the same name at different times; their files sort by
date. Note that a request with a different bbox but the same name and date returns the existing grid.

Transient grids can be made permanent with the "save" button, which moves the grid and metadata files to
`$ODIN_ROOT/data/odin_nexrad/volume/` (not purged, the `permanent` flag of the volume message). "remove" deletes the
selected grid from both the cache and the data dir.

Volume grids are shared between users: all connections get the list of available transient and permanent grids
(`volumes` message, built from the metadata files) and the list is updated when a grid is added, saved or removed.
The "volume" panel shows them with name, date (newest scan), number of participating stations, max dBZ and storage
(permanent in `ODIN_ROOT/data/odin_nexrad/volume/`: '∞' or cached/temporary: '⏲'). A pending computation is shown as 
a "computing.." placeholder at the top of the list (the "compute" button is disabled until it is finished). Any number 
of grids can be shown at the same time with the "show" checkboxes (double click zooms to the grid area). The 
"volume min dBZ" and "volume opacity" sliders of the "display" panel apply to all shown grids.

Shown grids can be sliced interactively with the "volume cut side" choice (west, south, east, north, top, bottom) and
the "volume cut [%]" slider of the "display" panel, which cut away the given percentage of each grid from that side.
This is display only (it sets the `minClippingBounds`/`maxClippingBounds` of the voxel primitives, the grid data is
not re-loaded). Cuts from the top show horizontal slices at a given height, cuts from the sides vertical cross
sections. Since the display is ray-marched the cut face shows the semi-transparent interior - higher "volume
opacity" values give clearer cross sections. The "show box" checkbox of the "volume" panel shows wireframes of the
(cut) bounding boxes of all shown grids (`volume.boxColor` and `boxWidth` in `odin_nexrad_config.js`). 
Cesium renders voxels in a separate pass after all other primitives and without depth test, i.e. voxels are always 
blended over the box lines (which are more visible where the voxel opacity is low).

Grid codes are `0` (not observed), `1` (observed, no echo) and the Level II reflectivity code (dBZ = (code - 66) / 2)
otherwise, in longitude (fastest), latitude (south to north), height order. This is the memory order of Cesium
`VoxelPrimitive` ellipsoid shapes, which the client uses for display (with a single tile `VoxelProvider` and a custom
shader that maps dBZ to a configurable color ramp, a min dBZ threshold and opacity). Heights are MSL, which Cesium
interprets as ellipsoid heights (the geoid offset of up to ±100m is small compared to the layer height).

Computation of a 1°x0.8° grid at 500m/250m (177x178x48 cells) from 4 stations takes about 4sec (release build,
including downloads), the compressed file is about 0.5MB. Requests are bounded by `max_cells`, one running
computation per connection and two overall.

Not yet implemented: beam blockage by terrain (cells in blocked beams are currently treated as observed), dual-pol
fields (correlation coefficient) and time alignment of station volumes (sweeps of different stations can be several
minutes apart).

Related work: [Lareau et al. 2022](https://doi.org/10.1029/2021JD036158) track fire perimeters by searching radial
reflectivity maxima in a single low elevation sweep. ODIN uses its own implementation based on 3D segmentation of
the full volume.

## tools

```sh
nexrad_volume [--name <name>] [--resolution <m>] [--layer-height <m>] [--max-stations <n>] [--date <rfc3339>] [--cache <dir>] -- <west> <south> <east> <north>
```

computes a volume grid for a bbox and prints the used station volumes and per layer statistics (observed cells, valid
cells, max dBZ).


`list_nexrad` lists the available stations or the volumes of stations:

```sh
list_nexrad --stations                 # stations with volumes today (with positions)
list_nexrad --date 2026-11-16 KMUX     # volumes of a station for a date
list_nexrad --hours 1                  # volumes of the configured stations within the last hour
```

`nexrad_timing` shows scan interval and publication delay statistics (min/median/max) and the expected time of
the next volume. `--decode` downloads and decodes the latest volume of each station and shows its VCP, sweeps and
reflectivity encoding. `--ron <file>` writes the timings as a RON list:

```sh
nexrad_timing --hours 3 KMUX KDAX
nexrad_timing --decode KMUX
nexrad_timing --all --ron station_timings.ron
```

`nexrad_mosaic` computes the mosaics of the cached time steps of the pre-configured stations (as one region) and shows the time spent in each step and the size of
the result. Options override the `mosaic` config values:

```sh
nexrad_mosaic --simplify 500 --levels 15,25,35,45 --out /tmp/mosaic
```

All tools use the NexradConfig given by `--config` (default `norcal_nexrad.ron`) for bucket, region, stations and
station CSV if it is available.

## S3 access

The S3 functions of `odin_common::s3` (`s3` feature) are used for bucket access (anonymous): `list_s3_objects`
(paginated ListObjectsV2 with `start_after`, e.g. for incremental listings), `list_s3_prefixes` (e.g. the station
directories of a date) and `get_s3_object_bytes`. The AWS access of the `nexrad-data` crate is not used.

## running

```sh
cargo run --bin show_nexrad [-- --config <nexrad-config>]
```

starts a stand-alone server (`http://127.0.0.1:9009/nexrad` with the default `spa_server.ron`) for the given
NexradConfig (default `norcal_nexrad.ron`). Applications such as `odin_live` use the actor and service like this:

```rust,ignore
let config: NexradConfig = odin_nexrad::load_config("norcal_nexrad.ron")?;
let wms = NexradWms::new( &config); // shared between the actor actions and the service
let hnexrad = spawn_actor!( actor_system, "nexrad", NexradActor::new(
    config,
    server_init_action( hserver.clone(), "nexrad", wms.clone()),
    server_update_action( wms.clone()),   // WMS layers
    server_send_action( hserver.clone())  // client messages (odin_server::subscriptions::server_send_action)
))?;
let svc_list = svc_list.add( build_service!( let hnexrad = hnexrad.clone(), let wms = wms.clone() => NexradService::new( hnexrad, wms)));
```

## demo clip

`doc/clip/` contains the script that records the gallery video clip of odin_nexrad from a running server, using the
shared clip recording support of `odin_book/doc/clip/` (see the "Video Clips" chapter of the ODIN book for
requirements, options and recording quality):

```sh
cd odin_nexrad/doc/clip
node nexrad_clip.mjs [--scenario <file.mjs>] [--url <page-url>] [--out <file.mp4>] [--web <file.mp4>] [--port <cdp-port>] [--skip-prep]
```

- `nexrad_clip.mjs` - the action sequence. All dependencies on the `odin_nexrad.js` element structure (ids, panel
  titles, button labels, list columns) are in its "UI bindings" section, which has to be updated if the user
  interface changes
- `sacramento_storm.mjs` - the default scenario: server URL, regions, zoom view, storm area and volume name, an
  optional stored volume to show and cut, map dimming, camera views and all captions. Copy and adapt it for other
  locations and weather situations
- `norcal_storm.mjs` - the scenario of the 2026-12-21 clip (storm cell south-west of Sacramento, stored Monterrey volume)

The sequence is: (1) preparation (not recorded) - subscribe the scenario regions and show the layer until all
stations have data, (2) title, (3) dim the map with alt+'[' (scenario `dimSteps`), open the window, show the composite layer, wait for an update, toggle overview,
release all, (4) subscribe the scenario region with "subscribe all" and zoom in, (5) pick the storm area, compute
and orbit its volume, then show the stored volume, (6) cut it from the top with the "volume cut" slider and orbit it.
Waits for new station scans are cut from the recording.

Note that the clip computes a new (transient) volume on the server each time it is recorded, and that it requires a
server with volume computation configured. The stored volume of the scenario is optional - if it is not in the
volume list the computed volume is used for step (6).

## tests

`tests/test_nexrad.rs` covers config parsing (including load bound defaults), volume names, timing statistics,
reflectivity encoding and palette, station lookup (registry and CSV, TDWR), the available stations of the example
configs, product names, the store and cache rebuild. `tests/test_mosaic.rs` covers grid reduction, station blending
(including seam continuity and the tile index), smoothing, contouring, region computation and ids, mosaic input
selection (latest and history), the per-region mosaic store and mosaic restore from files with synthetic data.
`tests/test_volume.rs` covers the beam geometry, volume grids, station selection, sampling of synthetic sweeps
(nearest sweep, interpolation, sweep gaps, cone of silence), grid file names, grid and metadata files (listing,
purging, lookup by name and date, saving and removing) and the volume config.
`odin_server/tests/test_subscriptions.rs` covers the subscription map. Decoding and product computation of a real volume are
tested if `ODIN_NEXRAD_SAMPLES` points to a directory with `KMUX20261116_235440_V06`, S3 listings are tested if
`ODIN_NEXRAD_S3` is set.
