# odin_orbital

## Introduction

This is an application domain crate to support data acquisition, processing and display for satellites that revolve around the earth. 
Since those satellites move with respect to terrestrical reference systems ([geodetic](https://en.wikipedia.org/wiki/Geodetic_coordinates) or 
[ECEF](https://en.wikipedia.org/wiki/Earth-centered,_Earth-fixed_coordinate_system)) it is considerably more complex than support for
[geostationary satellites](https://en.wikipedia.org/wiki/Geostationary_orbit) (e.g. [`odin_goesr`](../odin_goesr/odin_goesr.md)). 
Its functions can broken down into:

1. orbit propagation
2. overpass ground-track/-swath computation for a given macro-area (e.g. CONUS)
3. acquisition and post-processing of satellite data products for macro-region overpasses
4. micro-service implementations for such data products (e.g. active fire hotspots)

This chain does involve several external data sources for:

- ephemeris data (input for orbit calculation)
  we currently obtain these through the external [satkit](https://docs.rs/satkit/latest/satkit/) crate from various sources 
  (not requiring authentication but periodic updates). These files are stored in `ODIN_ROOT/data/odin_orbital/satkit/`
  (see [Ephemeris Data](#ephemeris-data) below)
- orbit parameters (e.g. in form of [TLE](https://en.wikipedia.org/wiki/Two-line_element_set))
  the authorative source is [space-track.org](https://www.space-track.org/) which requires a (free) user account and updates
  for each satellite every 6-12h
- satellite/instrument specific data products (e.g. [VIIRS active fire product](https://www.earthdata.nasa.gov/data/instruments/viirs/viirs-i-band-375-m-active-fire-data)).
  We obtain [VIIRS](https://ladsweb.modaps.eosdis.nasa.gov/missions-and-measurements/viirs/) near realtime hotspot data from
  the excellent [FIRMS](https://firms.modaps.eosdis.nasa.gov/) server (this requires a (free) [map key](https://firms.modaps.eosdis.nasa.gov/usfs/api/area/)). This involves knowing the satellite ground station data processing with respective downlink/availability schedules.

The end goal is to present automatically updated data (e.g. hotspots) for user-selected regions/incident areas, broken down into
past and upcoming overpasses for that area. The user should not be concerned about obtaining and updating the input from above sources.

Although the main orbit type is a low [eccentricity](https://en.wikipedia.org/wiki/Orbital_eccentricity), high 
[inclination](https://en.wikipedia.org/wiki/Orbital_inclination) [Sun Synchonous Orbit (SSO)](https://en.wikipedia.org/wiki/Sun-synchronous_orbit)
(with typical altitude of ~800km and orbital periods around 100 min) the `odin_orbital` crate strives to be generic with respect to supported
orbits to accommodate inclusion of future commercial satellite systems.

To propagate (fly out) orbit trajectories `odin_orbital` uses the 3rd party [satkit](https://docs.rs/satkit/latest/satkit/) crate, which
in turn uses the [SGP4](https://en.wikipedia.org/wiki/Simplified_perturbations_models) perturbation model to calculate trajectory points.
While this model has only about 1km accuracy for up-to-date TLEs this is enough for our purposes, which does not require exact positions at given time points but only [ground tracks](https://oer.pressbooks.pub/lynnanegeorge/chapter/chapter-9-ground-tracks/) with a spatial 
resolution ≪ swath width and a temporal resolution ≪ overpass duration. A typical SSO satellite moves at about 7500m/sec (0.13 sec per 1km), 
which results in overpasses over full CONUS in < 10min. SGP4 is efficient enough to calculate several days of orbits in < 10sec on
commodity hardware.

Apart from orbital parameters we also have to consider the satellite *instrument* in use, which we abstract in terms of a *maximum scan angle*
of the instrument that defines the [*swath*](https://natural-resources.canada.ca/maps-tools-publications/satellite-elevation-air-photos/satellite-characteristics-orbits-swaths) (field-of-vision) of a satellite. This can be anything from a 3000km wide swath for a 
["whisk broom"](https://www.nv5geospatialsoftware.com/Learn/Blogs/Blog-Details/push-broom-and-whisk-broom-sensors) sensor (e.g. 
[JPSS VIIRS](https://ladsweb.modaps.eosdis.nasa.gov/missions-and-measurements/viirs/)) down to a narrow 180km swath for a "push broom" sensor 
(e.g. [Landsat OLI](https://landsat.gsfc.nasa.gov/satellites/landsat-8/spacecraft-instruments/operational-land-imager/)).


## Main Constructs and Algorithms

The primary functions provided by `odin_orbital`  can be partitioned into 

1. overpass-computation
2. payload data acquisition 

Apart from that (1) does provide input for (2) in form of overpass times both steps are independent. The `odin_orbital` crate
tries to be generic in terms of payload data types. Active fire products providing "hotspots" are only one example of such payload data.

Since they are normally used to determine when to obtain payload data the types associated with overpasses do not typically show in 
applications. The main underlying data type is `Overpass` which captures the ground track and start-/end-times of a satellite trajectory
over a configured macro-region (e.g. CONUS). Instances are computed by an `OverpassCalculator`, which in turn uses a `TleStore` implementation
(of which the main impl currently is the `SpaceTrackTleStore` retrieving [TLEs](https://en.wikipedia.org/wiki/Two-line_element_set) from [space-track.org](https://www.space-track.org/)) to obtain basic orbital parameters for a given satellite.

The `OverpassCalculator` first obtains TLEs based on configured `OrbitalSatelliteInfos`, computes 

- `OrbitInfos` with actual orbit data such as orbital period, perigee/apogee times, average height and 
  [orbital nodes](https://en.wikipedia.org/wiki/Orbital_node) for those TLEs, and
- `OverpassConstraints` derived from the configured macro-region and `OrbitalSatelliteInfos`
  
and finally uses `TLEs`,`OverpassConstraints` and `OrbitInfos` to compute the `Overpass` objects by propagating orbits with the external 
[`satkit`](https://docs.rs/satkit/latest/satkit/) crate by means of its [SGP4](https://en.wikipedia.org/wiki/Simplified_perturbations_models) implementation. Both `OrbitInfo` and `OverpassConstraints` are internal objects that are only used for efficient overpass computation.

<img src="../img/macro-region-alg.svg" class="mono right" width="30%">

The basic algorithm to detect relevant overpasses is to check if the ground point or any of the swath end points of a trajectory time step 
are within the open polyhedron that is formed by the earth center and the planes that are defined by the macro-region vertices (which therefore
have to form a convex spherical polygon). This is an efficient operation using cartesian coordinates (ECEF) and precalculated polyhedron normal
vectors, which is crucial for being able to obtain overpasses over large areas (such as CONUS) and several days. Should the region of interest be small with respect to the average swath width then additional test points along the (ground track orthogonal) scan line can be added to prevent
that we miss overpasses due to small regions being entirely within one side of the swath.

Once we have the observation times of the computed `Overpass` objects we can obtain and post-process the payload data we are ultimately
interested in by retrieving respective data products for the given satellite/instrument combinations (e.g. NOAA-21/VIIRS). This step is
independent of orbit/overpass calculation - it merely uses the computed overpass end times and knowledge about the satellite specific 
downlink/data processing to schedule retrieval of such data products and then translates the raw data into our internal formats 
(e.g. `Hotspot`).

The first class of payload data that is supported by `odin_orbital` are active fire products with so called "hotspots" - geographic
areas for which data post processing yields a s significant risk of active fires. The size of such hotspot "footprints" varies depending
on satellite height, instrument and distance from ground track. For the JPSS/[VIIRS](https://ladsweb.modaps.eosdis.nasa.gov/missions-and-measurements/viirs/) combination the footprint is a rectangle with ~400m side length. For Landsat/OLI the spatial resolution
is about 30m (due to a much more narrow swath). For larger footprints such as VIIRS it is also of interest to show the orientation of
the rectangle as an indicator of fire fronts (represented by consecutive hotspots along and between scan lines). 

Footprint orientation can be calculated based on the ground track trajectories stored in `Overpass` objects by first computing the
nearest ground track point for a given hotspot, and then using the [law of haversines](https://en.wikipedia.org/wiki/Haversine_formula) to compute the bearing from the hotspot to the ground track point.

The main data type for active fire detection is `Hotspot`, which in addition to the geographic position also stores quantifications
such as *brightness*, *fire radiative power* (representing rate of outgoing thermal radiative energy) and the footprint area mentioned above.

The main types that are used in applications - and tie together all the objects listed above - are

- `OrbitalHotspotActor` - the [actor](../odin_actor/odin_actor.md) type producing overpass and hotspot data
- `OrbitalHotspotService` - the `SpaService` that uses `OrbitalHotspotActor` instances to push their data to clients through a
  [`SpaServer`](../odin_server/odin_server.md)

The `OrbitalHotspotActor` provides collections of `Overpass` and `HotspotList` objects. It is connected to other actors such
as the [`odin_server::SpaServer`](../odin_server/odin_server.md) through three [action slots](../../odin_action/odin_action.md):

- init action - to announce initial availability of (past) overpasses and hotspot data sets
- overpass action - to distribute new (upcoming) overpasses
- hotspot action - to distribute new (past) hotspot data sets

In addition to these outgoing connection points the `OrbitalHotspotActor` also processes incoming `ExecSnapshotAction` messages
by executing their [DynDataRefAction](../odin_action/odin_action.md) with (immutable) references to computed overpasses and hotspots.

```
                       ┌───────────────────────────────────────────────────────┐
  ./configs/           │               OrbitalHotspotActor<T,I>                │
    noaa-21_viirs.ron ─┼► sat_info                                             │
            conus.ron ─┼► region                                               │
                       │                                                       │
                       │ ┌───────────────────────┐                             │
                       │ │OverpassCalculator     │                             │
                       │ │                       │                             │
 ODIN_ROOT/config/...  │ │   T:TleStore          ┼──── Overpass ──┐            │
       spacetrack.ron ─┼─┼─► SpaceTrackTleStore  │                │            │
                       │ │                       │                │            │
                       │ │   OverpassConstraints │       ┌────────▼─────────┐  │
                       │ │                       │       │HotspotActorData  │  │
                       │ │   OrbitInfo[]         │       │                  │  │
                       │ └───────────┬───────────┘       │  upcoming[]      │  │
                       │             │overpass-end       │  completed[]     │  │
                       │             │                   └────────▲──────┬──┘  │
                       │ ┌───────────▼───────────┐                │      │     │
ODIN_ROOT/configs/...  │ │I:HotspotImporter      │                │      │     │
            firms.ron ─┼─► ViirsHotspotImporter  ┼──── Hotspot[] ─┘      │     │
                       │ └───────────────────────┘                       │     │
                       │                                                 │     │
                       │        ┌─────────────────┬──────────────────────┤     │
                       │  ┌─────▼─────┐   ┌───────▼───────┐   ┌──────────▼───┐ │
                       │  │init_action│   │overpass_action│   │hotspot_action│ │
                       │  └───────────┘   └───────────────┘   └──────────────┘ │
                       └───────────────────────────────────────────────────────┘
```

This actor is autonomous in that it knows when to compute new overpasses and - for completed overpasses - to retrieve payload data so
that it can compute respective hotspot sets.

There is one `OrbitalHotspotActor` instance for each satellite.

The `OrbitalHotspotService` is a fairly common `odin_server::SpaService` micro-service that links a number of `OrbitalHotspotActors` to a
single [`SpaServer`](../odin_server/odin_server.md), which then serves both the overpass- and hotspot- data (as JSON) plus the associated [JS module](../odin_server/client.md) assets to process and display this data.

Since hotspot data size depends on the fire activity it can get large. Consequently, both overpasses and hotspots are directly stored
as files in the `ODIN_ROOT/cache/odin_orbital/` directory (see [odin_build](../odin_build/odin_build.md)) and only annonced on the websocket.
Old files in this directory are removed by [odin_scrub](../odin_scrub/odin_scrub.md) - the respective scrubber matcher should keep
files for at least the maximum `back_days` (plus one) of all configured satellites. Since overpass and hotspot filenames start with the
satellite id (e.g. `37849_..`) this can also be configured per satellite.
It is up to the JS module to fetch these data files when the user wants to display available data. Apart from such on-demand retrieval
(using JS [`Promises`](https://developer.mozilla.org/en-US/docs/Web/JavaScript/Reference/Global_Objects/Promise)) the JS module
also supports interactive selection/entry of incident areas (as geographic rectangles) which are then used to filter overpasses
that cover them. This is done (on the client) by computing overpasses for which at least one area vertex is within the swath (has a 
distance to the closest groung track point < swath-width/2).


## How to use `odin_orbital` actors

### `OverpassActor`

Overpass computation is independent of data products (it only depends on TLEs, the macro region and the instrument scan angle),
which is why it is factored out into a per-satellite `OverpassActor` that is the upstream of data product actors such as the
`OrbitalHotspotActor` or the (upcoming) `OrbitalMosaicActor`. This separates the data sources (space-track.org for TLEs,
FIRMS/STAC for data products) and lets product actors serve several satellites (e.g. sharing a download queue).

The `OverpassActor` keeps an `OverpassStore` with completed (oldest first, at most `max_completed`) and upcoming overpasses. It
wakes up shortly after the next upcoming overpass has ended, moves all ended overpasses into the completed list, computes new
upcoming overpasses and then executes its update action with an `OverpassUpdate` (newly completed and newly computed upcoming
overpasses). Its init action is executed once the initial overpasses are computed. Subscribers that start later can obtain the
current store with an `ExecOverpassSnapshotAction` message. Overpasses are shared as `Arc<Overpass>` (they include the full
ground track) and are identified by `(sat_id, start)`. If the initial TLE retrieval fails, the actor reports this on the console
and retries every 10 minutes.

```shell
$> cargo run --example monitor_overpasses -- sentinel-2a_msi.ron sentinel-2b_msi.ron noaa-20_viirs.ron
```

### `OrbitalHotspotActor`

The `OrbitalHotspotActor` imports hotspots (through a `HotspotImporter` such as the FIRMS based `ViirsHotspotImporter`)
for the completed overpasses of a single satellite. It does not compute overpasses itself - it gets them from the
`OverpassActor` of the same satellite (initial `SetOverpasses` and subsequent `AddOverpasses` messages). Once an overpass
is completed the actor schedules a retrieval at the importer specific download time, retrying every 10 min for up to one
hour (unless the next overpass is imminent, in which case its retrieval also covers the previous one).

The main application pattern is to instantiate `OverpassActor`s and data product actors so that their

- init actions inform a `SpaServer` actor about initial data availability, and
- update actions broadcast changes as JSON messages to connected clients (processing them with the `odin_orbital.js`
  JS module)

The micro services are split along the same lines: the `OrbitalOverpassService` is the base service (satellites,
overpasses, `odin_orbital.js` module and the `orbital-data/` route for cached files), the `OrbitalHotspotService` only
sends hotspots. Since the `odin_orbital.js` JS module supports user specified sub-regions (e.g. for incident areas) this
pattern normally also involves a single [`odin_share::SharedStoreActor`](../odin_share/odin_share.md) so that such areas
can be shared with other users.

```
                OrbitalSatelliteInfo configs                shared_items.json data
                             │                                       │
                             ▼                                       ▼
                    ┌─────────────────┐                     ┌─────────────────┐
                    │ OverpassActor N ├─┐                   │SharedStoreActor │
                    └─┬──────┬────────┘ │                   └────────▲────────┘
          overpasses  │      └──────────┘                            │
          ┌───────────▼───────────┐    │ overpasses                  │
          │ OrbitalHotspotActor N ├─┐  │                             │
          └─┬─────────────────────┘ │  │                             │
            └───────────┬───────────┘  │                             │
                        │ hotspots     │                             │
                    ┌───▼──────────────▼─────────────────────────────▼──┐
                    │ SpaServerActor                                    │
   Server config ──►│   OrbitalOverpassService  OrbitalHotspotService   │
                    │   ShareService            ...                     │
                    └─────────────────────────┬─────────────────────────┘
                                              │                    server
  ────────────────────────────────────────────┼────────────────────────────
                                              │                    clients
                                      ┌───────▼───────┐
                                      │odin_orbital.js│
                                      └───────────────┘
```

The `spawn_orbital_actors(..)` convenience function creates and connects the `OverpassActor`s and data product actors for the
configured satellites (hotspot actors only for instruments with hotspot importers) and returns an `OrbitalActors` object,
whose `add_services(..)` method adds the respective micro services. An example can be found in `src/bin/show_orbiters.rs`
(which also doubles as a test tool for new satellites):

```rust
run_actor_system!( actor_system => {
    // we need to pre-instantiate a server handle since it is used as input for the other actors
    let pre_server = PreActorHandle::new( &actor_system, "server", 64);

    // spawn a shared store actor so that we can share areas of interest with other users
    let hshare = spawn_server_share_actor(&mut actor_system, "share", pre_server.to_actor_handle(), default_shared_items(), false)?;

    // the macro region to calculate overpasses for and the hotspot data source config
    let region = load_region_config( &ARGS.region)?;
    let data = load_config( &ARGS.data)?;

    // spawn the overpass and data product actors feeding into a single SpaServer actor
    let sats: Vec<&str> = ARGS.sat_infos.iter().map(|s| s.as_str()).collect();
    let orbital_actors = spawn_orbital_actors( &mut actor_system, pre_server.to_actor_handle(), region, data, &sats)?;

    // and finally spawn the SpaServer actor with the orbital micro services
    let hserver = spawn_pre_actor!( actor_system, pre_server, SpaServer::new(
        odin_server::load_config("spa_server.ron")?,
        "orbiters",
        orbital_actors.add_services( SpaServiceList::new())
            .add( build_service!( let hshare = hshare.clone() => ShareService::new( "odin_share_schema.js", hshare)) )
    ))?;

    Ok(())
});
```

## True Color Mosaics

`odin_orbital` can build true color mosaics of high resolution (10-30m) satellite overpasses, starting with
[Sentinel-2](https://sentiwiki.copernicus.eu/web/s2-mission) MSI. The functions are split into sensor independent modules
(so that we can add Landsat 8/9 later) and sensor specific ones:

- `stac` - a minimal [STAC](https://stacspec.org) API search client to find the data products (tiles) of an overpass
- `mosaic` - import of (UTM projected, 8 bit RGB, nodata=0) tiles and mosaic construction
- `sentinel2` - Sentinel-2 specific data sources and STAC search parameters

### Data Source

We use the Level-2A true color images (`TCI.tif`, 10980x10980 pixels, 10m resolution) of the public
`s3://sentinel-cogs/sentinel-s2-l2a-cogs/` AWS bucket (no credentials required), which are already Cloud Optimized GeoTIFFs.
They are cataloged by the [Earth Search](https://earth-search.aws.element84.com/v1) STAC API (collection `sentinel-2-l2a`,
asset `visual`). A search for the overpass time window and the satellite platform (e.g. `sentinel-2b`) returns the actual
tiles of an overpass, including partial tiles at the swath edges. This is more accurate than predicting tiles with the
[Sentinel-2 tiling grid](https://hls.gsfc.nasa.gov/products-description/tiling-system/) kd-tree (`copernicus.rs`), which
does not know about partial tiles and needs a ~225km search radius to cover all swath edge tiles. Tiles are usually
available 3-7 hours after acquisition.

### Mosaic Structure

Each overpass is stored in its own directory (e.g. `<cache-dir>/sentinel2/S2B_2026-11-19_1808/`) that contains:

- the imported tiles as lossy WEBP compressed RGBA COGs (`<stac-item-id>.tif`). The alpha band is computed from the nodata
  value of the source. We cannot use a mask band (which would be the standard for lossy compression) since the GDAL GTI driver
  ignores mask bands of tiles it has to reproject, i.e. the invalid area of a tile would hide overlapping neighbor tiles
- `mosaic_<version>.gti.gpkg` - a [GDAL Raster Tile Index](https://gdal.org/en/stable/drivers/raster/gti.html) in EPSG:4326 that
  combines all tiles regardless of their UTM zone (tiles are reprojected on the fly). Its overview levels 0-3 (factor 2-16)
  are computed from the tile overviews
- `overview_<version>.tif` - a low resolution (factor 32) mosaic plus its internal overviews, which are used for the coarser GTI
  overview levels so that requests for large areas do not have to open all tiles

The GTI can be used as the dataset of a WMS layer with `WmsStyleConfig::Rgba` style. Mosaics are rebuilt with increasing
versions when new tiles arrive, i.e. ongoing WMS requests can still use the previous version until it is removed.

### `OrbitalMosaicActor`

The `OrbitalMosaicActor` builds and publishes mosaics for the completed overpasses of all satellites of a `MosaicSource`
(the sensor specific part - `Sentinel2MosaicSource` for Sentinel-2A/B/C). It is a downstream actor of the respective
`OverpassActor`s and ignores overpasses that can't have data (night time overpasses of passive optical instruments).

Since tiles become available over several hours, possibly out of order, mosaics are published early and then updated:

- polling for tiles starts `initial_delay` after the overpass end and is repeated every `poll_interval`
- new tiles are imported and the mosaic is rebuilt (new version)
- a mosaic is published once it has `min_tile_fraction` of the expected tiles (or at the end of polling), after that each
  new version is re-published
- polling stops once the mosaic has `complete_tile_fraction` of the expected tiles and `quiet_polls` consecutive polls
  did not find new tiles, or `max_poll_duration` after the overpass end
- mosaics (WMS layer and directory) are removed `max_age` after the overpass end

The expected number of tiles is estimated by sampling the swath (or its intersection with the optional `bbox`) with the
Sentinel-2 tiling kd-tree, which gives ~96% of the tiles found by the STAC search (it misses tiles that only overlap by a
sliver). Imports run sequentially in a background task (one overpass at a time with concurrent tile imports) so that the
actor stays responsive. Existing mosaics are re-used after a restart.

The configuration (`sentinel2_mosaic.ron`) has an optional `bbox` area of interest - without it whole overpasses are
imported (~15GB download / ~2GB storage per CONUS overpass, i.e. 20-40GB of storage with `max_age: "24h"`).

The actor is created by `spawn_orbital_actors(..)` if a `OrbitalMosaicConfig` is provided. The `OrbitalMosaicService` serves
the mosaics as layers of the `<app>/orbital/wms` WMS endpoint and sends `mosaics` (snapshot) and `mosaicUpdate`
(`{updated,removed}`) websocket messages, which include the satellite and overpass start time of each mosaic. The
"completed overpasses" list of the `odin_orbital.js` UI has an `img` column that shows a checkbox for overpasses with
available mosaics ('-' otherwise). Checked mosaics are displayed above the base map and automatically reloaded when
a new version is published.

### Tool

```shell
$> get_overpass --date 2026-11-20T00:00:00Z -p 1 -f 0 sentinel-2b_msi.ron   # computes <cache-dir>/S2B_MSI_<date>.ron overpasses
$> get_s2_mosaic [--bbox w,s,e,n] [-o <root-dir>] [-q <quality>] [-j <jobs>] [--list] [--kdtree] <overpass.ron>
```

`--bbox` restricts retrieval to an area of interest, `--list` only lists the tiles of the overpass and `--kdtree` compares
them with the kd-tree prediction. Already imported tiles are skipped, i.e. interrupted imports can be resumed.

### Data Volume

Example: the S2B overpass of 2026-11-19 18:08 UTC (Mexico to Canada through AZ/UT/WY/MT, 155 tiles):

| | |
|---|---|
| download (TCI COGs, DEFLATE) | 14.8 GB (up to ~370 MB per full desert tile, a few MB for cloud/snow or partial tiles) |
| stored (WEBP q85 RGBA COGs) | 2.0 GB (~1/7.5 of the download) |
| import time (4 jobs) | ~10 min (~25 MB/s, conversion takes ~5 s per full tile) |
| mosaic build (GTI + overview) | 4.5 s, overview 2.3 MB |
| WMS tile request (any zoom level) | ~0.1 s |

CONUS sees 3-5 Sentinel-2 overpasses with ~400-750 tiles per day, i.e. about 40-70 GB of downloads and 5-10 GB of storage.

## Ephemeris Data

Orbit propagation and coordinate frame transformations require a number of [satkit](https://docs.rs/satkit/latest/satkit/) data
files: a JPL ephemeris (~100MB), gravity models, Earth Orientation Parameters (EOP) and space weather data. These are not transient
cache data and hence are stored in `ODIN_ROOT/data/odin_orbital/satkit/` (outside of the cache dir that is cleaned up by
[odin_scrub](../odin_scrub/odin_scrub.md)).

The files can be explicitly retrieved or updated with the `get_ephemeris` tool:

```shell
$> cargo run --bin get_ephemeris [-- [--force] [--dir <path>]]
```

Static files (ephemeris, gravity models) are only downloaded if they are missing, regularly updated files (EOP, space weather) are
refreshed according to their publication cadence. `--force` re-fetches all files, `--dir` stores files in an alternative directory.

When `odin_orbital` is initialized it automatically retrieves the files if there is no ephemeris yet, and it updates them if the last
update was more than a day ago. This can be suppressed by setting the `ODIN_SKIP_SATKIT_INIT=1` environment variable.
