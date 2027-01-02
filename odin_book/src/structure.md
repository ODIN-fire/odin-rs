# Overall Project Structure

As the name implies `odin-rs` is a [Rust](https://www.rust-lang.org/) project that uses [Cargo](https://doc.rust-lang.org/cargo/)
as its primary build tool. This mostly defines the directory structure.

The `odin-rs` project is structured as a [Cargo workspace](https://doc.rust-lang.org/book/ch14-03-cargo-workspaces.html) project
that contains 

- system- and application domain crates (e.g. `odin_actor`)
- tool crates (e.g. `odin_mkslides`)
- the ODIN book (`odin_book`)

The primary purpose of the workspace is to ensure all crates use consistent versions of the key external dependencies
(e.g. libraries such as [tokio](https://docs.rs/tokio/latest/tokio/)). Since `odin-rs` has a large number of 3rd party
dependencies it is crucial to define them in one place (the toplevel `Cargo.toml`).

## Toplevel Directory Structure

```
.
└── odin-rs/
    ├── Cargo.toml               Cargo workspace configuration
    ├── odin_<name>/             odin-rs crates (see below)
    ├── ...
    └── odin_book/               sources of this documentation
        ├── book.toml            mdbook configuration
        ├── src/                 book source tree
        │   ├── <crate-doc>/     chapters (linking to crate/doc/)
        │   ├── *.md
        │   └── img/             diagrams
        └── theme/               book theme 
```

## Crate Directory Structure

```
.
└── odin-rs/
    └── odin_<crate>/            odin crate (system, domain or tool)
        ├── Cargo.toml           Cargo crate configuration
        ├── src/                 Rust source tree
        │   ├── *.rs
        │   └── bin/             executable sources of this crate
        │       └── *.rs
        ├── examples/            example sources of this crate
        │   └── *.rs
        ├── tests/               test sources
        ├── resources/           test data
        ├── doc/                 crate documentation (also linked from odin_book)
        │   └── *.md
        ├── configs/             odin-rs specific module configuration sources (shared)
        │   └── *.ron              in Rust Object Notation
        └── assets/              served assets of this crate (shared) 
            └── *.js, *.svg, ..
```
## ODIN Crate Dependencies

The `odin_*` crates form a layered dependency graph. Applications only depend on the domain crates they integrate, domain
crates build on a small set of shared infrastructure crates, and everything rests on the system crates:

<img class="mono" src="./img/odin-crate-deps.svg" width="100%"/>

- **system crates** (dark) - build support (`odin_build`, `odin_macro`), common utilities (`odin_common`), the actor
  system (`odin_actor`, `odin_action`, `odin_job`) and the web server (`odin_server`)
- **infrastructure crates** (medium gray) - shared functions used by many domain crates: geospatial data processing
  (`odin_gdal`, `odin_dem`, `odin_image`), the virtual globe (`odin_cesium`), shared items (`odin_share`), the weather
  forecast service abstraction (`odin_wx`), periodic cache cleanup (`odin_scrub`) and ML image inference (`odin_onnx`)
- **domain crates** (light gray) - import, processing and display of specific data sources or models (e.g.
  `odin_orbital`, `odin_goesr`, `odin_lookout`, `odin_wind`, `odin_elmfire`). Domain crates can be built on top of other
  domain crates (e.g. `odin_elmfire` uses `odin_wind`, `odin_nfdrs` and `odin_fems`)
- **application crates** (white, bold) - executables that combine domain crates into a single server
  (`odin_live`, `odin_live_aus`, `odin_live_fire`)

Arrows point from a crate to its dependencies. The diagram only shows direct `odin_*` dependencies that are not implied
by other edges (transitive reduction), e.g. `odin_orbital` also depends on `odin_server` and `odin_common` directly.
Dashed edges are optional dependencies that are enabled by crate features (e.g. local terrain support of `odin_cesium`).
Development and build dependencies, external crates and tool crates (`odin_mkslides`, `odin_servedoc`, `odin_webrun`, `odin_gpshub`) are not
shown.

The diagram is created from `cargo metadata` output with [Graphviz](https://graphviz.org/) (`tred` for the transitive
reduction and `dot` for the layout) by the `odin_book/doc/mkdeps.py` script. It has to be re-generated if crate
dependencies change (new crates also have to be added to the system/infrastructure sets of the script if they belong
to these categories):

```shell
python3 odin_book/doc/mkdeps.py
```
