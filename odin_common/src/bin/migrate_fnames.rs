/*
 * Copyright 2026 Peter Mehlitz
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *    http://apache.org
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

//! one-time migration of persistent (ODIN created) data files in `ODIN_ROOT/data/` to the
//! [ODIN filename convention](https://odin-fire.org/book/conventions.html) as implemented by `odin_common::fname`:
//!  - `odin_lookout/snapshot/**`: `<cam>__<YYYY-mm-dd_HHMMSS>__<zoom>__<az>.<ext>` -> `<cam>__<YYYY-mm-dd-HHMMSS>__<zoom>x__<az>deg.<ext>`
//!    (images and their annotation files)
//!  - `odin_lookout/vsh/**`: `<id>__<lon>_<lat>_<height>.geojson.gz` -> `<id>__<lon>_<lat>__<height>m.geojson.gz`
//!  - `odin_orbital/snapshot/**`: `[<event>__]<YYYY-mm-dd>{_|T}<HHMM>[Z]{_|__}<sat>..` -> `[<event>__]<YYYY-mm-dd-HHMMz>__<sat>..`
//!
//! Files that do not match the old patterns are not changed, existing target files are never overwritten. The default is
//! a dry run that only lists the renames, use `--apply` to rename. Servers that use these directories should not run
//! during the migration

use std::{fs, path::{Path, PathBuf}};
use anyhow::{Result, anyhow};
use chrono_tz::America::Los_Angeles;
use regex::Regex;
use odin_common::{define_cli, fname::FilenameParser};

define_cli! { ARGS [about="migrate_fnames - rename persistent ODIN data files to the current ODIN filename convention"] =
    apply: bool [help="rename files (default is a dry run that only lists renames)", long],
    data_dir: Option<String> [help="ODIN data dir (default is $ODIN_ROOT/data)"]
}

lazy_static! {
    static ref LOOKOUT_IMG_RE: Regex = Regex::new( r"^([A-Za-z0-9_-]+?)__(\d{4}-\d\d-\d\d)_(\d{6})__(\d+)__(\d+)\.(.+)$").unwrap();
    static ref LOOKOUT_VSH_RE: Regex = Regex::new( r"^(.+?)__(-?\d+\.\d+)_(-?\d+\.\d+)_(\d+)\.(geojson(?:\.gz)?)$").unwrap();
    static ref ORBITAL_SNAP_RE: Regex = Regex::new( r"^((?:.+__)?)(\d{4}-\d\d-\d\d)[T_](\d{4})Z?(?:__|_)(S2[A-C])(.*)\.([^.]+)$").unwrap();
}

type Migration = fn(&str)->Option<String>;

fn main()->Result<()> {
    let data_dir = match &ARGS.data_dir {
        Some(dir) => PathBuf::from( dir),
        None => PathBuf::from( std::env::var("ODIN_ROOT").map_err( |_| anyhow!("no data dir argument and no ODIN_ROOT set"))?).join("data")
    };
    if !data_dir.is_dir() { return Err( anyhow!("data dir {data_dir:?} does not exist")) }

    let migrations: [(&str, Migration); 3] = [
        ("odin_lookout/snapshot", lookout_image_name),
        ("odin_lookout/vsh", lookout_vsh_name),
        ("odin_orbital/snapshot", orbital_snapshot_name),
    ];

    let mut n_total = 0;
    for (sub_dir, migration) in migrations {
        let dir = data_dir.join( sub_dir);
        if dir.is_dir() {
            let n = migrate_dir( &dir, migration)?;
            println!("{} {n} files in {dir:?}", if ARGS.apply { "renamed" } else { "would rename" });
            n_total += n;
        }
    }
    if !ARGS.apply && n_total > 0 { println!("dry run - use --apply to rename") }
    Ok(())
}

fn migrate_dir (dir: &Path, migration: Migration)->Result<usize> {
    let mut n = 0;
    let mut entries: Vec<PathBuf> = fs::read_dir( dir)?.flatten().map( |e| e.path()).collect();
    entries.sort();

    for path in entries {
        let Some(fname) = path.file_name().and_then( |f| f.to_str()) else { continue };
        if fname.starts_with('.') { continue } // hidden and AppleDouble ("._*") files

        if path.is_dir() {
            n += migrate_dir( &path, migration)?;

        } else if let Some(new_name) = migration( fname) {
            let new_path = dir.join( &new_name);
            if new_path.exists() {
                eprintln!("ERROR: not renaming {path:?}, target {new_name} already exists");
                continue
            }
            println!("  {fname} -> {new_name}");
            if ARGS.apply {
                fs::rename( &path, &new_path)?;
                let apple_double = dir.join( format!("._{fname}")); // non-native (e.g. exFAT) volumes on macOS
                if apple_double.is_file() { fs::rename( &apple_double, dir.join( format!("._{new_name}")))?; }
            }
            n += 1;
        }
    }
    Ok(n)
}

fn lookout_image_name (fname: &str)->Option<String> {
    let c = LOOKOUT_IMG_RE.captures( fname)?;
    let new_name = format!("{}__{}-{}__{}x__{}deg.{}", &c[1], &c[2], &c[3], &c[4], &c[5], &c[6]);

    let p = FilenameParser::try_new_with_ext( &new_name, &c[6]).ok()?;
    (p.len() == 4 && p.local_hms_dtg( 1, &Los_Angeles).is_ok() && p.float_unit( 2, "x").is_ok() && p.float_unit( 3, "deg").is_ok())
        .then_some( new_name)
}

fn lookout_vsh_name (fname: &str)->Option<String> {
    let c = LOOKOUT_VSH_RE.captures( fname)?;
    let new_name = format!("{}__{}_{}__{}m.{}", &c[1], &c[2], &c[3], &c[4], &c[5]);

    let p = FilenameParser::try_new_with_ext( &new_name, &c[5]).ok()?;
    (p.len() == 3 && p.geo_point(1).is_ok() && p.length(2).is_ok()).then_some( new_name)
}

fn orbital_snapshot_name (fname: &str)->Option<String> {
    let c = ORBITAL_SNAP_RE.captures( fname)?;
    let new_name = format!("{}{}-{}z__{}{}.{}", &c[1], &c[2], &c[3], &c[4], &c[5], &c[6]);

    let p = FilenameParser::try_new( &new_name).ok()?;
    let i = if c[1].is_empty() { 0 } else { 1 };
    p.hmz_dtg(i).is_ok().then_some( new_name)
}
