# odin_build

`odin_build` is a library crate that is used in a dual role both for utility functions called by ODIN crate specific 
[build scripts](https://doc.rust-lang.org/cargo/reference/build-scripts.html) and at application runtime to locate resources and global directories.

## Background
The primary use of ODIN is to create servers - either interactive web-servers or edge-servers used by other applications. To that end ODIN servers support four general categories of data: 

1. configs - essential runtime invariant configuration data (e.g. URIs and user credentials for external servers)
2. assets - essential runtime invariant data that is served/used by ODIN (e.g. CSS and Javascript modules for web servers) 
3. data - global persistent data for ODIN applications that can change independently of the ODIN application using them
4. cache - global transient data for ODIN applications (e.g. cached responses from proxied servers)

Configs and assets are essential **resources**, i.e. applications can rely on their existence (but not their values). For `data` and `cache` we only guarantee that respective directories exist at runtime - the use of those directories is up to individual applications.

Common to all categories is that such data can change independently of the ODIN Rust sources using them and hence do need a consistent, well defined lookup mechanism used throughout all ODIN applications. That mechanism is implemented in `odin_build`, mostly through four functions:

- `❬crate❭::load_config<C> (file_name: &str)->Result<C>` (`C` being the type of the requested, deserializable config struct)
- `❬crate❭::load_asset (file_name: &str)->Result<Bytes>`
- `odin_build::data_dir()->&'static PathBuf`
- `odin_build::cache_dir()->&'static PathBuf`

The reason why the first two functions reside in the crates defining respective resources is that we also support stand-alone ODIN applications that can be distributed as single executable files, without the need to install (potentially sensitive) resource files (e.g. containing user authentication for 3rd party servers). This seems to be incompatible with that resource values can be changed independently of ODIN Rust sources. 

To reconcile the two requirements we support a general build mode for ODIN applications that takes (at build-time) resource files and generates statically linked Rust sources from them. Generating source fragments for such **embedded resources** is done by build scripts utilizing functions provided by `odin_build`. The data flow is as follows:


```diagram
      ┌────────────────┐                                                            
      │crate odin_build│                                                            
      └──────┬─────────┘                                                            
             │          ┌─────────────────────┐                                     
             │          │ crate my_crate      │        [cargo]                            
             │          │                     │      $OUT_DIR (../target/❬mode❭/build/A-../out/)                                  
             │          │   Cargo.toml (0)    │    ┌─────────────┐                  
             ╰──────────┼─► build.rs  ───(1)──┼───►│ config_data │                  
                        │   src/              │    └┬───▲──▲─────┘                  
                        │  ╭─ lib.rs ◄───(2)──┼─────╯   ╎  ╎
                        │  │  ...             │         ╎  ╎
                        │ (3) bin/            │         ╎  ╎
                        │  ╰─►  my_app.rs     │         ╎  ╎          [user]
                        │     ...             │         ╎  ╎        $ODIN_ROOT/         
                        │   configs/ ╶╶╶╶╶╶╶╶╶┼╶╶╶╶╶╶╶╶╶╯  ╰╶╶╶╶╶╶     configs/          
                        │     my_config.ron   │   internal or external    my_crate/             
                        └─────────────────────┘         resource             my_config.ron

```

This involves several steps:

### (0) declaration of embeddable resources in Cargo.toml manifest of owning crates
The first step is to specify package meta data for embeddable resource files in the crates owning them (henceforth called **resource crate**):

```toml
[[bin]]
name = "my_app"

[package.metadata.odin_configs]
my_config = { file="my_config.ron" }
...
[package.metadata.odin_assets]
my_asset = { file="my_asset.js", bins=["my_app"] }

[features]
embedded_resources = []
...
```

The `embedded_resource` feature should be transitive - if the resource crate in turn depends on other ODIN resource crates we have to pass-down the feature like so: `embedded_resources = ["❬other-odin-crate❭/embedded_resources" …]`

### (1) creation of embedded resource data
This step uses a build script of the resource crate to generate embedded resource code by calling functions from `odin_built`, showing its role as a build-time library crate:

```rs
 use odin_build;

 fn main () {
     odin_build::init_build();
     odin_build::create_config_data().expect("failed to generate config_data");
     odin_build::create_asset_data().expect("failed to generate asset_data");
 }
```

This is the standard build script of resource crates, which is provided as `odin_build::build_resources()`, i.e. the
`build.rs` of most resource crates is just `fn main () { odin_build::build_resources() }`. Build scripts have to be
inside of the crate directory (otherwise the crate cannot be packaged).

Note that using embedded resources requires the `embedded_resources` [feature](https://doc.rust-lang.org/cargo/reference/features.html) when building resource crates since it involves conditional compilation (more specifically feature-gated `import!(❬embedded-resource-fragment❭)` calls).

ODIN stores all embedded resource data in compressed format. Depending on resource file type data might be minified before compression.

Resources that are declared with `encrypt=true` are additionally encrypted (see [Encrypted Resources](#encrypted-resources)).

### (2) declaration of resource accessor functions in resource crates
At application runtime we use two macros from `odin_build` that expand into crate-specific public `load_config(…)` and `load_asset(…)` functions mentioned above.

```rs
use odin_build::{define_load_config,define_load_asset};

define_load_config!{}
define_load_asset!{}
...
```

If the application was built with the `embedded_resources` feature the expanded `load_config(…)` and `load_asset(…)` functions conditionally import the resource code fragments. 

### (3) use of resources
Using resource values at runtime is done through calling the expanded `load_config(…)` and `load_asset(…)` functions, which only require abstract resource filenames (not their location). The application source code is fully independent of the build mode:

```rs
fn main() {
    odin_build::set_bin_context();
    ...
    let config: MyConfig = load_config("my_config.ron")?;
    ...
    let asset: &Vec<u8> = load_asset("my_asset.js")?;
}
```

## Resource Lookup
We use the same algorithm for each individual resource file lookup during build-time and application run-time. This algorithm is implemented in `odin_build::find_resource_file(…)` and based on two main directory types of ODIN:

- **root directories**
- **workspace directories**

### ODIN Root Dir
A **root-dir** is a directory that contains resource data that is kept outside of the source repository. ODIN applications are not supposed to rely on anything outside their root-dir but the user can control which root-dir to use (there can be several of them, e.g. for development and production)

We detect the root-dir to use in the following order:

1. whatever the optional environment variable `ODIN_ROOT` is set to
2. the parent of a workspace dir **iff** the current dir is (within) an ODIN workspace and this parent contains any of `cache/`,
   `data/`, `configs/` or `assets/` sub-dirs. This is to support a self-contained directory structure during development, not
   requiring any environment variables
3. a `$HOME/.odin/` otherwise - this is the normal production mode

An ODIN **root-dir** can optionally contain other sub-directories such as the ODIN **workspace-dir** mentioned below.

```diagram
.
└── ❬odin-root-dir❭/
    ├── configs/                        read-only data deserialized into config structs
    │   ├── ❬resource-crate❭/
    │   │   ├── ❬resource-file❭
    │   │   └── ...
    │   └── ❬bin-crate❭/
    │       └── ❬resource-crate❭/
    │           ├── ❬resource-file❭     bin specific override
    │           └── ...
    ├── assets/                         read-only binary data served by ODIN app
    │   ├── ❬resource-crate❭/...
    │   └── ❬bin-crate❭/...
    │
    ├── data/                           persistent runtime data for ODIN apps
    │   └── ...
    │
    ├── cache/                          transient runtime data for ODIN apps
    │   └── ...
    │
    └── ... (e.g. odin-rs/)             optional dirs (ODIN workspace-dir etc.)
```

### ODIN Workspace Dir
The **workspace-dir** is the top directory of an ODIN source repository, i.e. the directory into which the `odin-rs` Github repository was cloned. While the primary content of a **workspace-dir** are the ODIN crate sources, such crates *can* contain
configs and assets in case those should be kept within the source repository. This is typically the case for crates that serve/communicate with Javascript module assets - here we want to make sure asset and related ODIN Rust code are kept together.

The **workspace-dir** is the topmost dir that holds a Cargo.toml, starting from the current dir.

A **workspace-dir** follows the normal cargo convention but adds optional `configs/` and `assets/` sub-directories to respective workspace crates:

```diagram
.
└── ❬odin-workspace-dir❭/
    ├── Cargo.toml                     ODIN workspace definition    
    ├── ❬crate-dir❭/
    │   ├── Cargo.toml                 including odin_configs and odin_assets metadata
    │   ├── build.rs                   calling odin_build functions
    │   ├── src/...                    normal Cargo dir structure
    │   │
    │   ├── configs/                   (optional) in-repo config resources for this crate
    │   │   ├── ❬resource-file❭
    │   │   └── ...
    │   └── assets/                    (optional) in-repo asset resources for this crate
    │       ├── ❬resource-file❭
    │       └── ...
    ├── ...                            other ODIN crates
    └── target/...                     build artifacts   
```


With those directory types we can now define the resource file lookup algorithm:

### File Lookup Algorithm
For each given tuple

 - root-dir (ODIN_ROOT | workspace-parent | ~/.odin)
 - (optional) workspace-dir 
 - resource type ("configs" or "assets"), 
 - resource filename, 
 - resource crate and 
 - (optional) bin name + crate
 
 check in the following order:

1. root-dir / resource-type / bin-crate / bin-name / resource-crate / filename
2. root-dir / resource-type / resource-crate / filename
3. workspace-dir / resource-type / bin-crate / bin-name / resource-crate / filename
4. workspace-dir / resource-type / resource-crate / filename

This is implemented in the `odin_build::find_resource_file(…)` function which returns an `Option<PathBuf>`.

### Runtime Resource Lookup Algorithm

At application runtime we optionally extend the above file system lookup mechanism by checking for an embedded resource within the resource-crate **iff** no file was found with the above algorithm.

By setting a runtime environment variable `ODIN_EMBEDDED_ONLY=true` we can force the lookup to only consider embedded resources (i.e. to ignore resource files in the file system).

This lookup is performed for each resource separately, i.e. it is not just possible but even usual to have resources to reside in different locations (root dir and workspace dir). Typically only configs with user settings or credentials are kept outside the repository whereas assets are kept within. The main exception would be development/test environments.

## Encrypted Resources

Stand-alone applications with embedded resources contain the resource data in their executable. For sensitive configs
(e.g. credentials for 3rd party servers or [edge server access keys](../odin_server/auth.md#edge-server-access-protection))
this is only acceptable if the executable is protected. **Encrypted resources** remove this requirement - they are
stored in encrypted form and decrypted at runtime after the user who starts the application has entered a pass-phrase
**once**. This acts as a master password for applications that depend on a number of sensitive configs.

### Decisions

| topic | decision |
|-------|----------|
| encryption library | [`age`](https://crates.io/crates/age) (X25519 public key recipients) |
| key type | public/private key pairs - users only share their public keys |
| recipients | each resource can be encrypted for several recipients (users) |
| user interaction | one pass-phrase prompt per application run (unlocks the user's private key) |
| scope | embedded configs and assets, and optionally encrypted resource files (`<file>.age`) |

The previous `pgp` based mode was removed because of its large dependency impact. `age` is a small, Rust-native
library that supports public key recipients, multiple recipients per file and pass-phrase protected identity (private
key) files.

Public key encryption avoids shared secrets for applications that are built for specific users: the builder only needs
the public keys of the users, and each user unlocks the application with their own private key.

### Data flow

```diagram
   [user]                                 [builder]                                 [user]
   odin_keygen                            bob --embed ...                           my_app
     │                                      │                                         │
     ├─► ~/.odin/identity.age               │  ODIN_ENCRYPT_RECIPIENTS=age1...,age1...│
     │   (private key, protected by         │                                         │
     │    user pass-phrase)                 ▼                                         │
     │                                    build.rs: create_config_data()              │
     └─► age1... (public key) ──────────►   resource with encrypt=true:               │
                                            compress ─► encrypt for recipients        │
                                            ─► embedded resource data ───────────────►│ first encrypted resource access:
                                                                                      │  prompt pass-phrase (once)
                                                                                      │  decrypt identity (in memory)
                                                                                      │  decrypt ─► decompress ─► resource
```

### Key generation and the `odin_keygen` tool

Each user creates a key pair once with the `odin_keygen` tool (part of `odin_build`):

- the private key is stored in an identity file (default `$ODIN_IDENTITY` or `~/.odin/identity.age`, owner-only
  permissions) that is encrypted with a pass-phrase chosen by the user (min 8 characters)
- the public key (`age1…`) is printed and given to whoever builds applications for this user

```manpage
odin_keygen [--identity <path>] [--no-passphrase] [--force]     create identity, print public key
odin_keygen --show [--identity <path>]                          print public key of existing identity
odin_keygen --encrypt <file> [--recipients <keys-or-file>]      create <file>.age (default recipients:
                                                                $ODIN_ENCRYPT_RECIPIENTS or own identity)
odin_keygen --decrypt <file>.age [--identity <path>]            decrypt into <file> (owner-only permissions)
```

`--no-passphrase` creates an unprotected identity file, which is only intended for servers that are started without a
terminal. `--encrypt` and `--decrypt` are used to create and edit [encrypted resource files](#encrypted-resource-files).

### Build time

Resources are marked for encryption in the `Cargo.toml` metadata of the resource crate:

```toml
[package.metadata.odin_configs]
spacetrack = { file="spacetrack.ron", encrypt=true }
```

If embedded resources are built (`ODIN_EMBED_RESOURCES`) `create_config_data()` and `create_asset_data()` compress
(and process) such resources as usual and then encrypt them for all recipients given in `ODIN_ENCRYPT_RECIPIENTS`
(comma or whitespace separated list of public keys, or the path of a file containing them - lines starting with '#'
are ignored). The build fails if a resource has `encrypt=true` but no recipients are specified. The builder never needs
any private key. Build scripts are re-run if `ODIN_ENCRYPT_RECIPIENTS` (or the recipients file) changes.

### Runtime

- the expanded `load_config(..)` and `load_asset(..)` functions decrypt `is_encrypted` entries before decompressing them
  (decrypted assets are cached)
- the user identity is kept in a process wide store of `odin_build`. On first use the identity file is located
  (`ODIN_IDENTITY` environment variable or `~/.odin/identity.age`), the user is prompted for the pass-phrase (without
  echo, max 3 attempts) and the decrypted private key is kept in memory only. All subsequent encrypted resources are
  decrypted without further prompts. The identity store is locked during unlocking, i.e. there is only one prompt even
  if several threads access encrypted resources concurrently
- the prompt should not happen within (background) actors. Since configs are normally loaded during application startup
  this is usually the case automatically. Applications that only have encrypted assets (which can be loaded lazily)
  should call `odin_build::unlock_resources()` at startup. Note that the build script flag for automatic unlocking that
  was considered in the design is not implemented since embedded resources are defined per resource crate, i.e. the
  application has no global view of them
- servers that are started without a terminal can use an identity file without pass-phrase (a warning is printed if
  the file is accessible by other users). Pass-phrases are not read from environment variables
- an embedded resource that is marked as encrypted can **not** be overridden by an unencrypted resource file (the file
  is ignored with a warning) - otherwise everybody with write access to the file system could replace sensitive configs.
  It can be overridden by an encrypted resource file
- `odin_build::set_identity(..)` sets the identity explicitly (e.g. for tests or applications with their own key
  management)

### Encrypted resource files

The same mechanism is used for resource files: if the [file lookup](#file-lookup-algorithm) finds a `<file>.age` for
a requested `<file>` its contents are decrypted with the user identity. Encrypted resource files take precedence over
unencrypted ones. This provides protected storage of sensitive configs (e.g. client access keys) on servers with
untrusted file systems, without having to embed them:

```shell
$> odin_keygen --encrypt $ODIN_ROOT/configs/odin_orbital/spacetrack.ron && rm $ODIN_ROOT/configs/odin_orbital/spacetrack.ron
```

### Implementation

- `odin_build/src/encrypt.rs` - recipients, encryption/decryption, identity files and the process wide identity
- `create_config_data()`, `create_asset_data()` (build time) and the `define_load_config!` / `define_load_asset!`
  macros (runtime)
- `odin_build/src/bin/odin_keygen.rs`
- tests: `odin_build/tests/test_encrypt.rs` (multiple recipients, identity files), `odin_server/tests/test_encrypted_config.rs`
  (encrypted config files). Embedded encrypted configs were tested with an `auth_admin` build (`ODIN_EMBEDDED_ONLY`,
  missing identity, ignored unencrypted override)

## ODIN Environment Variables

At runtime, ODIN applications use the following optional environment variables:

- `ODIN_ROOT` - the ODIN root directory to use
- `ODIN_EMBEDDED_ONLY` - use only embedded configs, no file system lookup
- `ODIN_BIN_SUFFIX` - optional suffix for binary name (can be used to differentiate multiple concurrent 
   `ODIN_BIN_NAME`/`CARGO_BIN_NAME` processes)
- `ODIN_RELOAD_ASSETS` - if set asset lookup is not cached (useful for debugging javascript modules)
- `ODIN_KEEP_AWAKE` - prevent machine from going to sleep while application is running (value is comma separated list of "display","idle","sleep")
- `ODIN_TRACE`- enable tracing sinks at runtime (comma separated list of `log` and `console`, see the odin_actor "Tracing" section)
- `ODIN_IDENTITY` - path of the user identity file for [encrypted resources](#encrypted-resources) (default `~/.odin/identity.age`)

Note that if you use `ODIN_ROOT` to run applications outside of a workspace-dir (i.e. outside of a clones repository directory) you 
have to make sure your application does not rely on a config or asset that is normally kept in the repository - all configs and assets
have to be copied into `ODIN_ROOT` in this case. 

At build-time, ODIN uses the following environment variables to provide build script input

- `ODIN_BIN_CRATE` - set manually or by ODIN build tool
- `ODIN_BIN_NAME` - set manually or by ODIN build tool
- `ODIN_EMBED_RESOURCES` - set manually or by ODIN build tool
- `ODIN_ENCRYPT_RECIPIENTS` - public keys (or file with public keys) for [encrypted resources](#encrypted-resources)
- `OUT_DIR` - automatically set by cargo
- `CARGO_PKG_NAME` - automatically set by cargo
- `CARGO_BIN_NAME` - automatically set by cargo for bin target


## ODIN build tools

To further simplify building applications with embedded resources `odin_build` includes a tool that automates setting required environment variables, calling cargo and reporting embedded files:

```manpage
bob [--embed] [--root ❬dir❭] [❬cargo-opts❭...] ❬bin-name❭
  --embed      : build binary with embedded resources
  --root ❬dir❭ : set ODIN root dir to embed resources from
```

Using this tool is optional. ODIN applications can be built/run through normal cargo invocation but in this case resources are not embedded without manually setting the above `ODIN_..` build-time environment variables and the `embedded_resources` feature.

Although provided by the `odin_common` crate the `duplicate_dir` command line tool can be used to duplicate nested `ODIN_ROOT` directory trees. Use
the `--link-files` option to create root dirs that only override some config/asset files and otherwise link to an existing root dir:

```manpage
duplicate_dir [FLAGS] [OPTIONS] <source-dir> <target-dir>

FLAGS:
    -h, --help          Prints help information
    -l, --link-files    only use symbolic (soft) links for files
    -V, --version       Prints version information

OPTIONS:
    -e, --exclude <exclude>...    exclude file or directory matching glob

ARGS:
    <source-dir>    root directory to duplicate
    <target-dir>    directory to duplicate to (will be created/overwritten)
```
