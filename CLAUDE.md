# ODIN (odin-rs) – notes for Claude Code agents

ODIN is a Rust workspace of independent crates (one per data source or function, e.g. odin_goesr, odin_orbital,
odin_nexrad) built on an actor framework (odin_actor) with browser UIs (odin_server + CesiumJS). Read
`odin_book/src/` (mdBook) for architecture and conventions before larger changes; each crate has its own
`<crate>/doc/<crate>.md`.

## build & test

- Build/check single crates: `cargo check -p <crate>`, `cargo test -p <crate> --test <name>`. Full workspace or
  `--release` builds take many minutes - prefer `cargo check` and run long builds in the background.
- Applications are binaries that are run from their crate dir: `cargo run --release --bin show_<x>`.
- Don't set RUSTFLAGS or change toolchain/native package versions (GDAL, HDF5, netCDF come from the OS package
  manager and can't be pinned per project).
- JS assets have no build step. Check syntax with `node --check` (copy ES modules to a `.mjs` file first).

## runtime layout

- Everything at runtime lives below `$ODIN_ROOT`: `configs/<crate>/*.ron`, `assets/<crate>/`, `data/<crate>/` and
  `cache/<crate>/`. Configs are loaded with `odin_build::load_config(..)`.
- Tests and experiments use a temporary ODIN_ROOT: real directories for anything that is written, symlinks only for
  read-only inputs. Never write to the real ODIN_ROOT data/cache dirs of the developer.
- Use your own ports for test servers. Don't stop processes or servers you didn't start. Clean up test artifacts.

## coding rules

### configuration errors

Configuration errors (e.g. missing or unreadable files referenced by a config, invalid config values, failed
initialization of a configured data source) always have to be printed to the console with
`odin_common::report_config_error(..)` (or `eprintln!`), in addition to the optional logging macros
(`error!`, `warn!`, ..). Logging might not be enabled, and silently dropping a data source because of a config error
is not acceptable. Report the offending path/value in the message, and check configured resources early (e.g.
`DemSource::check()` when a client is constructed) instead of only failing on first use.

### GDAL use

`odin_gdal` encapsulates GDAL. Other ODIN crates must not depend on the `gdal` or `gdal-sys` crates (no entries in
their `Cargo.toml`, no `gdal::`/`gdal_sys::` references, no raw GDAL C calls). They only use the `odin_gdal` value
API (`Raster`, `GeoGrid`, `Crs`, `RasterReader`, `WriteOptions`, `warp_raster`, `NcFile`, ..., see
`odin_gdal/doc/odin_gdal.md`). If something is missing, add it to `odin_gdal` (abstractions in `odin_gdal/src/lib.rs`)
without exposing `gdal` types in its public signatures. This keeps the GDAL 3.12/3.13 differences in one place and
lets us replace the GDAL backend later (e.g. with a pure Rust crate). Within `odin_gdal`, version dependent GDAL
constants (e.g. `GDT_Byte`/`GDT_UInt8`) must not be used directly.

### semantic types

Use Rust's "zero cost abstraction" principle to enforce semantic consistency with the type system wherever
possible/appropriate (see "semantic types" in `odin_book/src/conventions.md`). Exported types and functions (public
fields, parameters, return values, config fields) use `odin_common` geo types (`GeoPoint`, `GeoRect`, `BoundingBox`,
`Latitude`, `Longitude`), `uom` quantities (`Length`, ..) and `chrono`/`std::time::Duration` instead of
non-descriptive built-in types such as `f64` or `[f64;4]`. Built-in types are OK for module internal code, and where the
abstraction would imply significant runtime overhead (e.g. per-pixel raster functions, copying of large aggregates) or
does not fit the semantics (e.g. raster grid coordinates/geo transforms in arbitrary CRS units). Keep existing
serialized formats with serde adapters (e.g. `odin_common::geo::wsen_degrees`, `odin_common::uom::ser_length_as_meters`)
and check untrusted input when it is parsed.

### general

- External dependencies (crates) fall into three tiers (see also `odin_book/src/design_principles.md`):
  (a) shared 1st tier (strategic) dependencies such as gdal, tokio, axum, reqwest, uom and serde. ODIN always has to be
  compatible with the latest versions of these crates.
  (b) shared 2nd tier dependencies, i.e. crates used by more than one odin crate (or anticipated to become shared).
  ODIN should strive to use their latest versions.
  (c) local dependencies that are only used by a single odin crate. These can be kept in the respective crate's
  `Cargo.toml`.
- Tier (a) and (b) dependencies are declared (with version and common features) in the `[workspace.dependencies]`
  section of the workspace `Cargo.toml`, and dependent crates reference them as `<dep> = { workspace = true }`
  (adding crate specific `features` there if needed). This avoids linking different versions of the same dependency.
  Before adding a dependency, check if the workspace already has it (or an alternative).
- Version conflict workarounds for tier (a) and (b) dependencies (e.g. using the github source of `gdal` instead of
  its crates.io release) are only acceptable temporarily. They have to be pinned to a specific commit (`rev = ".."`),
  since `Cargo.lock` is not checked in, and need a comment explaining when they can be reverted.
- Config fields with the same purpose in different configs use the same name and type.
- Helpers shared between modules of a crate go into its `lib.rs`, cross-crate helpers into the lowest common crate
  (odin_common, odin_gdal, odin_server).
- Tests go into `<crate>/tests/`, never into inline `#[cfg(test)]` modules. Tests only assert values they define
  themselves - shipped config files are only parse-checked.
- Don't write tests that reach into the living ODIN_ROOT tree (or anywhere else outside the repository) - they have to
  pass on a fresh checkout without ODIN_ROOT (GitHub CI). Complex test data goes into `<crate>/resources/`. Tests only
  write into temp dirs they clean up: `odin_build::TestDir` if they just need a directory, `odin_build::TestRoot` (a
  temporary ODIN_ROOT) if storing files below ODIN_ROOT is part of the tested functionality. Use unique file names,
  tests of the same binary run concurrently (see the "tests" section of `odin_book/src/conventions.md`).
- New files get an Apache 2.0 license header with the copyright of their author. Don't copy the NASA header of older
  files into new files (see CLAUDE.local.md for the exact header of the respective developer).
- Don't rename or move persistent data (files below `$ODIN_ROOT/data`) as part of a code change - point it out instead.
- New crates and functions are documented in `<odin_crate>/doc/<odin_crate>.md`. This file is linked into the book
  as a relative symlink `odin_book/src/<odin_crate>/<odin_crate>.md -> ../../../<odin_crate>/doc/<odin_crate>.md`
  with an entry in `odin_book/src/SUMMARY.md` (see e.g. odin_goesr), i.e. it becomes part of the odin_book.
  Exception: utility crates that hold unrelated shared modules (odin_common, odin_image, odin_job, odin_macro,
  odin_onnx) are documented with rustdoc comments. They only get `doc/*.md` files once stabilized, mainly as rustdoc
  source (`#![doc = include_str!("../doc/<crate>.md")]`) and not primarily as odin_book chapters - unless the docs of
  other crates explicitly refer to them (e.g. for configuration or data directory structure, such as odin_image for
  the super resolution models of odin_lookout and odin_orbital). Such referenced utility crates have to be in the book
  as well, and the referring docs link to their chapter.
- Update the crate doc and the relevant odin_book chapter when changing behavior or UI.
- Don't commit unless asked. Assess and propose before large changes.

## secrets

Configs can contain credentials (API tokens, map keys, account passwords, e.g. for CDSE, space-track, FIRMS or
Cesium Ion). Never print, log, echo or quote their values, and never commit them.

## browser UI (odin_server assets)

- Widgets come from `ui.js`, dialogs from `ui_dialogs.js`, non-modal windows from `ui_windows.js` (ImageWindow mixins,
  SnapshotWindow, SnapshotTree, AttributesWindow). Reuse them instead of hand-written DOM, and use an existing crate
  (e.g. `odin_orbital.js`) as pattern.
- Snapshot/annotation data is edited concurrently by several users (labeling is a group effort). Keep server side
  stamps/conflict checks and websocket broadcasts intact.
- To verify UI changes, serve the assets (or run the crate's show_* binary on a test port) and drive headless Chrome
  through CDP. `odin_book/doc/clip/rec.mjs` and `odin_clip.mjs` have reusable launch/attach/click helpers (also used
  for gallery video clips, see the "Video Clips" chapter of the book).

## known issues

- GDAL netCDF reads of in-memory (`/vsimem/`) or other virtual files print bogus
  `HDF5-DIAG ... H5FD__sec2_open(): unable to open file` messages on threads other than the one that first opened a
  netCDF file. These are not read or S3 download failures. Read netCDF data with `odin_gdal::NcFile`, which calls
  `odin_gdal::silence_hdf5_current_thread()` before opening (temporary workaround, see the "GDAL NetCDF-HDF5
  silencing" region in `odin_gdal/src/lib.rs`).
- Native HDF5 packages are not thread-safe (homebrew HDF5 2.3.1), and concurrent netCDF-4/HDF5 reads crash in libhdf5.
  Open netCDF and HDF5 data only through `odin_gdal::NcFile` or `RasterReader::open_nc_var`, which hold a process wide
  HDF5 lock.
