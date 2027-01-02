# odin_orbital

## Introduction

This is an application domain crate to support data acquisition, processing and display for satellites that revolve around the earth. 
Since those satellites move with respect to terrestrical reference systems ([geodetic](https://en.wikipedia.org/wiki/Geodetic_coordinates) or 
[ECEF](https://en.wikipedia.org/wiki/Earth-centered,_Earth-fixed_coordinate_system)) it is considerably more complex than support for
[geostationary satellites](https://en.wikipedia.org/wiki/Geostationary_orbit) (e.g. [`odin_goesr`](../odin_goesr/odin_goesr.md)). 
Its functions can be broken down into:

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

### Hotspot Clusters

Hotspots of high resolution instruments (Landsat OLI 30m, Sentinel-2 MSI 20m, i.e. pixel footprints ≤
`MAX_CLUSTER_PIXEL_SIZE` = 100m) have a `cluster` attribute with the number of pixels in their cluster, which is computed
when a `HotspotList` is created (`compute_hotspot_clusters(..)`). Clusters are connected components of pixels whose centers
are within 1.5 pixel sizes (`CLUSTER_DIST_FACTOR`, which includes diagonal neighbors). Low resolution hotspots (VIIRS,
MODIS) are not clustered since single pixels can be real (early) detections.

Due to their latency (3-5h) high resolution hotspots are not suitable for early fire detection - their main use is fire
perimeter snapshots of larger fires, esp. in remote areas. Isolated pixels and small clusters on the other hand are mostly
reflections (rooftops, solar farms, specular surfaces). Measured on 2026-11-29 overpasses (S2C 15:39 UTC, Landsat 8
17:58 UTC, Landsat 9 15:31 UTC) about 30% of the hotspots were isolated pixels, and a minimum cluster size of 3 hides about
55% of the S2C hotspots. Since reflections of larger structures (solar farms) also form clusters this is complemented by
the persistence test of `Sentinel2HotspotImporter`.

The "hot" column of completed overpasses shows the number of high-confidence / total hotspots, or "no data" if the
import of the overpass is complete but did not find any input data (e.g. no Sentinel-2 tiles because the pass was not
acquired), as opposed to "0/0" for processed data without hotspots. This requires importers that report their progress
(Sentinel-2, Sentinel-3), FIRMS overpasses without hotspots always show "0/0".

The cluster filter only affects the display: all hotspots are stored. The "Orbiting Satellites" window has a "cluster"
choice to select the minimum cluster size of displayed hotspots ("all", "≥2", ..), which also applies to the hotspot list
and the hotspot counts of completed overpasses. Selectable sizes and the default are configured in
`odin_orbital_config.js`:

```javascript
    cluster: {
        sizes: [1, 2, 3, 4, 5, 10], // selectable minimum cluster sizes (1: show all pixels)
        minSize: 3,                 // default minimum cluster size of displayed hotspots
    },
```

Hotspots without `cluster` attribute (low resolution instruments, files written before clusters were added) are always
shown.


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

Retrievals run in a separate task that owns the importer and a copy of the completed overpasses (reporting back with an
internal `RetrievalDone` message), i.e. the actor still serves snapshot requests of new clients while a retrieval is
running - which can take a long time for importers that process raw data such as Sentinel-2 tiles.

On startup the actor restores hotspot lists from previous runs (the `<sat-id>__<date>__<duration>__hotspots.json` files in
the cache dir) if the importer accepts them (`HotspotImporter::restore`). The stored lists include the import status
(`complete`, `progress`) so that importers don't re-process overpasses with complete lists. Lists that were stored
without status are restored as incomplete. Importers that import all completed overpasses on startup before they
announce data (`HotspotImporter::import_initially`, e.g. FIRMS) don't restore cached lists, importers that process each
overpass separately (Sentinel-2/3) announce restored lists right away and process the remaining overpasses in normally
scheduled retrievals.

The main application pattern is to instantiate `OverpassActor`s and data product actors so that their

- init actions inform a `SpaServer` actor about initial data availability, and
- update actions broadcast changes as JSON messages to connected clients (processing them with the `odin_orbital.js`
  JS module)

The micro services are split along the same lines: the `OrbitalOverpassService` is the base service (satellites,
overpasses, `odin_orbital.js` module and the `orbital-data/` route for cached files), the `OrbitalHotspotService` only
sends hotspots. Since the `odin_orbital.js` JS module supports user specified sub-regions (e.g. for incident areas) this
pattern normally also involves a [`odin_share::SharedStore`](../odin_share/odin_share.md) (accessed through the `ShareService`)
so that such areas can be shared with other users.

```
                OrbitalSatelliteInfo configs                 shared_items.db
                             │                                       │
                             ▼                                       ▼
                    ┌─────────────────┐                     ┌─────────────────┐
                    │ OverpassActor N ├─┐                   │   SharedStore   │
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
    let pre_server = PreActorHandle::with_bounds( &actor_system, "server", server_channel_bounds());

    // open the shared item store so that we can share areas of interest with other users
    let shared_store = SharedStore::open( &odin_share::load_config( "shared_store.ron")?).await?;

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
            .add( build_service!( let shared_store = shared_store.clone() => ShareService::new( shared_store)) )
    ))?;

    Ok(())
});
```

## Sentinel-2 Data

[Sentinel-2](https://sentiwiki.copernicus.eu/web/s2-mission) MSI data is distributed as tiles of the 110x110km
[Sentinel-2 tiling grid](https://hls.gsfc.nasa.gov/products-description/tiling-system/) (MGRS, UTM projected) in two
processing levels:

- **Level-1C** (L1C) - top-of-atmosphere (TOA) reflectance, 13 spectral bands (10/20/60m) plus a true color image (`TCI`)
- **Level-2A** (L2A) - bottom-of-atmosphere (atmospherically corrected) reflectance, derived from L1C, plus a scene
  classification layer (`SCL`)

True color mosaics and hotspot detection are only the first products we compute from this data - more will follow, and
some users will have their own access to the Copernicus Data Space. Data retrieval is therefore treated as a common,
product independent layer with interchangeable sources.

### Data Sources

| | AWS Earth Search (STAC) | AWS Open Data S3 (direct) | Copernicus Data Space (CDSE) |
|---|---|---|---|
| catalog | [Earth Search](https://earth-search.aws.element84.com/v1) STAC API (`sentinel-2-l1c`, `sentinel-2-l2a`, `sentinel-2-c1-l2a`) | none - deterministic paths `s3://sentinel-s2-l1c/tiles/{zone}/{band}/{sq}/{yyyy}/{m}/{d}/{seq}/` | public [OData catalog](https://catalogue.dataspace.copernicus.eu/odata/v1) (also STAC) |
| data | L2A COGs (`s3://sentinel-cogs`, us-west-2), L1C JPEG2000 (refers to the direct S3 bucket) | L1C JPEG2000 per band (`sentinel-s2-l1c`, eu-central-1) | L1C/L2A SAFE products (JPEG2000) via `eodata` S3 |
| access | anonymous | anonymous | free account, S3 keys, download quotas |
| per tile metadata | STAC item properties | `tileInfo.json` (timestamp, data/cloud coverage, product name) | catalog properties |
| tile discovery | search by time window, platform and bbox - complete incl. swath edge tiles | probe/list predicted tiles (swath sampling with kd-tree) | catalog query - complete incl. swath edge tiles |
| L1C latency (sensing to available) | same as L2A (see below) | median ~2.8h | ~0.25h earlier than AWS |

#### Measured Latencies

Based on 200 CONUS tiles (2026-11-20 to 2026-11-27, processing baseline 05.13), using the ESA product generation time,
the STAC `created` time and S3 object modification times (S3 and CDSE values from spot checks of 10 tiles and 1 tile):

| step | median | range |
|---|---|---|
| sensing -> L1C generated (ESA) | 1.7h | 1.5 - 3.4h |
| sensing -> L2A generated (ESA) | 2.9h | 1.8 - 4.9h |
| L1C generated -> L2A generated | 1.2h | 0.25 - 1.5h |
| L1C `B12.jp2` on S3 -> L2A `B12.tif` on S3 | 53min | 49 - 64min |
| sensing -> Earth Search STAC item (L1C *and* L2A) | 4.0h | 2.7 - 6.5h |
| L1C STAC item -> L2A STAC item | 0 | 0 |

Example tile 11SKR (S2C, 2026-11-26): sensing 18:47, ESA L1C 20:26 / L2A 21:19, CDSE published L1C 21:19 / L2A 22:06,
AWS S3 L1C 21:35 / L2A 22:25, STAC L1C and L2A items 22:25.

Earth Search creates the L1C and L2A items at the same time, i.e. *after* the L2A product is available. Using L1C through
STAC therefore has no latency advantage - the ~1h gain is only realized by accessing the L1C S3 bucket directly (or CDSE).
With a total sensing-to-availability latency of < 5h this is significant.

### Decision: L1C

We use **L1C** as the primary data level and retrieve tiles directly from the AWS `sentinel-s2-l1c` bucket (free) or from
CDSE (with user credentials), using the same processing for both:

- **latency** - L1C is available ~1h earlier (see above)
- **algorithms** - active fire detection algorithms are calibrated on TOA reflectance (L1C), atmospheric correction
  changes the reflectances these thresholds are based on. Specifically the AFD-S2 multi-criteria algorithm
  ([Hu, Ban & Nascetti 2021](https://doi.org/10.1016/j.jag.2021.102347)) uses L1C B4, B11 and B12 at 20m
- **volume** - L1C JPEG2000 bands are about half the size of the L2A COGs (B12/B11/B8A of a full tile: 22-25MB each vs.
  ~46MB, the 10m B4 is ~93MB). The L1C `TCI.jp2` is ~20-135MB for a full tile vs. up to 370MB for the L2A `TCI.tif` COG
- **partial reads** - although not COGs, the L1C JPEG2000 files are internally tiled (512x512 blocks for 20m bands,
  1024x1024 for 10m bands, i.e. the same 10.24km grid) and have 4 resolution levels. GDAL (`/vsis3/`, JP2OpenJPEG)
  reads an aligned block with HTTP range requests (B11 of 11SLB: 0.26MB of 28.6MB, ~1/121 of the file). Unaligned
  windows are expensive (a 572x572 window touches 9 blocks: 2.1MB). Reduced resolution reads do *not* save bandwidth
  (reading B4 at 20m still downloads the whole file), only spatial windows do. Moreover, reduced resolution reads
  (which decode JPEG2000 wavelet resolution levels) produce **wrong values** for S2 L1C files (e.g. DN 1093 instead of
  6973 for a cloud pixel in a 2x reduced B04 block), i.e. data has to be read at native resolution and aggregated
  explicitly (`aggregate(..)`). Reduced resolution reads are only usable for visualization. Block reads are latency bound (~1.3s
  per block from the US west coast), whereas downloading a whole file is much faster than reading it through range
  requests (28.6MB: 2.7s with plain HTTP vs. 15s through GDAL), i.e. we download whole files if most blocks are needed
- **same files on all paths** - CDSE SAFE products contain the same JPEG2000 band files, i.e. readers and processing
  can be shared between the free (AWS) and the credentialed (CDSE) path

Consequences:

- **tile discovery** - without STAC we predict the tiles of an overpass by sampling its swath with the tiling grid kd-tree
  (`copernicus.rs`). Since probing non-existing tiles is cheap (one S3 `ListObjectsV2` per tile and poll) the swath margin
  can be generous to avoid missing swath edge tiles. Alternatively, the public CDSE catalog lists all tiles of an
  overpass before they are available on AWS, which can be used as the expected tile set for both paths. For the S2C
  overpass of 2026-11-26 18:49 UTC (CONUS) the CDSE catalog (2s query), the AWS lookup and the Earth Search STAC search
  all found the same 129 tiles (135 tile parts). Swath prediction with a 30km margin produced 152 candidates (all 129
  found, 23 non-existing), with the previous one sample step (10km) margin it missed 3 swath edge tiles
- **sequence numbers** - a tile can have several `{seq}` directories for the *same* overpass, which are different datastrips
  that each cover part of the tile (e.g. 11SMC on 2026-11-26: seq 0 with 55.8% and seq 1 with 15.6% data coverage). A
  single list request on the date prefix returns all of them, the `tileInfo.json` timestamp associates them with the overpass
- **STAC** remains useful as a late reconciliation pass (to pick up tiles the prediction missed) and for L2A based products
- **true color** - L1C TCI images are not atmospherically corrected (hazier than L2A TCI), which is compensated by a tone correction during mosaic import (see [True Color Mosaics](#true-color-mosaics))

Surface reflectance products that need L2A (e.g. based on `SCL`) can still use the Earth Search / `sentinel-cogs` path.

### L1C Data Layer (`sentinel2_l1c`)

The product independent L1C layer consists of:

- **tile discovery** - `get_cdse_overpass_tiles(..)` queries the public CDSE OData catalog for all L1C products of the
  satellite whose datatake started up to 85min before the overpass start (`ContentDate` is the datatake start, which can
  be well before a regional overpass) and that intersect the swath (or an area of interest). The fallback is
  `get_swath_tiles_with_margin(..)` with the tiling grid kd-tree
- **tile lookup** - an `L1cSource` resolves tile ids into the available `L1cTile`s of an overpass (all datastrips, with
  data/cloud coverage and product name). Tiles are matched by sensing time and satellite (product name prefix) - S2A
  (extended campaign) passes the same tiles ~10min after S2B on the adjacent orbit. The source also provides access to band files, either as GDAL VSI paths (for block reads with
  `read_blocks(..)`) or as whole file downloads (held in `/vsimem/` by `MemBand`). `AwsL1cSource` uses the anonymous
  `sentinel-s2-l1c` bucket, a CDSE source can be added by implementing the same trait (`eodata` S3 endpoint with user
  credentials)
- **reflectance** - `L1cTile::reflectance(dn)` converts DN values into TOA reflectance, taking the -1000 DN offset of
  processing baselines >= 04.00 into account (DN 0 is nodata, 65535 saturated). Per pixel conversions have to use
  `L1cTile::reflectance_fn()`, which determines the offset only once (parsing the product name for each pixel made the
  hotspot actor CPU bound)

The `get_s2_l1c` tool lists the tiles of an overpass and compares tile discovery methods:

```shell
$> get_s2_l1c [--bbox w,s,e,n] [--margin <km>] [--no-cdse] [-l] [--band B12] <overpass.ron>
```

## Sentinel-2 Active Fire Detection

The `sentinel2_fire` module detects active fires (hotspots) in L1C tiles at 20m resolution. Since MSI has no thermal
or mid-wave infrared bands detection is based on the short wave infrared (B12: 2.19µm, B11: 1.61µm) signal of flaming
fires, relative to NIR (B8A) and red (B4). This means daytime only, no fire radiative power or brightness temperature,
and smoldering fires are mostly not detected. On the other hand, 20m pixels can map fire lines.

### Algorithms

The algorithm is selected per pixel based on its biome (from the RESOLVE Ecoregions 2017 map, see below):

| biome (RESOLVE `BIOME_NUM`) | algorithm | B12 screening threshold |
|---|---|---|
| 1 Tropical & Subtropical Moist Broadleaf Forests | AFD-S2 | 0.068 |
| 2 Tropical & Subtropical Dry Broadleaf Forests | AFD-S2 | 0.076 |
| 5 Temperate Conifer Forests | AFD-S2 | 0.393 |
| 6 Boreal Forests/Taiga | AFD-S2 | 0.151 |
| 7 Tropical & Subtropical Grasslands, Savannas & Shrublands | AFD-S2 | 0.077 |
| 12 Mediterranean Forests, Woodlands & Scrub | AFD-S2 | 0.355 |
| all others (3,4,8,9,10,11,13,14) and none | Schroeder | 0.170 |

- **AFD-S2** ([Hu, Ban & Nascetti 2021](https://doi.org/10.1016/j.jag.2021.102347)) - multi-criteria tests derived from
  11 million L1C observations of fire-prone biomes: C1 `ρ4 <= a·ρ12 + b` (biome specific 3σ lower prediction bound of
  B4/B12 regressions), plus C2/C3 for some biomes (Mediterranean: `ρ12 >= 0.355` and `ρ11 >= 0.475 OR ρ12 >= 1.0`)
- **Schroeder** ([Schroeder et al. 2016](https://doi.org/10.1016/j.rse.2016.08.032), the Landsat-8 OLI algorithm used
  by FIRMS) with OLI bands 5/6/7 mapped to B8A/B11/B12: unambiguous fires (`R75 > 2.5 AND ρ7-ρ5 > 0.3 AND ρ7 > 0.5`),
  and candidates (`R75 > 1.8 AND ρ7-ρ5 > 0.17`) that pass contextual tests against the mean and standard deviation of
  valid background pixels in a 61x61 window (`R75 > mean + max(3σ,0.8)`, `ρ7 > mean + max(3σ,0.08)`, `R76 > 1.6`)

Schroeder unambiguous fires are reported in all biomes (high confidence), all other detections have medium confidence.

Adaptations of the published algorithms:

- AFD-S2 applies `ρ12 >= 1.4·ρ11` (a stricter version of the paper's C2 for tropical moist forests) to all biomes
  (`MIN_AFD_SWIR_RATIO`). With plain C1 bright bare soil and sand produce thousands of false alarms in Mediterranean
  regions (e.g. 3181 pixels on Santa Rosa Island in tile 10SGC, all with ρ11 ≈ 0.5 > ρ12 ≈ 0.42), and `ρ12 >= ρ11` is
  not enough for urban/industrial surfaces (roofs, concrete): 10,632 AFD-S2 detections around Houston (biome 7, S2A
  2026-11-28) had ratios of mostly 1.0-1.2. Measured ρ12/ρ11 ratios:

  | detections | n | ratio < 1.2 | 1.2-1.4 | > 2 |
  |---|---|---|---|---|
  | Houston AFD-S2 (2026-11-28) | 10,678 | 77% | 11% | 3% |
  | SoCal coast, rooftops (2026-11-26) | 192 | 42% | 29% | 10% |
  | Mojave/Tehachapi, rooftops/solar (2026-11-26) | 32 | 34% | 38% | 0% |
  | Alberta flares (2026-11-26) | 411 | 7% | 3% | 79% |
  | Sierra Nevada cluster (2026-11-26) | 34 | 0% | 0% | 100% |

  On the 2026-11-26 overpass the 1.4 threshold removes 119 of 712 detections (SoCal 105 of 192, Mojave 17 of 32,
  Alberta 2 of 411, Sierra 0 of 34). Background surfaces have ratios of ~0.5-1.3 whereas even small fire fractions of a
  20m pixel raise B12 much more than B11. Schroeder's candidate test uses 1.6
- candidates with lost or degraded data are rejected (`MIN_VALID_REFLECTANCE`). L1C fills lost instrument packets with
  radiometric zero (DN ~950-1100 for baseline 05.xx, i.e. ρ ≈ 0) instead of the nodata value 0, separately per band. A
  cloud with lost B04 passes AFD-S2 C1, with lost B8A the Schroeder unambiguous test. The S2B overpass of 2026-11-28
  16:58 had large lost packet areas over northern Ontario (visible as colored blocks in `preview.jp2`), which produced
  217,395 false fire pixels in 4 tiles. Rejecting candidates with ρ4, ρ8A or ρ11 < 0.02 (real TOA reflectances of
  candidate pixels are higher due to atmospheric path radiance) in the pixel or its 3x3 neighborhood (lost areas of
  different bands don't align and their boundary pixels are corrupted by JPEG2000 ringing) reduced this to 25
- the OLI DN folding test is not used since MSI saturates instead of folding (saturated B12 pixels pass the unambiguous test)
- the Schroeder water mask (only used to exclude background pixels) is reduced to `ρ4 > ρ5 > ρ6 > ρ7` since we don't
  read the coastal/blue/green bands
- the Schroeder multi-temporal persistence test is implemented by `FireHistory` (detections at the same 20m pixel ±1 on
  an earlier date within 176 days become low confidence persistent sources), the "bright surface" test (mean B12 of
  previous cloud free observations) is not implemented
- B4 (10m) is aggregated to the 20m grid as mean of 2x2 pixels (the AFD-S2 paper resampled with nearest neighbor)

### Download Strategy

Detection runs in three stages, each of which only applies necessary conditions of the respective algorithm, i.e.
filtering does not reduce sensitivity:

1. download the whole B12 band and screen it with the biome specific threshold (see table)
2. read B11 and B8A for blocks with candidates (plus neighbor blocks within the 61x61 context window) and apply all
   tests that don't need B4 (Schroeder unambiguous/candidate/R76, AFD-S2 C2/C3 and `ρ12 >= 1.4·ρ11`, lost data)
3. read B4 only for blocks with remaining candidates and apply AFD-S2 C1 and the Schroeder contextual tests

Blocks are the 10.24km JPEG2000 blocks of the bands, which are read with parallel range requests. If more than 25% of
the data blocks are needed the whole band files are downloaded instead. Since B4 is the largest file (10m, up to 135MB)
stage 3 mostly avoids reading it.

### Results

S2C overpass 2026-11-26 18:49 UTC (Baja California to Alberta, 129 tiles / 135 tile parts, mostly cloudy north of 40°N),
processed with 4 concurrent tiles from the US west coast (before the `ρ12 >= 1.4·ρ11` and lost data adaptations):

| | |
|---|---|
| processing time | 936s (~27s per tile part, dominated by downloads from eu-central-1) |
| B12 screening candidates | 40% of valid pixels (clouds are bright in B12), clear tiles 0.04-17% (bright desert soil) |
| B11/B8A | whole files for 113 tile parts, blocks for 22 |
| B04 | whole files for 33 tile parts (cloudy tiles), blocks for the rest |
| download volume | 9.0GB whole files + 0.46GB block reads (~70MB per tile part) |
| fire pixels | 712 after removing 396 duplicates from overlapping tiles (472 high, 240 medium confidence), 94 tile parts without detections |

The detections are plausible heat sources, but have not been validated against other products yet:

- 403 pixels in the central Alberta oil fields (Schroeder, B12 up to 3.2), most likely gas flares, which would be
  classified as persistent sources by the (not yet implemented) multi-temporal tests
- ~150 pixels in coastal Southern California (Ventura County, Simi Valley) and ~45 around Tehachapi/Mojave. Most of the
  AFD-S2 (medium confidence) detections there have high red and NIR reflectance (bright rooftops, specular reflection
  from solar farms), which is the false alarm class addressed by Gui et al. (TGRS)

Clouds dominate screening and therefore the download volume. The optional ESA cloud mask pre-screen
(`DetectionOptions::use_cloud_mask`, `detect_s2_fires --cloud-mask`, 20kB `qi/CLASSI_B00.jp2` per tile) reduces
candidates from 40% to 9%, downloads from 9.45GB to 6.47GB and processing time from 936s to 632s, but it lost ~35
detections (~5%, mostly Alberta flares below clouds classified as opaque). It is therefore disabled by default.

**Persistence test** - with a fire history seeded from the S2B overpass of 2026-11-21 (same relative orbit R070), 182
detections of 2026-11-26 were flagged as persistent (low confidence). These were mostly in coastal Southern California
(96 of 146 pixels) and around Tehachapi/Mojave (46 of 97), i.e. the rooftop/solar farm detections. Alberta detections
were not flagged since the region was cloud covered on 2026-11-21 - the test needs clear sky history.

**FIRMS comparison** (`detect_s2_fires --firms`, same day VIIRS NOAA-20/21, S-NPP and Landsat hotspots within the swath):
only 15 FIRMS hotspots were reported within the swath (VIIRS passes ~3h later and misses most small gas flares that are
resolved by 20m pixels). The largest S2 cluster (Alberta, 107 pixels) is within 100m of a VIIRS NOAA-21 hotspot,
1 of 131 S2 clusters and 2 of 15 FIRMS hotspots match within 1km. This means FIRMS can confirm large sources but is not
suitable to estimate S2 commission errors - a new 34 pixel high confidence cluster in the southern Sierra Nevada
(36.15N, 118.50W) has no FIRMS counterpart. Before the B04 fix (see below) cloud pixels produced ~4000 false detections, which shows how sensitive AFD-S2 C1
is to wrong B4 values.

### `Sentinel2HotspotImporter`

Sentinel-2 satellites (instrument `MSI`) get an `OrbitalHotspotActor` with a `Sentinel2HotspotImporter`, which computes
hotspots instead of importing them. It is configured by `sentinel2_hotspots.ron` (if the config or the biome map is
missing the satellite has no hotspots, which is reported on the console):

- processing of an overpass starts `initial_delay` (2h30m) after its end and is repeated every `poll_interval` (30m)
  until all tiles of the CDSE catalog have been processed or `max_poll_duration` (10h) is exceeded. Older overpasses
  (e.g. after a restart) and night time overpasses are not processed, but hotspots of previous runs are restored from
  the cache. Since processed tiles are not cached, incomplete restored lists of overpasses that are still within
  `max_poll_duration` are re-processed from scratch (the restored list is shown until then)
- each poll only processes new tile parts (up to `max_jobs` concurrently) and re-publishes the accumulated hotspot list
  of the overpass, i.e. hotspots become available early and are updated as tiles come in
- detections of overlapping tiles are de-duplicated, detections at locations of previous detections (fire history in
  `ODIN_ROOT/data/odin_orbital/s2_fire_history/`) are reported as persistent (low confidence) if `persistence` is set
- hotspots have 20m footprints (actual UTM pixel corners), no FRP/temperature and medium (AFD-S2, Schroeder
  contextual) or high (Schroeder unambiguous) confidence

To support this the `HotspotImporter` trait has retrieval policy methods with defaults for FIRMS style importers
(`is_complete`, `retry_interval`, `max_retry_duration`, `covers_previous_overpasses`). Importers that process
overpasses separately (`covers_previous_overpasses() == false`) are scheduled for all incomplete overpasses, not just
the last one.

### Edge Server (`serve_s2_hotspots`)

Sentinel-2 hotspot detection is network- and compute-intensive (~10GB download and significant CPU load per full
CONUS overpass) but produces small results, which makes it a typical edge server task. The `serve_s2_hotspots`
application runs the same `OverpassActor`s and `OrbitalHotspotActor`s with `Sentinel2HotspotImporter`s but publishes
the results through a [`DeltaEdgeServer`](../odin_server/odin_server.md#delta-edge-servers) instead of a `SpaServer`:

```shell
$> serve_s2_hotspots [-r <region.ron>] [-c <sentinel2_hotspots.ron>] [-s <s2_edge_server.ron>] [-e <s2_delta_edge.ron>]
                   [-n <name>] [<sat-info.ron>..]
```

- there is one product per satellite (`<sat-name>-hotspots`, e.g. `S2C-hotspots`) with one partition per overpass
  (id `<sat-id>_<start>`, `meta` contains the `satId`)
- completed descending overpasses that are still within `max_poll_duration` are published as `pending` (with the
  estimated first data at `initial_delay` after the overpass end), hotspot lists as `partial` (with progress =
  processed/expected tiles) or `complete`. The `next_partition` estimate is the end of the next descending overpass
  plus `initial_delay`
- hotspots are published as items keyed by their rounded ECEF position. The cluster size is not published since it
  depends on other hotspots of the overpass - clients recompute it (`HotspotList::new`) after merging deltas
- the store is in `ODIN_ROOT/data/odin_orbital/<name>/` (default name `s2_hotspots`), with server address in
  `s2_edge_server.ron` (default `127.0.0.1:9010`) and store retention/retry bounds in `s2_delta_edge.ron`

User servers switch from local detection to edge import by adding an `edge` field to their `sentinel2_hotspots.ron`:

```rust
    edge: Some( EdgeHotspotConfig( url: "http://<edge-host>:9010/s2_hotspots", descending_only: true )),
```

If the edge server is protected (`access` field in `s2_edge_server.ron`, see
[Edge Server Access Protection](../odin_server/auth.md#edge-server-access-protection)) the `EdgeHotspotConfig` also
needs an `api_key: Some("odin_<id>_<secret>")` that was created with the `edge_keys` tool on the edge server.

`spawn_orbital_actors` then uses an `EdgeHotspotImporter` (module `edge_hotspots`) for `MSI` satellites. This importer
polls the edge server according to its `Retry-After` hints (between 1min and `poll_interval`), starting
`initial_delay` after the overpass end, and matches edge partitions with its own overpasses by satellite and time
overlap (user servers can compute overpasses from different TLEs and regions). Overpasses are complete once their
partition is complete or expired, or if they are older than `max_poll_duration`.

The resulting multi-node configuration reuses the same hotspot computation infrastructure on all nodes. The edge server
runs the same `OverpassActor` / `OrbitalHotspotActor` / `Sentinel2HotspotImporter` chain a stand-alone user server
would use for local detection - only its outputs are connected to a `DeltaEdgeServer` instead of a `SpaServer`. On user
servers the `OrbitalHotspotActor`, `OverpassActor`, `SpaServer`, `OrbitalHotspotService` and the browser side JS module
stay the same, only the `HotspotImporter` is replaced:

```
    ╔══════════════════════════╗                    ╔═══════════════╗
    ║ Sentinel-2 L1C tiles     ║                    ║ Space-Track   ║
    ║ (AWS S3, CDSE catalog)   ║                    ║ (TLEs)        ║
    ╚══════════════════════════╝                    ╚═══════════════╝
                 │ ~10GB / overpass                         │
                 ▼                                          │
  ┌──────────────────────────────┐                          ▼
  │ OrbitalHotspotActor          │    overpasses    ┌───────────────┐
  │ ┌──────────────────────────┐ │◄─────────────────│ OverpassActor │
  │ │ Sentinel2HotspotImporter │ │                  └───────┬───────┘
  │ └──────────────────────────┘ │                          │
  └──────────────┬───────────────┘                          │
                 │ UpdatePartition (complete item sets)     │
                 │                pending partitions,       │
      ┏━━━━━━━━━━▼━━━━━━━━━━━┓    next_partition            │
      ┃ DeltaEdgeServer      ┃◄─────────────────────────────┘         tier 3: edge server
      ┃ DeltaEdgeStore       ┃                                        (serve_s2_hotspots)
      ┗━━━━━━━━━━┯━━━━━━━━━━━┛
                 │
─────────────────┼──────────────────────────────────────────────────────────────────────────────
                 │ HTTP: GET manifest (cursor), GET chunks (static, immutable)
                 └─────────┬───────────────────────────────────────────────┐
                           │                              ╎                │
  ┌────────────────────────▼───────┐                      ╎   ┏━━━━━━━━━━━━▼━━━━━━━━━━━━━┓
  │ OrbitalHotspotActor    │       │                      ╎   ┃ user server 2..M         ┃
  │ ┌──────────────────────┼─────┐ │   ┌───────────────┐  ╎   ┃ (same as user server 1)  ┃
  │ │ EdgeHotspotImporter  │     │ │◄──│ OverpassActor │  ╎   ┃                          ┃
  │ │ ┌────────────────────▼─┐   │ │   └───────────────┘  ╎   ┗━━━━━━━━━━━━━━━━━━━━━━━━━━┛
  │ │ │ DeltaEdgeClient      │   │ │   (own TLEs)         ╎
  │ │ └──────────────────────┘   │ │                      ╎
  │ └────────────────────────────┘ │                      ╎
  └──────────────┬─────────────────┘                      ╎
                 │ hotspot lists                          ╎
                 │                                        ╎
  ┏━━━━━━━━━━━━━━▼━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┓     ╎
  ┃ SpaServer                                       ┃     ╎
  ┃ ┌───────────────────────┐                       ┃     ╎
  ┃ │ OrbitalHotspotService │                       ┃     ╎
  ┃ └───────────────────────┘                       ┃     ╎
  ┗━━━━━━━┯━━━━━━━━━━━━━━━━━━━━━━━━━━━━━┯━━━━━━━━━━━┛     ╎   tier 2: user servers
          │                             │                 ╎
──────────┼─────────────────────────────┼─────────────────╎─────────────────────────────────────
          ▼                             ▼                 ╎
     ┌──────────┐                  ┌──────────┐           ╎   tier 1: browsers
     │ browser1 │      ...         │ browserN │           ╎
     └──────────┘                  └──────────┘           ╎
```

This is a variation of the [`WindServer`](../odin_wind/odin_wind.md#windserver) scheme. While the `WindServer` uses a
data product specific client actor (`WindServerClient`) that replaces the computing actor on user servers and keeps a
websocket subscription to the edge server, here the computing actor itself stays in place and only its importer
changes. The connection between nodes is the generic, stateless delta edge protocol (`DeltaEdgeClient`), i.e. the edge
server does not have to track subscribers, user servers can be added or removed at any time, and edge server chunks
can be served through caches or mirrors.

Note that edge partitions can stay `partial` or `pending` if the edge server gives up on an overpass (tiles not
available within `max_poll_duration`) - clients use their own `max_poll_duration` to stop polling such overpasses.
Running both an edge server and a user server with local detection on the same machine should be avoided since both
update the same fire history.

### Biome Map

The biome map is a 0.02° (~2km) global GeoTIFF of RESOLVE `BIOME_NUM` values (1.1MB) in
`ODIN_ROOT/data/odin_orbital/resolve_biomes.tif`, which is created by the `get_biomes` tool (downloads and rasterizes the
150MB [RESOLVE Ecoregions 2017](https://ecoregions.appspot.com/) shapefile, CC-BY 4.0):

```shell
$> get_biomes [--force] [--keep] [--zip <path>] [-o <output>]
```

Pixels on coast lines and lakes (no biome) use the most frequent biome within ~6km.

### Tool

```shell
$> detect_s2_fires [--bbox w,s,e,n] [-t <tile>,..] [-j <jobs>] [--no-cdse] [--cloud-mask] [--history <dir>] [--firms]
                   [-o <geojson>] [--show-table] <overpass.ron>
```

processes all tiles of an overpass and reports screening statistics, download volume per band and the detected fire
pixels (optionally as GeoJSON).

## Sentinel-3 Active Fires

The three [Sentinel-3](https://sentiwiki.copernicus.eu/web/s3-mission) satellites (S3A NORAD 41335, S3B 43437, S3C
100690) carry the SLSTR instrument, which has dedicated thermal channels (S7 3.7µm MWIR, F1 fire channel with high
saturation temperature, S8/S9 TIR) and a ~1400km swath. In contrast to Sentinel-2 this supports night time fire
detection, and three satellites (plus their 1:30/10:30 local time orbits) add revisits between the VIIRS/MODIS and
Sentinel-2 overpasses.

We don't detect fires ourselves but import the near-real-time Fire Radiative Power product (`SL_2_FRP___`, produced by
EUMETSAT, timeliness `NR`) that contains lists of fire pixels per ~3min granule:

| file                       | resolution | content                                                                  |
|----------------------------|------------|--------------------------------------------------------------------------|
| `FRP_MWIR1km_standard.nc`  | 1km        | day and night MWIR detections with FRP, confidence class, brightness temperature and a classification (vegetation fire, on/offshore gas flare, volcanic, industrial, solar panel) |
| `FRP_SWIR500m.nc`          | 500m       | (mostly night time) SWIR detections of hot fires with FRP, no classification but a South Atlantic Anomaly (SAA) confidence |

### Data Source (`cdse`, `sentinel3`)

Products are searched in the [Copernicus Data Space Ecosystem](https://dataspace.copernicus.eu) (CDSE) OData catalog
(anonymous) and downloaded per file (only the selected `.nc` files, ~0.5MB per granule instead of the full ~10MB
product), which requires a (free) CDSE account. The generic `cdse` module provides a `CdseClient` that handles paged
catalog queries and authorized downloads (Keycloak access/refresh token management, retries on 401/429/5xx). It is
configured by `ODIN_ROOT/configs/odin_orbital/cdse.ron`:

```rust
CdseConfig(
    credentials: CdseCredentials( identity: "<your CDSE user>", password: "<your CDSE password>" ),
    //catalog_url: "https://catalogue.dataspace.copernicus.eu/odata/v1/Products",
    //download_url: "https://download.dataspace.copernicus.eu/odata/v1/Products",
    //token_url: "https://identity.dataspace.copernicus.eu/auth/realms/CDSE/protocol/openid-connect/token",
    //client_id: "cdse-public",
    max_attempts: 3,
)
```

The `sentinel3` module is product type independent (`get_overpass_granules(..)` finds the granules of a product type
and timeliness that intersect an overpass, de-duplicated by sensing start), it is also used for the OLCI true color
mosaics (`OL_1_EFR___`, see [Sentinel-3 OLCI Mosaics](#sentinel-3-olci-mosaics)).

Measured latencies (sensing end to catalog publication) for S3A/S3B over CONUS range from 51 to 146min with a median
of ~115min. As of Dec 2026 S3C is still in commissioning and has no public products - its overpasses are computed but
stay empty (no hotspot list is published for overpasses without granules).

### `Sentinel3HotspotImporter`

Sentinel-3 satellites (instrument `SLSTR`, see `sentinel-3{a,b,c}_slstr.ron`) get an `OrbitalHotspotActor` with a
`Sentinel3HotspotImporter`, configured by `sentinel3_hotspots.ron` (if this or `cdse.ron` is missing the satellite has
no hotspots, which is reported on the console):

- each overpass (day and night) is polled `initial_delay` (1h) after its end, then every `poll_interval` (15m) until
  all granules covering the overpass are processed or `max_poll_duration` (6h) is exceeded. New granules are
  downloaded concurrently (`max_jobs`) and the accumulated hotspot list of the overpass is re-published
- `detections` selects `Mwir1km` and/or `Swir500m`
- MWIR pixels with `excluded_classes` (default gas flares, industrial and solar panels) are dropped. Since SWIR pixels
  are not classified, SWIR pixels close to excluded MWIR pixels are dropped too, as are SWIR pixels with an SAA
  confidence above `max_saa_confidence`
- hotspots are restricted to the overpass time window and the optional `bbox`, footprints are computed from the
  effective along/across track pixel sizes. MWIR confidence classes map to low/medium/high, SWIR detections are medium
- an optional `dem` provides terrain heights for hotspot positions

Note that SWIR detections of gas flares that are not detected (and classified) in MWIR - e.g. in the Permian Basin -
are not filtered.

### Tool

```shell
$> get_s3_hotspots [-s S3A|S3B|S3C] [--hours <n> | --start <time> [--end <time>]] [--bbox w,s,e,n | -r <region.ron>]
                   [-l] [-a] [-o <dir>]
```

lists the FRP granules of a time window (with publication latency statistics), downloads them (optionally storing the
files in `output_dir`) and prints the filtered (or with `--all` unfiltered) fire pixels.

## True Color Mosaics

`odin_orbital` can build true color mosaics of satellite overpasses, currently for
[Sentinel-2](https://sentiwiki.copernicus.eu/web/s2-mission) MSI (10m) and Sentinel-3 OLCI (300m, see
[Sentinel-3 OLCI Mosaics](#sentinel-3-olci-mosaics)). The functions are split into sensor independent modules (so that
we can add Landsat 8/9 and JPSS VIIRS later) and sensor specific ones:

- `stac` - a minimal [STAC](https://stacspec.org) API search client to find the data products (tiles) of an overpass
- `mosaic` - import of (UTM projected, 8 bit RGB, nodata=0) tiles and mosaic construction
- `mosaic_actor` - the `MosaicSource` trait (sensor specific tile discovery and import) and the `OrbitalMosaicActor`
- `sentinel2` - Sentinel-2 specific data sources and STAC search parameters
- `sentinel3_olci` - Sentinel-3 OLCI granule import and rendering
- `odin_gdal::truecolor` - sensor independent rendering of true color images from radiances (Rayleigh and ozone
  correction, log scaling, swath resampling), shared with `odin_goesr` GeoColor

### Data Source

By default we use the Level-1C true color images (`TCI.jp2`, 10980x10980 pixels, 10m resolution, 8 bit RGB) of the
AWS `sentinel-s2-l1c` bucket, i.e. the same tile discovery (CDSE catalog, fallback swath prediction) and tile lookup as
all other L1C products (see [Sentinel-2 Data](#sentinel-2-data)). L1C tiles are available ~1h earlier than L2A tiles and
the TCI does not clip as early: L1C TCI is ~714 x TOA reflectance (clipping at ~0.36), whereas the L2A TCI is
~1000 x surface reflectance (clipping at ~0.25), which turns snow, bright desert soil and sunlit slopes into flat white.

Since L1C is not atmospherically corrected (blue haze, low color contrast) the import applies a `ToneCorrection`
(per channel lookup table in a GDAL VRT): haze subtraction, a soft knee curve that brightens mid-tones and compresses
highlights instead of clipping them, and a toe exponent that keeps water dark. The haze values are estimated once per
overpass as the per channel minimum of the 0.5 percentile of the tile previews (`preview.jp2`, ~26kB per tile) so that
all tiles of a mosaic use the same correction (no seams). Note that the correction is kept in memory, i.e. tiles
imported after a restart might use slightly different values.

L1C `TCI.jp2` sizes vary between ~20MB and ~135MB per full tile (depending on content), which is less than the L2A COGs
(up to ~370MB).

The previous L2A source (`Sentinel2MosaicSource`: `TCI.tif` COGs from `s3://sentinel-cogs`, cataloged by the
[Earth Search](https://earth-search.aws.element84.com/v1) STAC API) is still available (`get_s2_mosaic --l2a`).

### Mosaic Structure

Each overpass is stored in its own directory (e.g. `<cache-dir>/sentinel2/S2B__2026-11-19-1808z/`) that contains:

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
(the sensor specific part - `Sentinel2L1cMosaicSource` for Sentinel-2A/B/C, `Sentinel3OlciMosaicSource` for Sentinel-3A/B/C,
`JpssViirsMosaicSource` for NOAA-20/21).
It is a downstream actor of the respective `OverpassActor`s and ignores overpasses that can't have data (night time
overpasses of passive optical instruments). Sources find the tiles of an overpass (`get_tile_sources`) and import them
(`import_tile`) - the default import downloads a RGB raster and converts it, sources that render tiles themselves (OLCI)
provide their own import.

Since tiles become available over several hours, possibly out of order, mosaics are published early and then updated:

- polling for tiles starts `initial_delay` after the overpass end and is repeated every `poll_interval`
- new tiles are imported and the mosaic is rebuilt (new version). Imports are processed in chunks of `rebuild_tiles`
  tiles (default 20), i.e. the mosaic is also rebuilt after each chunk so that partial mosaics show up while large
  imports are still running (a full CONUS Sentinel-2 overpass is ~150 tiles / ~20min). Rebuilding the GTI and overview
  mosaic takes a few seconds
- a mosaic is published once it has `min_tile_fraction` of the expected tiles (or at the end of polling), after that each
  new version is re-published
- polling stops once the mosaic has `complete_tile_fraction` of the expected tiles and `quiet_polls` consecutive polls
  did not find new tiles, or `max_poll_duration` after the overpass end
- mosaics (WMS layer and directory) are removed `max_age` after the overpass end

The expected number of tiles is estimated by sampling the swath (or its intersection with the optional `bbox`) with the
Sentinel-2 tiling kd-tree, which gives ~96% of the tiles found by the STAC search (it misses tiles that only overlap by a
sliver). Imports run sequentially in a background task (one overpass at a time with `max_jobs` concurrent tile imports)
so that the actor stays responsive. If several imports are due (e.g. after a restart) the newest overpass goes first.
If a newer overpass becomes due while an older one is imported (e.g. because the overpasses of several satellites
arrive one after the other at startup), the running import stops at its next chunk boundary (`rebuild_tiles`), keeps
the tiles it has imported, and resumes right after the newer one (this does not count as a poll).
Tile downloads are retried up to 3 times on connection errors, interrupted transfers and server errors (5xx). Tiles
that still fail are imported by the next poll. Sentinel-2 L1C tiles are ~120 MB JPEG2000 files that take ~7s to
download and ~6s to convert (with the default 4 JPEG2000 decoder threads of `odin_gdal`'s `jp2_decode_threads`).
Existing mosaics are re-used after a restart, left over temporary files of aborted imports (partial downloads and
conversions) are removed when the next import of that mosaic starts. Existing mosaics that are past their
`max_poll_duration` but have less than `complete_tile_fraction` of the expected tiles (e.g. because a crash interrupted
their import) are polled once more after a restart.

The configuration (`sentinel-2_mosaic.ron`) has an optional `bbox` area of interest (a `GeoRect` as in the hotspot
configs, e.g. `Some( GeoRect( west: -125.0, south: 32.0, east: -114.0, north: 42.5))`) - without it whole overpasses are
imported (~15GB download / ~2GB storage per CONUS overpass, i.e. 20-40GB of storage with `max_age: "24h"`).

`spawn_orbital_actors(..)` creates an actor for each of its `OrbitalMosaicConfig`s whose `source` (`Sentinel2` - the
default -, `Sentinel3Olci` or `JpssViirs`) handles any of the configured satellites (e.g. `show_orbiters -m sentinel-2_mosaic.ron -m
sentinel-3_mosaic.ron ..`). All mosaic actors share a single WMS (configured by the first mosaic config), layer names
are unique across sources. The `OrbitalMosaicService` serves the mosaics as layers of the `<app>/orbital/wms` WMS
endpoint and sends `mosaics` (snapshot of one source: `{source, mosaics:[..]}`) and `mosaicUpdate` (`{updated,removed}`)
websocket messages, which include the source, satellite and overpass start time of each mosaic. The
"completed overpasses" list of the `odin_orbital.js` UI has an `img` column that shows a checkbox for overpasses with
available mosaics ('-' otherwise). Checked mosaics are displayed above the base map and automatically reloaded when
a new version is published.

### Tool

```shell
$> get_overpass --date 2026-11-20T00:00:00Z -p 1 -f 0 sentinel-2b_msi.ron   # computes <cache-dir>/<sat>__<instrument>__<date>.ron overpasses
$> get_s2_mosaic [--bbox w,s,e,n] [-o <root-dir>] [-q <quality>] [-j <jobs>] [--list] [--l2a [--kdtree]] <overpass.ron>
```

`--bbox` restricts retrieval to an area of interest, `--list` only lists the tiles of the overpass, `--l2a` uses the
L2A source and `--kdtree` compares the STAC search result with the kd-tree prediction. Already imported tiles are skipped, i.e. interrupted imports can be resumed.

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

## Sentinel-3 OLCI Mosaics

The OLCI (Ocean and Land Colour Instrument) of Sentinel-3A/B (S3C is still in commissioning) is a push broom
spectrometer with 21 bands, 300m resolution and a 1270km swath, which gives daily coverage of CONUS by two satellites
(10:00 local time descending orbits). This complements the 10m Sentinel-2 mosaics (5 day revisit per satellite) and
GOES GeoColor (every 5-10min, but lower resolution and large view angles for the western US).

### Data Source

We use the near real time Level-1 full resolution product (`OL_1_EFR___`, timeliness `NR`) of the Copernicus Data
Space, i.e. the same catalog queries (`sentinel3::get_overpass_granules`) and authorized downloads (`cdse.ron`) as the
Sentinel-3 hotspots. Products are ~3min granules (~4865x4091 pixels, ~1270x1200km) of ~870MB, but we only download the
files we need through the product node API (~150MB):

| file | size | content |
|---|---|---|
| `Oa08_radiance.nc`, `Oa06_radiance.nc`, `Oa04_radiance.nc` | ~76MB | TOA radiances for red (665nm), green (560nm) and blue (490nm) |
| `geo_coordinates.nc` | ~65MB | terrain corrected pixel coordinates |
| `tie_geometries.nc` | ~2MB | sun and view zenith/azimuth angles (every 64 columns) |
| `instrument_data.nc` | ~1MB | detector index per pixel, solar flux and central wavelength per detector |
| `qualityFlags.nc` | ~2MB | invalid pixel flags |

The tie point coordinates (`tie_geo_coordinates.nc`, 1MB) would save 65MB per granule but they are not terrain corrected:
interpolated tie point coordinates are displaced by ~0.7km on average and up to 5km in mountainous terrain (`get_s3_mosaic
--tie-geo`). NR granules are published 112-142min (median 126min) after acquisition.

### Rendering

Radiances are converted into TOA reflectances (`π·L / (F0·cos(sza))` with the per detector solar flux), corrected for
ozone absorption and Rayleigh scattering (with per detector central wavelengths) and log scaled with the
`odin_gdal::truecolor` functions that are also used by GOES GeoColor (see `odin_gdal`). Sun and view directions are
interpolated across track from the tie point angles. Pixels with invalid flags or a sun zenith angle above
`max_sza_deg` are transparent.

The swath is then resampled (triangulation, see `odin_gdal::truecolor::resample_swath`) onto an EPSG:4326 grid with the
mosaic cell size (300m in latitude, adjusted for the mean latitude in longitude) and cell edges aligned to multiples of
the cell size, so that the GTI of the overpass mosaic combines the granule tiles without resampling. Tiles are stored as
RGBA WEBP GeoTIFFs with internal overviews (factor 2-16) and use the same mosaic structure (GTI, overview mosaic) and
`OrbitalMosaicActor` publishing as Sentinel-2.

### Configuration

`sentinel-3_mosaic.ron` is a `OrbitalMosaicConfig` with `source: Sentinel3Olci` and optional `true_color` parameters:

```rust
OrbitalMosaicConfig(
    source: Sentinel3Olci,
    bbox: None,
    initial_delay: "1h45m",     // NR granules are published ~2h after acquisition
    poll_interval: "15m",
    max_poll_duration: "6h",
    max_age: "24h",
    min_tile_fraction: 0.5,     // expected granules are estimated from the overpass duration
    complete_tile_fraction: 0.9,
    quiet_polls: 2,
    quality: 85,
    max_jobs: 2,                // concurrent granule imports (~0.5GB of memory each)
    rebuild_tiles: 4,           // rebuild (and re-publish) after this many new granules during an import
    true_color: ( rayleigh: true, max_sza_deg: 85.0, ozone_du: 300.0 ),
    wms: ( .. ),
)
```

### Tool

```shell
$> get_overpass --date 2026-12-26T23:59:00Z -p 1 -f 0 sentinel-3b_slstr.ron   # computes <cache-dir>/S3B__SLSTR__<date>.ron overpasses
$> get_s3_mosaic [--bbox w,s,e,n] [-o <root-dir>] [-q <quality>] [-j <jobs>] [--list] [--no-rayleigh] [--ozone <DU>] [--tie-geo] <overpass.ron>
```

### Data Volume

Example: the S3B overpass of 2026-12-26 17:17 UTC (Canada to Baja California, 4 granules):

| | |
|---|---|
| download | 0.50 GB (72-153 MB per granule, partial granules are smaller) |
| stored (WEBP q85 RGBA tiles) | 10.5 MB (2-3 MB per granule in December - snow and clouds compress well) |
| import time (2 jobs) | 73 s (20-40 s per granule, rendering takes ~1.3 s of it) |
| peak memory (2 jobs) | 1.2 GB |

CONUS (24-50N, 66-125W) is covered by 11-13 granules per satellite and day (~23 for S3A+S3B), i.e. about 3.3 GB of
downloads per day.

## JPSS VIIRS Mosaics

The VIIRS (Visible Infrared Imaging Radiometer Suite) of NOAA-20 and NOAA-21 is a whisk broom scanner with 375m imagery
(I) bands, 750m moderate resolution (M) bands and a 3060km swath (daily global coverage per satellite, 13:30 local
time ascending orbits). At 400m it adds little resolution to OLCI, but it covers the early afternoon (OLCI: 10:00) and
is available ~30min after acquisition (OLCI: ~2h).

### Data Source

We use the operational SDR products that NOAA publishes in the public AWS buckets `noaa-nesdis-n20-pds` and
`noaa-nesdis-n21-pds` (anonymous HTTPS access, no credentials). Products are ~85s granules (48 scans, 6400x1536 I band
pixels, ~3000x570km) in separate HDF5 files per band, of which we use (sizes of daytime granules):

| file | size | content |
|---|---|---|
| `SVI01` (`VIIRS-I1-SDR`) | ~31MB | I1 (640nm) reflectance, 375m |
| `SVM03`, `SVM04`, `SVM05` (`VIIRS-M3/M4/M5-SDR`) | 3 x ~11MB | M3 (488nm), M4 (555nm), M5 (672nm) reflectances, 750m |
| `GMTCO` (`VIIRS-MOD-GEO-TC`) | ~35MB | terrain corrected geolocation, sun and view angles, 750m |

Granules of an overpass are found by listing the hourly key prefixes of each product (granules are identified by the
`d<date>_t<start>_e<end>_b<orbit>` part of their file names, the creation time `c..` differs between products). Since the
granules have no spatial index, the optional `bbox` of the mosaic config is not used. Measured latency (2026-12-26, all
granules) is 31min median (17-49min p10-p90). Suomi-NPP SDRs are not on AWS anymore after 2026-11-02.

The 375m geolocation product (`GITCO`, ~130MB) is not needed: positions on the I band grid are interpolated within each
scan from the 750m positions (in ECEF, high resolution pixel centers are at ±1/4 low resolution pixels, never across
scans). Compared to `GITCO` this has a mean error of 3.5m, a 99th percentile of 35m and a max of 303m (less than a pixel).

### Rendering

SDR reflectances are TOA reflectances that are already divided by cos(sza) (verified by the constant ratio of
reflectance and radiance times cos(sza) over a granule). They are ozone and Rayleigh corrected with the M band angles
(`odin_gdal::truecolor`). Since VIIRS has no 375m green and blue bands, green (M4) and blue (M3) are ratio sharpened
with I1/M5 (`truecolor::sharpen_ratio`, as in the NASA Worldview VIIRS true color imagery and SSEC Polar2Grid) - M5
covers about the same wavelength as I1 at 750m, i.e. the ratio carries the 375m detail while preserving the mean color
of each M pixel. Without sharpening the image would effectively have 750m resolution with color fringes at edges.

The swath is resampled onto an aligned EPSG:4326 400m grid (`resample_swath` with 32 rows per scan, i.e. no
interpolation between overlapping scans towards the swath edges, and scan edges extended by 3/4 rows to avoid gaps
near nadir), bow tie deleted pixels (SDR fill values) are covered by the neighbor scans. Tiles are RGBA WEBP GeoTIFFs
with internal overviews (factor 2-16), combined by the same mosaic structure and `OrbitalMosaicActor` as the other
sources.

### Configuration

`jpss_mosaic.ron` is a `OrbitalMosaicConfig` with `source: JpssViirs` (`initial_delay: "20m"`, `poll_interval: "10m"`,
`max_poll_duration: "3h"`, `rebuild_tiles: 3`, `max_jobs: 2` with ~0.9GB of memory per job) and the same optional
`true_color` parameters as OLCI. VIIRS mosaics are only built for daytime (ascending) overpasses.

### Tool

```shell
$> get_jpss_mosaic [-o <root-dir>] [-q <quality>] [-j <jobs>] [--list] [--no-rayleigh] [--ozone <DU>] <overpass.ron|overpass.json>
$> get_jpss_mosaic --granule-dir <dir> [-o <dir>]   # render the SDR files of a single granule in <dir>
```

The overpass is either a `get_overpass` RON file or a cached overpass JSON file of a server.

### Data Volume

Example: the NOAA-20 overpasses of 2026-12-26 18:48 UTC (10min, 8 granules) and 20:29 UTC (8min, 7 granules, British
Columbia to Baja California):

| | 18:48 UTC | 20:29 UTC |
|---|---|---|
| download | 0.69 GB | 0.60 GB (78-90 MB per granule) |
| stored (WEBP q85 RGBA tiles) | 17.6 MB | 15.0 MB (~2 MB per granule in December) |
| import time (2 jobs) | 15 s | 14 s (3.3-4 s per granule, rendering ~1.1 s of it) |
| peak memory (2 jobs) | 1.8 GB | 1.9 GB |

Each satellite has 2 daytime CONUS overpasses with 7-8 granules, i.e. we expect ~30 granules or ~2.5 GB of downloads per
day for NOAA-20 and NOAA-21.

## Snapshots

Snapshots are true color images of user selected areas of satellite overpasses that are stored permanently, primarily
to collect labeled images for training AI models (like `odin_lookout` does for ground based camera images). The sensor
independent parts (metadata, storage, hotspots, the `SnapshotSource` trait) are in module `snapshot`, the store and
service in `snapshot_service`. There are three sources:

| | Sentinel-2 (`sentinel2_snapshot`) | Sentinel-3 OLCI (`mosaic_snapshot`) | JPSS VIIRS (`mosaic_snapshot`) |
|---|---|---|---|
| resolution | 10m | 300m | 400m |
| image grid | UTM zone of the area center | EPSG:4326 (the OLCI mosaic grid) | EPSG:4326 (the VIIRS mosaic grid) |
| read from | L1C `TCI.jp2` tiles (windowed reads) | the OLCI mosaic of the overpass (window read of its GTI) | the VIIRS mosaic of the overpass |
| tone correction | per overpass (see below) | none (rendered from radiances) | none (rendered from reflectances) |
| config | `sentinel-2_snapshot.ron` (`max_size: 30000.0`) | `sentinel-3_snapshot.ron` (`max_size: 500000.0`) | `jpss_snapshot.ron` (`max_size: 600000.0`) |

### Sentinel-2

Sentinel-2 snapshots do not depend on mosaics - images are read directly from the L1C `TCI.jp2` tiles of the overpass:

- tile discovery for the snapshot area (CDSE catalog, fallback swath prediction) and tile lookup (`AwsL1cSource`)
- a windowed GDAL warp of all covering tile parts (datastrips, overlapping tiles) into the UTM grid of the zone that
  contains the area center. The grid is snapped to multiples of 10m, i.e. it is the native pixel grid of the tiles in
  that zone (nearest neighbor, no resampling). Tiles of other zones are re-projected. The image covers the UTM envelope
  of the requested geographic rectangle. Only the JPEG2000 blocks that cover the area are retrieved (a 9 x 6 km area
  takes ~2s)
- the `ToneCorrection` of the overpass (as for mosaics). Its haze values are estimated once from the previews of all
  overpass tiles (~10s), then kept in memory and stored in the snapshot metadata (from where it is re-used after a
  restart), i.e. all snapshots of an overpass are consistent

### Sentinel-3 OLCI and JPSS VIIRS

OLCI and VIIRS snapshots (`mosaic_snapshot::MosaicSnapshotSource::olci()` and `::viirs()`) are window reads of the true
color mosaic of the overpass (see [Sentinel-3 OLCI Mosaics](#sentinel-3-olci-mosaics) and
[JPSS VIIRS Mosaics](#jpss-viirs-mosaics)), i.e. they do not download anything and use the native mosaic grid (no
resampling, pixels without data are black). The window is snapped outwards to mosaic cells and clipped to the mosaic
bounds. This requires a mosaic actor of the respective source (`sentinel-3_mosaic.ron` or `jpss_mosaic.ron`, otherwise
`spawn_orbital_actors(..)` prints a note and does not provide snapshots for these satellites) and is only possible for
daytime overpasses while the mosaic of the overpass exists (its `max_age`). The `sources` of the snapshot metadata are
the granule tiles that overlap the image. Suomi-NPP has no VIIRS mosaics, hence no snapshots.

### Storage and Service

The hotspots of the overpass (from the cached hotspot list) within the image are stored with footprints in relative
image coordinates. Snapshots of all sources are stored in dataset directories below `$ODIN_ROOT/data/odin_orbital/snapshot/` (max
`MAX_SNAPSHOT_PATH_DEPTH` = 2 levels, e.g. `smoke_patterns/2026-12-16__BlackButte__fire`) as `<file>.jpg` (the image)
and `<file>.json` (`SnapshotInfo` metadata: satellite, overpass, requested area, EPSG code and geo transform of the
image, geographic image corners, source products, tone correction and hotspots, plus the name of the `source` that
created it - metadata without `source` are Sentinel-2 snapshots). Dataset paths and filenames are
canonical relative paths (`[A-Za-z0-9_-]` names, see `odin_common::fs::is_canonical_rel_path`), i.e. they cannot contain
whitespace or '.'. Filenames are chosen by the user and should follow the
[data file name pattern](../conventions.md) convention (the UI suggests `<event>__<overpass-end>__<sat>`, e.g.
`BlackButte__2026-12-16T1816Z__S2A`). Existing snapshots are not overwritten. Annotations are stored alongside as
`<file>.txt` (label rectangles in YOLO format) and `<file>.yaml` (attributes), see `odin_common::label`. Snapshot `file`
references in routes and messages are relative to the snapshot dir and have no extension (`<dataset-path>/<filename>`).

Each source has its own `SnapshotConfig` (`sentinel-2_snapshot.ron`, `sentinel-3_snapshot.ron`, `jpss_snapshot.ron`) that sets the max
width/height of snapshot areas (`max_size` in meters), the JPEG `quality` and the max number of concurrent captures of
that source (`max_jobs`). `spawn_orbital_actors(..)` creates the snapshot store if there are satellites of any source,
the `OrbitalSnapshotService` provides the routes

- POST `orbital-snapshot` (`{overpass, bbox, path, filename}`) - capture into an existing dataset `path`. `bbox` is
  `[west,south,east,north]` degrees, which are checked when the request is parsed (ranges, west < east, south < north;
  invalid areas are rejected with 422). Errors are returned to the requester, new snapshots are broadcast to all clients (`snapshot` websocket message)
- GET `orbital-snapshot/<file>.<jpg|json|txt|yaml>` - snapshot files
- POST `orbital-snapshot-annotation` (`{file, rects, attributes, stamp}`) - store annotations (broadcast). Rejected
  with 409 if `stamp` is not the current annotation stamp (changed by another user since it was loaded)
- POST `orbital-snapshot-cut` (`{file, suffix, rect, rects, attributes}`) - store the cut (sub-image) `rect`
  (`{x, y, width, height}` in pixels) of a snapshot as new snapshot `<file><suffix>` in the same dataset path (e.g. to
  get images that are small enough for super resolution). The suffix is one or more `__<group>` filename groups. The
  metadata of the cut has the geo-referencing of the cut area (geo transform, corners, `bbox` as envelope of the
  corners) and the hotspots within it (footprints relative to the cut), the sources, tone correction and JPEG quality
  are those of the original. The label rectangles `rects` that are at least 25% within the cut and the `attributes`
  (the annotation of the window at the time of the cut) are transferred. Existing snapshots are not replaced (409), new
  cuts are broadcast as `snapshot` message (see `odin_server::SnapshotCutPayload` and the "✂︎" button of `SaveableImg`
  in the [UI library](../odin_server/ui_library.md))
- POST `orbital-snapshot-remove` (`{file}` or `{path}`) - remove a snapshot with all its files (broadcast as
  `snapshotRemoved`) or a dataset path with all its contents (broadcast as `snapshotPathRemoved`, followed by `paths`)
- GET `get-paths/<mod-path>/snapshot` and POST `add-path/<mod-path>/snapshot` (`{path}`) - list and add dataset paths.
  Added paths are broadcast as `paths` message (`{root, maxDepth, paths, attributes}`, see
  `odin_server::add_snapshot_path_routes`)
- GET `dir-attributes/<mod-path>/snapshot/<path>` and POST `dir-attributes/<mod-path>/snapshot` (`{path, attributes,
  stamp}`) - directory attributes (`<path>/_dir.yaml`), changes are broadcast as `paths` message
- POST `orbital-snapshot-enhance` (`{file, name}`) - the url (`{url}`) of the super resolution version of a snapshot
  image with model `name`. It is created on the first request and stored next to the snapshot as
  `<file>__sr-<name>.jpg`, which is not a snapshot itself and is removed together with the snapshot (see
  `odin_server::add_snapshot_super_res_route`). This route only exists if there are super resolution models for
  `"satellite"` targets

New connections get a `snapshots` message (`{sources:[{name, maxSize, satIds}], snapshots, enhancements}`) and a `paths`
message. `enhancements` are the available super resolution models (`[{name, label, scale, info}]`), which the
`AnnotationImageWindow`s of snapshots offer in their "enhance" panel (see `EnhanceableImg` in the
[UI library](../odin_server/ui_library.md)).

Super resolution models are not part of the repository (see [odin_image](../odin_image/odin_image.md) for details). They are configured by `<name>.ron` files
(`odin_image::super_res::SuperResModelConfig`: label, info, scale, targets, max output pixels and backend) in
`$ODIN_ROOT/data/odin_image/super_res/`, together with the model files. Models are either ONNX models that run in-process
(`odin_onnx::img2img`, tiled inference with `[1,3,H,W]` RGB float input and output in \[0,1\], e.g. Real-ESRGAN
exports; requires the default `onnx` feature) or external programs such as `upscayl-bin` or `repixel-cli` (command
line templates with `{input}`, `{output}`, `{scale}` and `{model_dir}`). Only models with existing model files or
programs are announced, invalid descriptions are reported on the console. Upscaling runs one request at a time. Example
`realesr-general-x4v3.ron` (with the BSD-3 licensed ONNX export of the Qualcomm AI Hub, which has a fixed 128x128
input - about 0.8s for a 600x600 snapshot on an M-series CPU):

```ron
SuperResModelConfig(
    label: "general 4x",
    info: "4x Real-ESRGAN general v3 (BSD-3)",
    scale: 4,
    targets: ["webcam", "satellite"],
    backend: Onnx( file: "real_esrgan_general_x4v3.onnx", tiling: ( overlap: 16 ) ),
)
```

Models can be tried with the `super_res` tool of `odin_image` (`cargo run --release -p odin_image --features
binaries,onnx --bin super_res -- --list`). Note that super resolution models are trained on photos - on satellite
images they smooth textures and can invent detail, hence their images are only for viewing and never replace the
snapshot images.

The "snapshots" panel of the `odin_orbital.js` UI window only shows the stored snapshots as a tree of dataset paths
(greyed, with directory attributes and annotated/total snapshot counts) and snapshot files (`ui_windows.SnapshotTree`),
a "draw hs" checkbox and a "capture" button that opens (or raises) the transient, non-modal
`RectSnapshotWindow` (see `odin_server/assets/ui_windows.js`) to enter

- the capture area (`GeoRectEntryGroup`, shown on the globe while the window is open)
- the dataset path (tree of existing paths, new paths are added with "add" below the selected path, "del" removes the
  selected path - non-empty paths have to be confirmed)
- the filename (reset to a new suggestion when another overpass is selected - the `<event>` placeholder has to be
  replaced. Existing filenames are rejected)

"capture" can be repeated while the window is open. It requires a selected Sentinel-2, Sentinel-3 or NOAA-20/21 overpass in the
"completed" list that has tiles (Sentinel-2: a mosaic or a hotspot list, Sentinel-3: an OLCI mosaic, NOAA-20/21: a VIIRS mosaic), an area within the
size limit of the respective source and within the overpass swath (partial coverage has to be confirmed) - these checks are run when "capture" is clicked. Double clicking on a snapshot in the tree
opens an `AnnotationImageWindow` to add label rectangles and YAML attributes (template: `snapshot_template.yaml`),
double clicking on a directory opens an `AttributesWindow` for its `_dir.yaml` (template: `dir_template.yaml`). Open windows are updated if another user
changes the annotation, windows with unsaved changes show a notice and saving asks if the other changes should be
overwritten.
"draw hs" toggles an overlay of the hotspot footprints in snapshot windows (the stored images do not contain overlays),
"show ground position" displays the geographic position of the mouse pointer on the globe. The popup menu of the tree
has a "remove" option that permanently removes the snapshot (image, metadata and annotations) or the dataset path (with
all its sub-paths and snapshots) under the pointer after confirmation. Removals only update the tree in all clients,
open windows of removed snapshots stay open.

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

satkit is initialized lazily by `init_orbital_data()` when the first orbit is computed (it is called by `OrbitInfo::new()`, which
is used by all orbit propagation including the `OverpassCalculator`), i.e. not when the crate is loaded. Initialization retrieves
the files if there is no ephemeris yet, and it updates them if the last update was more than a day ago (failed updates of existing
files are only reported). Since this happens on demand, tests can use a temporary `ODIN_ROOT` (`odin_build::TestRoot`), and
processes that don't compute orbits (e.g. `get_ephemeris`) don't retrieve or update anything automatically. The time of the
last update is the modification time of the (empty) `.odin_last_update` file in the satkit data dir (the modification time of the dir
itself can't be used since satkit creates and removes a write probe file in it when resolving the data dir).
