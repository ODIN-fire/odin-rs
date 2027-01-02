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

//! upscale an image with a configured super resolution model (see `odin_image::super_res`), e.g. to try new models
//! before they are announced to clients. Without `--list` this prints the time it took

use std::{path::PathBuf, time::Instant};
use anyhow::{Result, anyhow};
use odin_common::define_cli;
use odin_image::super_res::{SuperResRegistry, default_super_res_model_dir};

define_cli! { ARGS [about="upscale an image with a super resolution model of the model dir ($ODIN_ROOT/data/odin_image/super_res)"] =
   model_dir: Option<PathBuf> [help="directory with model descriptions (<name>.ron) and model files", long],
   list: bool [help="only list the available models", long],
   model: Option<String> [help="name of the model (file stem of its description)"],
   src_file: Option<PathBuf> [help="input image"],
   tgt_file: Option<PathBuf> [help="output image (format from extension)"]
}

fn main()->Result<()> {
    let dir = ARGS.model_dir.clone().unwrap_or_else( default_super_res_model_dir);
    let registry = SuperResRegistry::load( &dir);

    if ARGS.list || ARGS.model.is_none() {
        println!("models in {dir:?}:");
        for m in registry.models() {
            println!("  {:<24} {}x  targets: {:?}  {}", m.name, m.config.scale, m.config.targets, m.config.info.as_deref().unwrap_or(""));
        }
        return Ok(())
    }

    let (Some(model), Some(src), Some(tgt)) = (&ARGS.model, &ARGS.src_file, &ARGS.tgt_file) else {
        return Err( anyhow!("model, src_file and tgt_file required"))
    };
    let t0 = Instant::now();
    registry.upscale( model, src, tgt)?;
    println!("{src:?} -> {tgt:?} with {model} in {:.1}s", t0.elapsed().as_secs_f64());
    Ok(())
}
