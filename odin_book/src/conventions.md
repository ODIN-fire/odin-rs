# Conventions

This page describes naming and structure conventions used througout the whole `odin-rs` project.


### crate names

All crates within `odin-rs` are named with a `odin_` prefix (e.g. `odin_actor`). This also applies to the two main
categories of crates:

- system- and application domain crates (e.g. `odin_actor`, `odin_orbital`)
- common tools - those are not necessarily restricted to `odin-rs`. In most cases they contain just a single executable,
  i.e. the crate is named after it (e.g. `odin_mkslides` for the `mkslides` slide deck generator tool). The executable
  keeps the tool name (declared as `[[bin]] name = "mkslides"` in the crate manifest)


### Rust guidelines

We follow the conventions as laid out in the [Rust API Guidelines](https://rust-lang.github.io/api-guidelines/naming.html)
and exemplified in [The Rust Programming Language](https://doc.rust-lang.org/book/).

For starters this means:

- upper *CamelCase* names for types, enum variants and traits
- lower *snake_case* names for functions and modules


### semantic types

We use Rust's "zero cost abstraction" principle to enforce semantic consistency by means of the type system wherever
possible and appropriate (see also [Design Principles](design_principles.md)). Exported types and functions (public
struct fields, function parameters and return values, config fields) should not use non-descriptive built-in types such
as `f64` or `[f64;4]` for values that have units or domain semantics. Instead use

- `odin_common` geo types such as `GeoPoint`, `GeoRect`, `BoundingBox`, `Latitude` and `Longitude` for geographic
  positions and areas
- [uom](https://docs.rs/uom/latest/uom/) quantities such as `Length`, `Velocity` or `Area` for physical values
- `chrono::DateTime<Utc>` and `std::time::Duration` for times and time intervals

These types add value- and consistency- checks (e.g. range checks of latitudes or ordered bounds) and make APIs self
documenting, mostly without runtime cost. Built-in types are OK for module internal code, and where the type
would carry significant runtime overhead, e.g. in per-pixel functions of raster processing that are called millions
of times, or for raster grid coordinates in arbitrary coordinate reference systems (e.g. GDAL geo transforms or UTM
eastings, which must not be normalized like longitudes). Keep an eye on implied copying of aggregates and collections.

Serialized formats don't have to change because of this. If JSON that is exchanged with browser clients or stored in
files uses compact representations (e.g. `[west,south,east,north]` degree arrays) use serde adapters such as
`odin_common::geo::wsen_degrees` and `odin_common::geo::lon_lat_degrees`, or the `odin_common::uom` (de)serializers
(e.g. `ser_length_as_meters` and `de_length_from_meters`), which also check values when they are read. Untrusted input
(e.g. client requests) should be checked when it is parsed (e.g. `GeoRect::try_from_wsen_degrees`).


### function size

Although we don't impose hard limits to function size those should be kept small so that they can be viewed without
scrolling (< 50 loc as a ballpark number). Larger functions should be broken down if it enhances readability. An
exception to this rule are flat functions without much structure but with a high cohesion (e.g. large match expressions).


### code sections

Although module sources should not exceed manageable size (as a rough guideline < 1000 loc>) we encourage
to group module code into semantic sections (e.g. "auxiliary functions"):

```.rs
...
/* #region auxiliary functions ***********************************************************/
...
/* #endregion auxiliary functions */
...
```

This not only visibly groups items but can also be used by IDEs to fold/unfold respective sections (e.g. in
[VS Code](https://code.visualstudio.com/) with the [maptz.regionfolder](https://marketplace.visualstudio.com/items?itemName=maptz.regionfolder)
extension)


### order of top level items

This pertains to the order of type-, trait- and function- definitions inside of modules, which should follow these
rules:

- outside-in - exported top level items should be at the top, in the order of importance (main concepts first)
- call order - function definitions should follow the order in which they call each other
- keep related toplevel items together - the primary intention of this rule is to mimimize the need to scroll/jump around
  within source files but it also reflects the indirect Rust principle of locality 
- types before functions - since functions operate on types those should be defined first


### tests

We keep tests in their dedicated directory, i.e. in the `tests/` directory of the crate (`<crate>/tests/test_<topic>.rs`),
not as `#[cfg(test)] mod tests {..}` inside of source modules. This keeps sources small and focused on functionality
and has the additional benefit that tests can only use the public API of the crate, i.e. they also serve as
examples of how to use it. Tests that require optional crate features should be gated with `#[cfg(feature="..")]`
(either for the whole file or for a module/function within it).

Tests must not reach into the living `ODIN_ROOT` tree of the developer (configs, data, cache), or into any other
location outside of the repository. They have to run on a fresh checkout without an `ODIN_ROOT` (e.g. in the GitHub CI)
and must not modify or depend on local data:

- test data that is too complex to be created by the test itself goes into `<crate>/resources/`
- tests that only need a directory to store files use a `odin_build::TestDir`, which creates a uniquely named
  temporary directory that is removed (with all its contents) when the `TestDir` is dropped, also if the test fails
- tests for which storing files below `ODIN_ROOT` is part of the tested functionality (e.g. cached data products) use a
  `odin_build::TestRoot`, which sets `ODIN_ROOT` to a temporary directory that is removed when the last `TestRoot` of
  the test binary is dropped. It has to be created at the start of the test, before anything accesses `ODIN_ROOT` dirs
- tests don't write into the source tree, and use unique file names (tests of the same binary run concurrently)

Tests should only assert values they define themselves - configs shipped in the crate are only parse-checked.


### data file name pattern

ODIN servers make heavy use of the file system to cache temporary results or generate permanent data. Many `odin-rs` 
crates generate such files that are stored in the `ODIN_ROOT/data/` or `ODIN_ROOT/cache/` directory trees
and can be shared between different modules, crates and external applications. Stored files often have to represent
unique attribute/parameter combination (esp. dates) and should allow

- a consistent encoding scheme
- compatibility with system shells to enter, list, copy and filter filenames
- compatibility with URLs to up/download files
- human readability

To that end we use the following ODIN filename conventions:

(1) ODIN filenames are composed of one or more '__' separated *groups*
(2) ODIN filenames have mandatory filename extensions (the chars following the last '.' in the filename)
(3) characters that collide with OS filename conventions or shells for Linux, Windows and macOS are prohibited
    (esp. '*', ':', ',', ';', '(', ')', '{', '}', '[', ']', '/' and '\')
(4) embedded '-', '_' and '.' single chars are allowed in groups
 - '-' can be used as sign or to replace path separator ('/')
 - '_' can be used to represent space, commas or snake_case strings
 - '.' embedded dot represents decimal point
(5) leading or trailing '_' and embedded '__' are prohibited within groups (they would make group separation ambiguous)
(6) group order depends on primary/secondary sort order and can differ between usages
(7) the use of suffix units is preferred over raw numbers (e.g. "3h" representing a 3 hour duration). Note that
    minutes use a "min" suffix to distinguish them from meters ("m")
(8) clients that parse ODIN filenames need to know group types and formats. They can extract any subset of groups

Some recurring types of groups use numeric elements that should be identifiable, as reflected by these additional rules:

(9) the preferred way to specify spatial reference systems is by [EPSG](https://epsg.io/) number
    (this is encoded/decoded as `epsg_<number>`)
(10) the preferred way to specify geographic locations and bounds is as `GeoPoint` or `GeoRect`
    (this is encoded/decoded as `<lon-deg>_<lat-deg>` and `<west-deg>_<south-deg>_<east-deg>_<north-deg>`)
(11) the preferred way to specify time is as `chrono::DateTime<Utc>` or `chrono::NativeDateTime`
    (e.g. encoded as "2026-12-20-200500z"). Writing/parsing should explicitly specify if UTC time or seconds are required.
    UTC times have a (deliberately lower case) 'z' suffix to make the time part more readable, local times have no suffix
(12) the preferred way to specify duration is as `std::time::Duration` 
    (e.g. encoded as "3d", "6h", "90min" or "25s")

The length of filenames is secondary. Group components and ordering depends on the respective module and should mostly
be chosen to (a) allow unique identification of contents and (b) allow lexicographical ordering in shells to group
related files (e.g. by incident + timestamp).

To support consistent use we provide a `odin_common::fname.rs` module with `FilenameBuilder` and `FilenameParser`
types. Each group type has a `FilenameBuilder::push_<type>(..)` method and a corresponding typed
`FilenameParser::<type>(idx)` getter:

| group type | example | builder / parser |
|---|---|---|
| string (sanitized) | `fw21`, `Mt._Diablo` | `push_str` / `str` |
| list | `ca_dem-srtm_30` | `push_list` / `list` |
| tagged value | `seq_12` | `push_tagged` / `tagged` |
| number | `3.14`, `-42`, `0007` | `push_float`, `push_int`, `push_uint_padded` / `float`, `int`, `uint` |
| number with unit | `3.5x` | `push_float_unit` / `float_unit` |
| length | `30m` | `push_length` / `length` |
| dimensions | `640x480` | `push_dims` / `dims` |
| resolution | `0.0001_0.0001` | `push_res` / `res` |
| date | `2026-12-20` | `push_date`, `push_naive_date` / `date`, `utc_date` |
| UTC date-time-group | `2026-12-20-2005z`, `2026-12-20-200507z`, `2026-12-20-200507123z` | `push_hmz_dtg`, `push_hmsz_dtg`, `push_hmsfz_dtg` / `hmz_dtg`, `hmsz_dtg`, `hmsfz_dtg` |
| date-time-group without zone | `2026-12-20-2005`, `2026-12-20-200507`, `2026-12-20-200507123` | `push_hm_dtg`, `push_hms_dtg`, `push_hmsf_dtg` / `hm_dtg`, `hms_dtg`, `hmsf_dtg` |
| local date-time-group | `2026-12-20-1205` | `push_local_hm_dtg`, `push_local_hms_dtg` / `local_hm_dtg`, `local_hms_dtg` |
| duration | `25s`, `90min`, `6h`, `3d`, `1500ms` | `push_secs_duration`, `push_mins_duration`, `push_hours_duration`, `push_days_duration`, `push_duration` / `secs_duration`, `mins_duration`, `hours_duration`, `days_duration`, `duration` |
| geographic point | `-122.123_37.456` | `push_geo_point` / `geo_point` |
| geographic bounds | `-122.50_37.25_-121.75_38.00` | `push_geo_rect`, `push_bbox` / `geo_rect`, `bbox` |
| spatial reference system | `epsg_4326` | `push_epsg` / `epsg` |
| UTM zone and bounds | `utm_10S`, `utm_10S_550000_4180000_560000_4190000` | `push_utm_zone`, `push_utm_rect` / `utm_zone`, `utm_rect` |
| hash | `3f2a9c0e5b7d1146` | `push_hash` / `hash` |

Filenames are finished with `finish(ext)` (the extension can have several parts, e.g. "geojson.gz", which are parsed with
`FilenameParser::try_new_with_ext(..)`). Directory names and shared file stems are created with `finish_stem()`.

Persistent data files that were created before this convention was implemented by `odin_common::fname` can be renamed
with the `migrate_fnames` tool of `odin_common` (dry run by default, `--apply` to rename).
