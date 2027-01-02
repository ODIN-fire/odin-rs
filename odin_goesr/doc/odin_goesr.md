# odin_goesr

This is a user domain crate that supports download and processing of NASA/NOAAs Geostational Operational Environmental Satellite (GOES)
data. At the time of this writing (05/2024) there are two operational satellites: GOES-16 (aka GOES-east) and GOES-18 (aka GOES-west)
observing North and South America. The primary instrument used is the [Advanced Baseline Imager (ABI)](https://www.ncei.noaa.gov/access/metadata/landing-page/bin/iso?id=gov.noaa.ncdc:C01520). The [Product User Guide (PUG) vol. 5](https://www.goes-r.gov/products/docs/PUG-L2+-vol5.pdf) contains information about
available data products and formats.

ODIN currently supports the L2 FDCC (Fire/Hotspot Characerization) data product, with future plans for additional data sets such as geo-color
images and lightining detection. Details about FDCC data can be found in the PUG (pg. 472pp), other available data products are listed
[here](https://github.com/awslabs/open-data-docs/blob/main/docs/noaa/noaa-goes16/README.md) (note that GOES-16 (East) is now replaced by GOES-19
and GOES-18 (West) supports the same data products).

Data is downloaded from the following AWS S3 buckets:

- [GOES-19](https://noaa-goes19.s3.amazonaws.com/index.html)
- [GOES-18](https://noaa-goes18.s3.amazonaws.com/index.html)

which are updated in a 5min interval (data becomes available with +/- 20sec).

The main functions (and general progressions) of this user domain data crate are:

1. timely (minimal latency) data retrieval
2. translation of external data format ([NetCDF](https://www.unidata.ucar.edu/software/netcdf/)) into internal data model
3. async import/notification with import actor
4. web (micro) service for browser based visualization
5. archive replay (TBD)


## modules

- the main `lib` module contains the common data model and general (non-application specific) functions to download and translate
  respective AWS data sets
- the `geo` module holds functions to compute geodetic coordinates from GOES-R scan angles
- `live_importer` does the download schedule computation and realtime data import from AWS S3. It also contains definition of
  respective configuration data
- `actor` holds the import actor definition that makes the internal data model available in an actor context that provides three
  action points (see [odin_action])
  - init (taking the initial data as action input)
  - update (for each new data set)
  - on-demand snapshot (requested per message, taking the whole current data as action input)
- `geo_clr` retrieves ABI Cloud and Moisture Imagery products, renders GeoColor images from them and contains the
  `GoesrGeoClrActor` that does this periodically (see below)
- `glm` reads GLM-L2-LCFA lightning data, computes Flash Extent Density (FED) grids and contains the `GoesrGlmActor`
  that publishes FED frames and flash batches (see below)
- `goesr_service` has the `GoesrService` (formerly `GoesrHotspotService`) for hotspots, optional GeoColor imagery and
  optional GLM lightning data, including the GeoColor WMS (`GoesrGeoClrWms`) and the server actions of the
  `GoesrGeoClrActor` and `GoesrGlmActor`
- `errors` has the error type definition for the `odin_goesr` crate

## tool executables

- `download_goesr_data` bin - this is both for testing the download schedule and for retrieving raw data during production
- `read_goesr_hotspots` bin - this is a test and production tool to translate single downloaded files into the internal data format
- `show_goesr` bin - stand-alone server with hotspots, GeoColor imagery (`--geoclr <config>`, default
  `goesr_geoclr.ron`) and GLM lightning (`--glm <config>`, default `goesr_glm.ron`). `show_goesr_hotspots` only shows
  hotspots, `show_goesr_glm` only shows GLM lightning data
- `read_goesr_glm` bin - reads GLM-L2-LCFA files, prints flash statistics (`--flashes` lists them) and saves the
  accumulated FED grid as GeoTIFF (`--tif <path>`) or as published (smoothed, sqrt encoded) PNG (`--png <path>`,
  `--smooth-km <sigma>`)
- `get_goesr_geoclr` bin - retrieves the products of the most recent (or `--at <time>`) complete scans needed for GeoColor,
  `--compare` lists the sizes of the latest scans for all sectors and sources
- `render_goesr_geoclr` bin - renders GeoColor GeoTIFFs from retrieved products (native fixed grid, `--lat-lon` or
  two-satellite `--mosaic <dir>`) and prints timing/size statistics

## example executables

- `goesr_actor` example - this shows how to instantiate and connect a [`GoesRHotspotImportActor`]

## GLM lightning

The Geostationary Lightning Mapper (GLM) `GLM-L2-LCFA` product is published as NetCDF-4 files of 20 sec each (~400kB,
180 files per hour and satellite) under `GLM-L2-LCFA/<year>/<doy>/<hour>/` of the NOAA S3 buckets. Files are
contiguous and do not overlap: a flash is only written (with all its groups and events) once it is complete, i.e. it is
reported exactly once in the file in which it ended (events can precede the file start time by a few seconds). Files
show up on S3 ~10-30 sec after their end time. They are read with the GDAL multidimensional API (also from memory).

GLM does not observe ground strike points (it sees the cloud top and does not discriminate between intra-cloud and
cloud-to-ground flashes). We therefore publish two products:

- **Flash Extent Density** (FED) - the number of flashes that cover a grid cell within an accumulation window (see
  [Flash Extent Density](#flash-extent-density-fed) below)
- **flashes** - energy weighted flash centroids with time, optical radiant energy, area and duration

The `GoesrGlmActor` (config `goesr_glm.ron`) has a download task per satellite that retrieves the files of the last
`init_duration` and then polls every `poll_interval`. Files are read, filtered (`bbox`, `good_only` quality) and their
sparse FED contribution is computed in a blocking task (~10ms per file). Every `fed_update_interval` (default 2min) the
actor publishes a FED frame of the last `fed_window` (default 5min) as 8bit greyscale PNG (~6-55kB for CONUS). Every
`flash_update_interval` (default 1min) it publishes the new flashes as compact JSON (`[[time,lat,lon,energy_fJ,area_km2,duration_ms],..]`). It keeps `max_frames` frames per
satellite and flash batches for `flash_history`. Published files are stored in `<cache>/odin_goesr/glm/` (cleared on
start) and served by the `GoesrService` as immutable files under `<app>/goesr/glm/<file>`.

To avoid pushing data to clients that don't display it, the websocket messages are only small notifications:
`glmSnapshot` (satellites, all frames and batches), `glmFedFrame` and `glmFlashBatch` (added frame/batch and removed file
names). Browsers retrieve the files only for satellites that have FED or flashes enabled in the "lightning" panel.
Applications integrate it with

```rust,ignore
let glm = spawn_goesr_glm_actor( &mut actor_system, hserver.clone(), "glm", odin_goesr::load_config("goesr_glm.ron")?)?;
let svc_list = svc_list.add( build_service!( => GoesrService::new( hotspot_sats).with_glm( glm)));
```

The "lightning" panel lists the satellites with "FED" and "flash" checkboxes (initial values from `fedSats` and
`flashSats` in `odin_goesr_config.js`) and the FED frames of enabled satellites. At most one frame per satellite is
displayed: the newest one ("follow latest") or - if a frame is selected - the frames of all enabled satellites that are
closest to its time (lock step for loops). The "FED time" and "flashes" columns of the satellite list are updated
from the notifications even if FED or flashes of a satellite are not displayed (showing the latest frame time and the
number of announced flashes within the fade time). FED frames are shown as single image layer above the base map and
GeoColor (see below). Flashes are point primitives with size scaled by area, fill and outline colors by optical radiant energy or age (`flashFillBy`, `flashOutlineBy` with `flashEnergyColors` and
`flashAgeColors`), fading out and removed after `flashFadeMin`. FED opacity and flash fade time can be changed in the
"display parameters" panel.

### Flash Extent Density (FED)

FED is the number of flashes that illuminated a given area within an accumulation time window (flashes per cell and window).
A flash consists of many GLM events (pixels that detected an optical pulse), and FED counts each flash only once per
cell, no matter how many of its events covered that cell. In contrast to flash *centroids* FED therefore shows the
spatial extent of lightning activity, which is an area attribute: long horizontal flashes (e.g. in stratiform regions
or anvils) cover large areas with low counts, whereas convective cores show up as compact areas with high counts. FED
is mostly used to

- identify and track the most active storm regions (FED cores are good indicators of strong updrafts)
- follow storm evolution (rapid increases of FED indicate intensification)
- show where lightning - and hence lightning caused fire ignitions - is likely to occur, as regional background
  information for fire detection products

FED does not show ground strike points. GLM observes optical emissions at the cloud top and cannot discriminate
between intra-cloud and cloud-to-ground flashes, and its pixels are ~8km at nadir (~10km over CONUS, up to ~14km at
the edge of the field of view). Precise ground strikes require ground based lightning detection networks.

#### NOAA approach

NOAA's operational GLM gridded products (FED, Minimum Flash Area, Total Optical Energy - see Bruning et al. 2019,
*Meteorological imagery for the Geostationary Lightning Mapper*, JGR Atmospheres, and the `glmtools` package) are
computed on the 2km ABI fixed grid (geostationary projection) in 1min intervals, which are accumulated into multi
minute windows for display (e.g. the 5min FED loops on the STAR GOES image viewer). Event footprints are the exact
GLM pixel polygons, obtained from pixel corner lookup tables on the lightning ellipsoid. The resulting cell values are
displayed as is, i.e. they show the blocky shapes of the GLM pixels on the 2km grid.

#### ODIN approach

ODIN is a client-server architecture, i.e. we can make use of balancing import/pre-processing and rendering between
different tiers. While we want to retain the area shapes of FED we also want to reduce the amount of required
server computation and server-client bandwidth, plus allow the user to locally adapt the display (e.g. by adjusting
FED opacity). We therefore chose a modified approach for approximate FED display as shown in the following diagram:

<img class="mono" src="../img/glm-fed.svg" width="90%"/>

Here are the main points of our approach:

1. **footprints** - we use a regular lat/lon grid (`fed_cell_deg`, default 0.02° ~ 2km) within a configured `bbox`
   and approximate the footprint of each event by a square GLM pixel centered at the event position. The pixel size
   is computed from the nadir size (`nadir_pixel_km`, default 8km), the slant range and the view angle, capped at
   1.75 times the nadir size (14km). This does not need the GLM pixel corner lookup tables
2. **per file FED** - each 20sec GLM file is turned into a sparse list of non-zero cells. Each flash increments
   each cell whose center is inside of the footprint of at least one of its events once. Since GLM files do not
   overlap (each flash is reported once, in the file in which it ended) we can simply add file contributions
3. **window accumulation** - every `fed_update_interval` (default 2min) the server adds the sparse contributions of
   the files within the last `fed_window` (default 5min). Updates every 20sec are not required since
   FED is statistical background information for regions, not temporally/spatially precise event information.
4. **smoothing** - the accumulated grid is smoothed with a Gaussian kernel (`fed_smooth_km` sigma, default 2.5km,
   longitude sigma adjusted for latitude) to remove the blocky appearance of the GLM pixel lattice. Smoothing (~6ms
   for CONUS) is only applied around non-zero cells. It reduces peaks slightly (e.g. 182 to 147 flashes per cell in a
   strong storm) but keeps the extent of active areas
5. **encoding** - the smoothed values are stored as 8bit greyscale PNG with a square root encoding (`encoding:
   "sqrt16"`, `count = (v/16)²`, values < 0.25 are 0, counts are clipped at ~254). This has a resolution of 1/16
   flash around 1 flash, i.e. at the lowest color thresholds where linear 8bit encoding would show steps after
   interpolation. FED frames are sparse and compress well (~6kB at night, ~55kB for an active CONUS afternoon)
6. **notification** - the server only sends small websocket notices with the PNG file name, clients retrieve the
   (immutable, cacheable) PNG only for satellites for which the user requested FED display
7. **interpolation and colors** - the browser crops the PNG to the area with data, upsamples the encoded values by
   `fedUpsample` (default 2, bilinear, limited by `fedMaxImageSize` and the GPU texture size), and only then maps
   them to colors with the `fedColors` scale. Applying color thresholds to interpolated values gives smooth color
   boundaries at ~1km display resolution without increasing the download size, which emulates a 2km FED cell
   resolution while still indicating that FED is an area attribute

The main differences to NOAA products are the approximated (square) pixel footprints, the lat/lon grid and the
smoothing. Our FED values are therefore comparable but not identical to NOAA FED, and are intended for display
(situational awareness), not for quantitative analysis.

Our FED approach also serves as a general example of how to approximate significantly more expensive contour
generation and display for sparse data sets (GeoJSON contours for typical storms could easily require 50-100x 
more storage/bandwidth and cause compute/memory spikes). We might therefore refactor the code at some point to
make it more generic.

## GeoColor

The `geo_clr` module (configs `goes_18_geoclr.ron`, `goes_19_geoclr.ron`) creates GeoColor imagery (true color by day,
IR clouds/low clouds/nightscape by night) from ABI bands 1 (0.47µm), 2 (0.64µm), 3 (0.86µm), 7 (3.9µm) and 13
(10.3µm). Sources are either the single band `ABI-L2-CMIP<sector>` files (native band resolution: 0.5km for C02, 1km
for C01/C03, 2km for IR) or the multi band `ABI-L2-MCMIP<sector>` file (all 16 bands at 2km). Sectors are `Conus` (CONUS
for GOES-19, PACUS for GOES-18, every 5min), `Meso1`/`Meso2` (every 1min) and `FullDisk` (every 10min).

Rendering follows GeoColor V2.0 (Miller et al. 2020, [doi:10.1175/JTECH-D-19-0134.1](https://doi.org/10.1175/JTECH-D-19-0134.1)):

- **day** - reflectance factors are divided by cos(solar zenith), Rayleigh corrected and log10 scaled (truncated to
  0.025-1.2, normalized over -1.6..0.176). The green band is synthesized as `0.45*blue + 0.45*red + 0.10*veggie` (Bah et
  al. 2018, [doi:10.1029/2018EA000379](https://doi.org/10.1029/2018EA000379), configurable). CIRA uses an AHI derived LUT
  plus a ~7% veggie "hybrid green" adjustment instead, which is not public. Rayleigh correction is an analytic single
  scattering path reflectance with two-stream transmittances and spherical albedo (optical depths from Hansen & Travis
  1974), reduced by up to 70% for cold cloud tops (C13 283K..233K) as in GeoColor. Sun position uses the NOAA (Spencer)
  series, view geometry is computed from the fixed grid projection. The sensor independent parts (geometry, Rayleigh
  correction, log scaling and the RGBA strip writer) are in the `odin_gdal::truecolor` module, which is shared with the
  Sentinel-3 OLCI (and future VIIRS) true color mosaics of `odin_orbital`
- **night** - C13 IR clouds (min temperature 200-220K depending on latitude) over C13-C07 low clouds (light blue,
  BTD 1.0-4.5K, suppressed below 230K) over a constant nightscape color. City lights, terrain and the land/sea mask of
  GeoColor are not included (they need static global datasets)
- **day/night** - blended with `N(cos(sza))[0.1,0.3]^1.5`

Output is an RGBA GeoTIFF with overviews, either on the native fixed grid (geostationary SRS) or on a lat/lon grid. Lat/lon
output can blend scans of two satellites, preferring the one with the smaller view zenith angle with a linear transition
over a view zenith angle difference of `blend_vza_deg` (10°). Parallax of high clouds is not corrected.

Measurements for 11/20/2026 (`get_goesr_geoclr --compare`, M4 Max release build, ~30MB/s download):

| sector (per satellite) | CMIP (5 bands) | MCMIP | interval |
|------------------------|----------------|-------|----------|
| Conus/PACUS | 101-106MB day, 33MB night | 57-60MB | 5min |
| Meso1/Meso2 | 6.3-7.6MB | 4.0-4.8MB | 1min |
| FullDisk | 600-650MB | 356-362MB | 10min |

i.e. CONUS CMIP is ~15-20GB/day per satellite (visible bands compress well at night). MCMIP saves ~40% bandwidth but
has 4x fewer pixels than the 1km CMIP image and 16x fewer than 500m. Rendering a GOES-19 CONUS scan:

| output | read | render | write (compression, size) | peak memory (GDAL cache 64MB / default) |
|--------|------|--------|---------------------------|-------------|
| 500m native (10000x6000, sharpened, default) | 0.41s | 0.60s | 0.78s WEBP 19.6MB, 1.4s DEFLATE 159MB | 600 / 850MB |
| 1km native (5000x3000) | 0.41s | 0.18s | 0.18s WEBP 4.6MB (1.3MB night) | 580 / 650MB |
| 2km native from MCMIP (2500x1500) | 0.13s | 0.03s | 0.8s DEFLATE 10.5MB | 180MB |
| 500m lat/lon GOES-18+19 mosaic (16698x7347) | 0.84s | 2.6s | 1.2s WEBP 24.8MB | 930MB / 1.4GB |

The default is 500m with WEBP (quality 85) compression, `resolution_m: 1000.0` selects the 1km mode. Lossless
compression of the 500m image is 103MB (LZMA), 112MB (ZSTD), 119MB (DEFLATE) or 75MB (WEBP lossless) without overviews,
lossy WEBP is 25MB (quality 95, PSNR 41.8dB), 15MB (85, 38.6dB) or 10MB (75, 36.1dB), JPEG/YCbCr with mask is similar
to WEBP at the same PSNR. Compression and overviews use all CPUs. The peak memory range depends on `GDAL_CACHEMAX`.

Images are rendered and written in strips of 512 rows (one row of GeoTIFF tiles), i.e. there is no full RGBA image in
memory (the in-memory version needed 1.9GB for the 500m mosaic) and runtime is unchanged. Memory is dominated by the
raw band data (225MB per CMIP CONUS scene, mostly the 0.5km C02 band) and the GDAL block cache, which keeps written
tiles until the file is closed (limited to 256MB by the default `odin_gdal` config `gdal.ron`, the GDAL default would be
5% of RAM). Mesoscale sectors (1000x1000km) are ~1/15 of CONUS. Product files are not needed after rendering, i.e.
disk space is mostly the rendered time steps (e.g. 12 WEBP compressed 500m CONUS images ~240MB).

FDCC (hotspots), CMIPC and MCMIPC are products of the same CONUS/PACUS scans (every 300s, starting at hh:m1:18). All of
them become available on S3 ~3min after scan start (median 176-190s per file). The five CMIP bands are complete a
median 10-20s (max 30s) after the FDCC file of the same scan (measured over 28 scans of both satellites, 11/20/2026).

### GeoColor actor and service

The `GoesrGeoClrActor` (config `goesr_geoclr.ron`) handles the satellites of its `satellites` GeoClrConfigs. Each
satellite has a download task that retrieves the `init_scans` most recent complete scans on startup and then checks for
the next scan at last scan start + scan interval (300s CONUS, 60s mesoscale, 600s full disk) + median availability
latency (~190s) + `check_delay`, retrying every `retry_delay`. If it falls behind only the `init_scans` newest scans are
retrieved. The actor renders one time step at a time in a blocking task:

- `output: Native` - one fixed grid image per satellite and scan (products "G18", "G19")
- `output: Mosaic( bounds: (west,south,east,north))` - one lat/lon image per time slot from the time matched scans of all
  satellites (product "mosaic"). Slots are rendered once all satellites have the scan, or after `max_wait` with the scans
  that are available

Rendered time steps are stored as `<cache>/odin_goesr/geoclr/images/geoclr__<product>__<date>.tif` (WEBP compressed with
overviews up to 64x). The actor keeps `max_steps` per product, removes the product files after rendering (unless
`keep_files`) and restores time steps from the image directory on startup. The default 500m CONUS mosaic of GOES-18 and
GOES-19 takes ~4s per time step (~1.07GB peak memory with the default 256MB GDAL cache) and ~22-25MB of disk.

The `GoesrService` serves the time steps as dynamic `rgba` layers (see [`odin_gdal`](../odin_gdal/odin_gdal.md)) of the
`<app>/goesr/wms` endpoint (layer names are the file stems). Websocket messages are `geoclrSnapshot` (all time steps,
newest first) and `geoclrUpdate` (added time step and removed layer names). Applications integrate it with

```rust,ignore
let geoclr = spawn_goesr_geoclr_actor( &mut actor_system, hserver.clone(), "geoclr", odin_goesr::load_config("goesr_geoclr.ron")?)?;
let svc_list = svc_list.add( build_service!( => GoesrService::new( hotspot_sats).with_geoclr( geoclr)));
```

The GOES-R window has one panel per product category. The "geocolor" panel (on top) lists the time steps (product, scan
time, age) with a "show" checkbox column. At most one time step is displayed - it is set with its "show" checkbox, by
selecting it (also with the list controls below the list, the clear button hides it) or by "follow latest" (display the
newest time step and follow new ones). Showing anything but the newest time step resets "follow latest". The imagery is
only visible if the GOES-R layer is shown (layer panel checkbox, which also controls hotspots) - the displayed time step
stays selected while the layer is hidden. The GeoColor opacity is set in the "display parameters" panel, which also has
the hotspot display settings. Initial "follow latest" and opacity values are set in `odin_goesr_config.js`. The GeoColor layer replaces the base map, i.e. it
is inserted directly above the base map layers and below overlays and data layers such as NEXRAD (see
`odinCesium.addImageryLayerAboveBase`). Since Cesium selects imagery levels based on terrain tiles (which on high DPI
displays shows 256 pixel tiles at about half the screen resolution), GeoColor tiles are declared as 256 pixel tiles but
requested as `256 * oversample` pixel images (`odin_goesr_config.js`, default 2). This doubled the measured sharpness at
the zoom level where image cells match screen pixels (from 49% to 78% of a cubic resample of the image) without changing
the tile levels of other imagery. The "hotspots" panel combines the data sets (selecting one populates the
hotspot list), hotspots (selecting one populates the history) and hotspot history lists.
