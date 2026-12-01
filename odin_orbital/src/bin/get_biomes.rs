/*
 * Copyright 2026 Peter Mehlitz
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *    http://apache.org
 *
 * Unless required by applicable law or agreed to in writing, software distributed under
 * the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND,
 * either express or implied. See the License for the specific language governing permissions
 * and limitations under the License.
 */

//! command line tool to create the global biome map (`ODIN_ROOT/data/odin_orbital/resolve_biomes.tif`) from the
//! RESOLVE Ecoregions 2017 dataset (CC-BY 4.0). The ~150MB shapefile zip is downloaded, rasterized and then removed
//! (unless `--keep` is specified)

use std::{fs, path::PathBuf, time::Instant};
use anyhow::{Result, anyhow};
use odin_build::pkg_data_dir;
use odin_common::define_cli;
use odin_orbital::biome::{RESOLVE_URL, default_biome_map_path, rasterize_resolve};

define_cli! { ARGS [about="create the global biome map from RESOLVE Ecoregions 2017"] =
    force: bool [help="re-create an existing biome map", short, long],
    keep: bool [help="keep the downloaded zip file", short, long],
    zip: Option<PathBuf> [help="use an already downloaded Ecoregions2017.zip", long],
    output: Option<PathBuf> [help="output file (default: <data-dir>/resolve_biomes.tif)", short, long]
}

#[tokio::main]
async fn main()->Result<()> {
    odin_build::set_bin_context!();

    let dst = ARGS.output.clone().unwrap_or_else( default_biome_map_path);
    if dst.is_file() && !ARGS.force {
        println!("biome map {} already exists (use --force to re-create)", dst.display());
        return Ok(())
    }
    if let Some(dir) = dst.parent() { fs::create_dir_all( dir)? }

    let (zip_path, downloaded) = match &ARGS.zip {
        Some(p) => (p.clone(), false),
        None => {
            let p = pkg_data_dir!().join("Ecoregions2017.zip");
            if !p.is_file() {
                println!("downloading {RESOLVE_URL} ..");
                let t0 = Instant::now();
                let client = reqwest::Client::new();
                let tmp = p.with_extension("zip.tmp");
                let len = odin_common::net::download_url( &client, RESOLVE_URL, None::<&Vec<(String,String)>>, &tmp).await
                    .map_err( |e| anyhow!("failed to download {RESOLVE_URL}: {e}"))?;
                fs::rename( &tmp, &p)?;
                println!("downloaded {:.1} MB in {:.0} s", len as f64 / 1e6, t0.elapsed().as_secs_f64());
            }
            (p, true)
        }
    };

    println!("rasterizing {} ..", zip_path.display());
    let t1 = Instant::now();
    rasterize_resolve( &zip_path, &dst)?;
    println!("created {} ({:.1} MB) in {:.0} s", dst.display(), fs::metadata( &dst)?.len() as f64 / 1e6, t1.elapsed().as_secs_f64());

    if downloaded && !ARGS.keep { fs::remove_file( &zip_path)? }
    Ok(())
}
