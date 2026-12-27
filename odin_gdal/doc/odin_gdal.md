# `odin_gdal`

[GDAL](https://gdal.org/en/stable/index.html) is the prevalent native (`odin-rs`-external) library to read, translate and modify geospatial data sets, supporting a wide range of formats (NetCDF, hdf5, tiff, png, jpeg, webp and many more). It is one of the key dependencies of `odin-rs`.

The role of `odin_gdal` is to simplify import and use of this complex library by means of adding utility functions and tools on top of the underlying [gdal](https://crates.io/crates/gdal) crate that does the linking to the native gdal libraries.

While the GDAL functionality is crucial and a de-facto standard the use of a large native library (that itself has a large native
dependency graph) through a infrequently updated interface crate is problematic. Please see the 
[GDAL version support and migration strategy](#gdal-version-support-and-migration-strategy) section at the end of this page for our mitigation approach.

### process wide GDAL settings

`odin_gdal` applies its `GdalConfig` (`configs/gdal.ron`) when the crate is loaded (before `main`, i.e. before GDAL
allocates its block cache). Currently this is the max size of the GDAL raster block cache (`GDAL_CACHEMAX`):

```ron
GdalConfig( cache_max: Some(Mb(256)) ) // or Some(Percent(<% of RAM>)), None for the GDAL default (5% of RAM)
```

The cache holds blocks of all open datasets, e.g. tiles of WMS layers and of written GeoTIFFs until they are closed. The
GDAL default can be very large on servers, which causes memory spikes when large rasters are written (e.g. 1.43GB instead
of 1.07GB peak memory for an `odin_goesr` 500m GeoColor mosaic). An explicit `GDAL_CACHEMAX` environment variable takes
precedence over the config value. Invalid configs are reported on the console.


### WMS Server

The `wms_srv` module provides a generic [WMS](https://www.ogc.org/standards/wms/) implementation for large (tiled)
GeoTIFF datasets that computes GetMap images on demand, i.e. without derived data products such as tile sets. It
supports the WMS subset required by `Cesium.WebMapServiceImageryProvider` (GetMap for WMS 1.1.1 and 1.3.0, PNG images,
GetFeatureInfo with GeoJSON responses) plus generated GetCapabilities. Requested areas are warped (nearest neighbour, preserving the data cells) into memory
and colorized according to the requested WMS style:

- `cmap` : value lookup tables for categorical 8 or 16 bit integer data. Color maps are data source specific and read
  by a `cmap::CmapReader` function that is provided by the respective data source crate
- `alpha` : a single color (vendor specific `COLOR=RRGGBB` parameter) with the value mapped to the alpha channel, for
  continuous integer or float data. The value range is configured and can be overridden with `VRANGE=min,max`
- `rgba` : pre-rendered 8 bit RGB(A) imagery (e.g. satellite images such as `odin_goesr` GeoColor), warped with bilinear
  resampling. Since the warp itself does not use overviews, images are rendered from the dataset overview level that
  matches the requested resolution (datasets should have overviews), which keeps zoomed out requests fast

Nodata pixels (declared band nodata, configured nodata values, nodata color map entries and NaN) are rendered with the
vendor specific `NDCOLOR=RRGGBBAA` color (transparent by default). `wms_srv::WmsService` contains the request handlers
for WMS and color map legend requests, including image caching, a configurable limit for concurrent image computations
and transparent images for requests that are much coarser than the data resolution. Data source crates only have to
add the configuration (`wms_srv::WmsConfig`) and the routes for their `odin_server::spa::SpaService` implementation -
see [`odin_landfire`](../odin_landfire/odin_landfire.md) for an example.

Layers are either static (configured in `WmsConfig::layers`) or dynamic, i.e. added and removed at runtime with
`WmsService::add_layer(..)` and `WmsService::remove_layer(..)`. This is used for data sets that change over time such
as downloaded time series (each time step is a separate layer, see [`odin_nexrad`](../odin_nexrad/odin_nexrad.md)).
Replacing or removing a layer also removes its cached images. Layers are shared (`Arc`), i.e. requests that are
already processing a removed layer still complete.

GetFeatureInfo responses are GeoJSON FeatureCollections with one Point feature per queried layer that has `layer`,
`value` (null for nodata), `nodata` and `name` properties (color map entry name for categorical data). Values are read
from the original datasets, i.e. they do not depend on any rendering parameters.

The pixel buffer colorization functions are in the `cmap` module.

### Building GDAL from Source

Although it is recommended to install GDAL through native platform package managers it is possible to build from source, which
is available on https://github.com/OSGeo/gdal.git an documented [here](https://gdal.org/en/stable/development/building_from_source.html).

You can either build a shared or a static gdal library, but keep in mind that a static build requires to add - depending on build configuration -
all referenced sub-dependencies (tiff, netcdf, hdf5, jpeg etc.). This can be a daunting task.

The procedure to do a shared library build follows this scheme:

```shell
mkdir ~/opt
cd ~/opt
git clone https://github.com/OSGeo/gdal.git
...
cd gdal
mkdir build
cd build
cmake -DCMAKE_BUILD_TYPE=Release -DBUILD_PYTHON_BINDINGS=OFF -DBUILD_JAVA_BINDINGS=OFF -DBUILD_APPS=OFF -DCMAKE_INSTALL_PREFIX=install ..
...
cmake --build .
...
cmake --build . --target install
...
```

Depending on the native package management that was used for installing GDAL dependencies you might have to add cmake build opts such
as `-DCMAKE_CXX_FLAGS="-I/opt/homebrew/include`.

To use the library in your `odin-rs` builds you need to set respective environment variables:

```shell
export GDAL_VERSION=...
export GDAL_HOME=$HOME/opt/gdal/build/install # based on example above - adapt to your install location
export DYLD_LIBRARY_PATH=$GDAL_HOME/lib
```

Since we change an external library it is recommended to run `cargo clean` before any subsequent `cargo build` or `cargo run`.

### GDAL version support and migration strategy

Using native GDAL causes two kinds of problems for `odin-rs`:

1. GDAL is a native library with a large internal graph of independently changing native libraries (netCDF, HDF5,
   libtiff, PROJ, OpenJPEG, ..). Breaking changes in this graph often only show up at runtime (e.g. the bogus HDF5
   error messages for in-memory netCDF reads, see `silence_hdf5_current_thread()`).
2. GDAL is used through the [gdal](https://crates.io/crates/gdal) interface crate, which is updated infrequently. At
   the same time the GDAL versions provided by platform package managers differ: macOS (homebrew) is at GDAL 3.13 and
   a 3.12 installation is hard to get, whereas Linux and Windows package managers mostly provide 3.12 and not 3.13.
   The two versions are not fully compatible (e.g. `GDT_Byte` was renamed to `GDT_UInt8` in 3.13, and the
   `#define GDT_Byte GDT_UInt8` compatibility macro is not picked up by `bindgen`).

To get out of this situation we follow a three step strategy:

1. adapt the current GDAL and `gdal` crate use so that ODIN builds and runs with both GDAL 3.13 (macOS) and 3.12
   (Linux, Windows)
2. encapsulate the use of `gdal` and `gdal_sys` in `odin_gdal`. Other crates must not use any of their types or
   functions directly, i.e. `odin_gdal` provides its own types and functions for everything ODIN needs
3. once this is achieved we will explore pure Rust alternatives for GDAL (e.g. the [terrio](https://crates.io/crates/terrio)
   crate) to implement the `odin_gdal` interface, with the goal of 
   
Version-dependent GDAL constructs belong in `odin_gdal`, never in client crates. Do not use
`gdal_sys` constants that differ between GDAL versions (such as `GDALDataType::GDT_Byte` / `GDT_UInt8`). Use the
version-independent `gdal` crate abstractions instead (e.g. `<u8 as GdalType>::gdal_ordinal()`), since the `gdal`
crate selects the right constant at build time.

#### `odin_gdal` abstraction layer (step 2)

The public `odin_gdal` API must not expose `gdal` or `gdal_sys` types. Its abstractions (defined in `odin_gdal/src/lib.rs`)
follow what ODIN crates actually do with GDAL, not the GDAL object model, so that they can later be implemented with
a different backend (step 3):

- **values instead of handles**: most clients open a raster, read whole bands into typed buffers, compute, and
  create/write a raster with geotransform, CRS and nodata. This is represented by owned values
  - `Crs` - coordinate reference system definition (EPSG code, WKT or PROJ string)
  - `GeoGrid` - raster size, geotransform and `Crs`
  - typed band data with per band nodata values, and a `PixelType` enum for the stored type
- **typed options instead of GDAL strings**: output format, compression, tiling, overviews, quality and resampling
  are ODIN enums/structs, i.e. clients don't use driver names, `CslStringList`s or GDAL creation option strings
- **streaming writer** for large rasters that are written in strips (e.g. `odin_goesr` GeoColor mosaics)
- **operations as functions** on values or paths: warp, translate, rasterize, contour (e.g. `contour_polygons()`),
  viewshed, gridding and nodata filling, with results as ODIN values (e.g. polygons as `[x,y]` point rings) or files
- **coordinate transformation** between `Crs`s (`CrsTransform`)
- **netCDF/HDF5 reader** for groups, variables and attributes of files or in-memory data (GOES-R, Sentinel-3)
- **error type** without wrapped GDAL errors

The raster value API currently consists of:

- `PixelType` (`U8`..`F64`) and the `Pixel` trait for the corresponding Rust types (with `from_f64`/`to_f64` conversions)
- `GeoGrid` - `width`, `height`, `geo_transform` and an optional `Crs` (`None` for plain images), with `north_up(..)`,
  `bounds()`, `geo_rect()` (for geographic grids) and `window(..)` helpers
- `BandInfo` - per band nodata, description, scale/offset, metadata (default domain `(key,value)` pairs such as
  `GRIB_ELEMENT`) and RGBA color palette. Band infos read from files also have the stored pixel type, block size and
  number of overviews
- `RasterInfo` - grid, driver name (`format`, e.g. `"GTiff"` or `"GRIB"`), pixel type, `BandInfo`s and dataset metadata
  of a file, read with `read_raster_info(path)`. Bands can be looked up by metadata with `find_band(&[(key,value)])`
- `Raster<T>` - grid, row-major values, `BandInfo` per band and dataset metadata. Read with `read_raster(path, bands)` or
  `read_raster_window(path, bands, x0, y0, width, height)` (band numbers are 1-based, an empty slice selects all bands,
  values are converted to `T`) and written with `write_raster(path, &raster, &opts)`. Rasters provide value
  operations such as `value_range(..)`, `percentile_range(..)`, `exterior_data_bounds(..)` (cell bounds of the
  valid values), `crop(..)` and `replace_value(..)`
- `WriteOptions` - `RasterFormat` (`GTiff`, `Cog`, `Png`, `Jpeg`, `Webp`), `Compression`, quality (100 is lossless for
  WEBP images), tile size, overview `Resampling` and explicit overview levels, predictor, threads and world files
  (`.wld` + `.prj` for image formats). `WriteOptions::for_path(..)` picks the format from the file extension
- `RasterWriter<T>` - incremental GeoTIFF writer for rasters computed in row strips (`write_band_rows(..)` or pixel
  interleaved `write_interleaved_rows(..)`), finished with `finish()`

- `RasterReader` - open raster for repeated windowed (optionally resampled) reads of rasters that don't fit into
  memory, e.g. DEM VRTs. Readers are `Send` but not `Sync` (use a reader per thread or a pool)
- `WarpTarget` and `warp_raster(&raster, &target)` - reprojection/resampling of in-memory rasters to a target `Crs`,
  bounds, size or resolution with `Resampling` and nodata settings. `warp_file(src, dst, &target, &opts)` warps
  files (or VRTs) into files (`dst` can be `src`), optionally copying band metadata
- `MemFile` - in-memory (`/vsimem/`) file for data that is read with GDAL drivers (e.g. downloaded JPEG2000 tiles),
  removed when dropped
- `apps::{translate_file, warp_files, warp_files_to_raster, rasterize_file, tile_index_file}` - path based wrappers
  of the GDAL utilities (`gdal_translate`, `gdalwarp`, `gdal_rasterize`, `gdaltindex`) that take the utility command
  line arguments
- `fill_nodata_raster(&mut raster, max_dist, smoothing, alg)` - interpolation of nodata cells
- `grid::grid_scatter(&grid, xs, ys, values, &alg)` - interpolation of scattered points into a `Raster<T>`
- `contour::write_contour_polygons(&raster, band, interval, ..)`, `write_fixed_level_contour_lines(..)` and
  `write_fixed_level_contour_polygons(..)` - contour files for a raster band
- `colorize::cmap_raster(&raster, band, pct_range, colors)` - RGBA raster of a band colorized with a color map
- `draw::{draw_.., fill_..}(&mut raster, primitive, value)` - draw (rasterize) `odin_common::geo` primitives into all
  (or selected) bands of a raster, and `geo_line_string_coverage(&grid, ..)`/`geo_ellipse_coverage(&grid, ..)` for the
  per cell coverage of buffered lines and ellipses
- `AttributeTable` and `read_attribute_table(path, band)` - raster attribute tables (e.g. Landfire class colors)
- `CrsTransform` - point and bounds transformation between two `Crs`s (always in x=east/lon, y=north/lat order)
- `NcFile` - netCDF/HDF5 reader for files (`open(path)`) or in-memory data (`from_bytes(name,data)`, e.g. downloaded
  from S3). It provides global and variable attributes, variable shapes, raw values (`read_var::<T>`) and physical
  values with CF `scale_factor`/`add_offset` applied (`read_var_scaled`). It also applies the temporary HDF5 silencing workaround
  (`silence_hdf5_current_thread()`, for bogus HDF5-DIAG messages of in-memory reads), i.e. clients don't have to
- `OdinGdalError` - errors of the GDAL backend are reported as text (`OdinGdalError::Gdal`), i.e. the error type does
  not contain `gdal` crate types

Rasters are written to a temporary file in the target directory that is renamed when complete, i.e. readers never see
partial files and failed or dropped writes leave nothing behind. GeoTIFF/COG store a single nodata value for all bands,
which is why writing rasters with different per band nodata values in these formats is an error.

All client crates are migrated, i.e. no crate outside of `odin_gdal` uses `gdal` types or `odin_gdal` functions that
take or return them. `odin_gdal` does not re-export `gdal` types anymore, which means the compiler enforces this
boundary (only `odin_gdal` itself, including its binaries and tests, can use the `gdal` crate).

Lazy, windowed access to large (tiled, overview based or mosaic) datasets stays internal to `odin_gdal` modules
(`wms_srv`, `geods`, `dem`). These have the highest backend specific risk and are not part of the client API.

The remaining public `odin_gdal` functions that take `gdal` types (e.g. `Dataset` based helpers in `lib.rs`, `warp`,
`geods`, `dem`) are internal building blocks of the value API. They cannot be used by other crates (which don't
depend on `gdal`) and will be removed or made crate private when `odin_gdal` gets a different backend (step 3).
