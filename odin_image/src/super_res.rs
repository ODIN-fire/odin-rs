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

//! super resolution (upscaling) of images with configurable models, e.g. for snapshots of webcams or satellite images.
//! See the crate documentation (`doc/odin_image.md`, also in the odin_book) for the model configuration and the data directory structure.
//!
//! Models are not part of the repository. Each model is described by a `<name>.ron` file ([`SuperResModelConfig`]) in
//! the super resolution model directory (default `$ODIN_ROOT/data/odin_image/super_res`, see
//! [`default_super_res_model_dir`]), which also contains the model files. Model directories are task specific (e.g.
//! `ocr/` for OCR models), i.e. all `*.ron` files in this directory are super resolution model descriptions. Model names
//! (file stems) are used in derived filenames and hence have to consist of ASCII alphanumeric chars, '_' and '-'
//! (without "__"). Models are either
//!   - ONNX models that are run in-process (requires the `onnx` feature, see `odin_onnx::img2img`), or
//!   - external programs (e.g. `upscayl-bin` or `repixel-cli`) that are run as child processes with configured arguments
//!     ([`odin_common::process::ExtProc`])
//!
//! Only models whose resources are available (model file or program) are listed by the [`SuperResRegistry`], which is
//! used by servers to announce the models to clients (filtered by target, e.g. "webcam" or "satellite").
//! Upscaling is blocking and compute intensive - requests are processed one at a time (models use all cores).
//!
//! Example `$ODIN_ROOT/data/odin_image/super_res/realesr-general-x4v3.ron`:
//! ```ron
//! SuperResModelConfig(
//!     label: "general 4x",
//!     info: "4x Real-ESRGAN general v3 (BSD-3)",
//!     scale: 4,
//!     targets: ["webcam", "satellite"],
//!     backend: Onnx( file: "realesr-general-x4v3.onnx", tiling: ( tile: 256, overlap: 16 ) ),
//! )
//! ```
//! or for an external program (the fields of an [`odin_common::process::ExtProcConfig`], `{input}`, `{output}`, `{scale}`
//! and `{model_dir}` are replaced in `args`, env vars such as `$ODIN_ROOT` are expanded):
//! ```ron
//! SuperResModelConfig(
//!     label: "upscayl standard",
//!     scale: 4,
//!     backend: External( cmd: "upscayl-bin",
//!                        args: "-i {input} -o {output} -s {scale} -m {model_dir} -n upscayl-standard-4x",
//!                        timeout: "10m" ),
//! )
//! ```

use std::{path::{Path, PathBuf}, sync::{LazyLock, Mutex}, time::Duration};
use image::{ImageFormat, RgbImage, codecs::jpeg::JpegEncoder};
use serde::{Deserialize, Serialize};
use odin_build::pkg_data_dir;
use odin_common::{fs::is_canonical_rel_path, process::{ExtProc, ExtProcConfig}, report_config_error};
use crate::errors::{OdinImageError, Result};

#[cfg(feature="onnx")]
use std::sync::{Arc, OnceLock};
#[cfg(feature="onnx")]
use odin_onnx::img2img::{Img2ImgConfig, Img2ImgModel};

/// model target of webcam images (e.g. odin_lookout snapshots)
pub const WEBCAM_TARGET: &str = "webcam";
/// model target of (true color) satellite images (e.g. odin_orbital snapshots)
pub const SATELLITE_TARGET: &str = "satellite";

/// JPEG quality of upscaled images
const JPEG_QUALITY: u8 = 95;

/// the default directory with super resolution models: `$ODIN_ROOT/data/odin_image/super_res`
pub fn default_super_res_model_dir ()->PathBuf { pkg_data_dir!().join("super_res") }

fn default_max_output_pixels ()->u64 { 64_000_000 } // 8000 x 8000, i.e. 256MB as RGBA image in browsers
/// max run time of external programs that have no configured `timeout`
const DEFAULT_TIMEOUT: Duration = Duration::from_secs( 600);

/// the variables that are set for external programs
const EXTERNAL_VARIABLES: [&str;4] = ["input", "output", "scale", "model_dir"];

/// the description of a super resolution model (`<model_dir>/<name>.ron`)
#[derive(Debug,Clone,Deserialize)]
pub struct SuperResModelConfig {
    /// short name that is shown to users (e.g. in an image source choice)
    pub label: String,
    /// optional description (e.g. architecture and license of the model)
    #[serde(default)]
    pub info: Option<String>,
    /// the upscale factor of the model (e.g. 4)
    pub scale: u32,
    /// the kinds of images the model is for (e.g. "webcam", "satellite"). Empty means all kinds
    #[serde(default)]
    pub targets: Vec<String>,
    /// max number of output pixels (larger inputs are rejected)
    #[serde(default="default_max_output_pixels")]
    pub max_output_pixels: u64,
    pub backend: SuperResBackend,
}

/// how a model is run
#[derive(Debug,Clone,Deserialize)]
pub enum SuperResBackend {
    /// an ONNX model file (relative to the model dir) that is run in-process (requires the `onnx` feature)
    Onnx {
        file: String,
        #[cfg(feature="onnx")] #[serde(default)]
        tiling: Img2ImgConfig,
        #[cfg(not(feature="onnx"))] #[serde(default)]
        tiling: Option<serde::de::IgnoredAny>,
    },
    /// an external program that is run as child process (see [`ExtProcConfig`], written without the struct name as
    /// `External( cmd: .., args: .., timeout: ..)`). The `args` template can contain the variables `{input}`,
    /// `{output}`, `{scale}` and `{model_dir}`. The program has to create the output file. The default `timeout` is 10min
    External( ExtProcConfig),
}

/// the client representation of a model
#[derive(Debug,Clone,Serialize)]
pub struct SuperResModelInfo {
    pub name: String,
    pub label: String,
    pub scale: u32,
    #[serde(skip_serializing_if="Option::is_none")]
    pub info: Option<String>,
}

/// a configured super resolution model with available resources
pub struct SuperResModel {
    pub name: String,
    pub config: SuperResModelConfig,
    model_dir: PathBuf,
    ext_proc: Option<ExtProc>, // for External backends (checked when the model is loaded)
    #[cfg(feature="onnx")]
    onnx: OnceLock<std::result::Result<Arc<Img2ImgModel>,String>>, // loaded on first use
}

impl SuperResModel {
    pub fn is_for (&self, target: &str)->bool {
        self.config.targets.is_empty() || self.config.targets.iter().any( |t| t == target)
    }

    pub fn info (&self)->SuperResModelInfo {
        let c = &self.config;
        SuperResModelInfo { name: self.name.clone(), label: c.label.clone(), scale: c.scale, info: c.info.clone() }
    }

    /// upscale `src` into `dst` (the format is determined by the extension of `dst`)
    fn run (&self, src: &Path, dst: &Path)->Result<()> {
        match &self.config.backend {
            SuperResBackend::Onnx {..} => self.run_onnx( src, dst),
            SuperResBackend::External(_) => self.run_external( src, dst),
        }
    }

    #[cfg(feature="onnx")]
    fn run_onnx (&self, src: &Path, dst: &Path)->Result<()> {
        let SuperResBackend::Onnx { file, tiling } = &self.config.backend else { unreachable!() };
        let model = self.onnx.get_or_init( || {
            Img2ImgModel::load( self.model_dir.join( file), tiling.clone()).map( Arc::new).map_err( |e| e.to_string())
        }).clone().map_err( |e| OdinImageError::OpFailed( format!("cannot load model {}: {e}", self.name)))?;

        let img = image::open( src)?.to_rgb8();
        let out = model.run( &img).map_err( |e| OdinImageError::OpFailed( format!("model {} failed: {e}", self.name)))?;
        if out.width() != img.width() * self.config.scale {
            return Err( OdinImageError::OpFailed( format!("model {} has scale {} (configured {})", self.name, out.width() / img.width(), self.config.scale)))
        }
        save_image( &out, dst)
    }

    #[cfg(not(feature="onnx"))]
    fn run_onnx (&self, _src: &Path, _dst: &Path)->Result<()> {
        Err( OdinImageError::OpFailed( format!("model {} requires the odin_image 'onnx' feature", self.name)))
    }

    fn run_external (&self, src: &Path, dst: &Path)->Result<()> {
        let Some(proc) = &self.ext_proc else { return Err( OdinImageError::OpFailed( format!("model {} has no external program", self.name))) };
        let (input, output) = (src.to_string_lossy(), dst.to_string_lossy());
        let (scale, model_dir) = (self.config.scale.to_string(), self.model_dir.to_string_lossy());
        let argv = [("input", input.as_ref()), ("output", output.as_ref()), ("scale", scale.as_str()), ("model_dir", model_dir.as_ref())];

        proc.exec_argv_blocking( &argv, None).map_err( |e| OdinImageError::OpFailed( e.to_string()))?;
        if !dst.is_file() { return Err( OdinImageError::OpFailed( format!("{} did not create output", proc.exe))) }
        Ok(())
    }
}

fn save_image (img: &RgbImage, path: &Path)->Result<()> {
    match ImageFormat::from_path( path)? {
        ImageFormat::Jpeg => {
            let w = std::io::BufWriter::new( std::fs::File::create( path)?);
            img.write_with_encoder( JpegEncoder::new_with_quality( w, JPEG_QUALITY))?;
            Ok(())
        }
        _ => Ok( img.save( path)?)
    }
}

/// is `name` a valid model name (usable as group of derived filenames)
pub fn is_valid_model_name (name: &str)->bool {
    is_canonical_rel_path( name, 1) && !name.contains("__") && !name.starts_with('_') && !name.ends_with('_')
}

/// the configured super resolution models with available resources
pub struct SuperResRegistry {
    models: Vec<SuperResModel>,
    job: Mutex<()>, // one upscale at a time
}

impl SuperResRegistry {
    /// load the model descriptions (`*.ron`) of `model_dir`. Invalid descriptions and models with missing resources
    /// are reported on the console and skipped. A missing `model_dir` just means there are no models
    pub fn load (model_dir: impl AsRef<Path>)->Self {
        let model_dir = model_dir.as_ref();
        let mut models = Vec::new();

        if let Ok(rd) = std::fs::read_dir( model_dir) {
            let mut paths: Vec<PathBuf> = rd.flatten().map( |e| e.path())
                .filter( |p| p.extension().is_some_and( |x| x == "ron"))
                .filter( |p| !p.file_name().is_some_and( |n| n.to_string_lossy().starts_with('.'))) // e.g. "._*" files of external drives
                .collect();
            paths.sort();
            for path in paths {
                match load_model( model_dir, &path) {
                    Ok(model) => models.push( model),
                    Err(msg) => report_config_error( format!("ignoring super resolution model {path:?}: {msg}"))
                }
            }
        }
        SuperResRegistry { models, job: Mutex::new(()) }
    }

    pub fn models (&self)->&[SuperResModel] { &self.models }

    pub fn get (&self, name: &str)->Option<&SuperResModel> { self.models.iter().find( |m| m.name == name) }

    /// the client representations of the models for `target` images
    pub fn model_infos (&self, target: &str)->Vec<SuperResModelInfo> {
        self.models.iter().filter( |m| m.is_for( target)).map( |m| m.info()).collect()
    }

    /// upscale image `src` with model `name` into `dst` (the format is determined by its extension). The image is
    /// first written to a temporary file next to `dst`, i.e. `dst` only exists once it is complete. This is blocking
    pub fn upscale (&self, name: &str, src: &Path, dst: &Path)->Result<()> {
        let model = self.get( name).ok_or_else( || OdinImageError::NotFoundError( format!("super resolution model {name}")))?;

        let (w, h) = image::image_dimensions( src)?;
        let s = model.config.scale as u64;
        let n = w as u64 * h as u64 * s * s;
        if n > model.config.max_output_pixels {
            return Err( OdinImageError::InvalidDimensions( format!("{w}x{h} image too large for {s}x upscaling ({n} pixels, max {})", model.config.max_output_pixels)))
        }

        let ext = dst.extension().and_then( |e| e.to_str()).unwrap_or("png");
        let tmp = dst.with_extension( format!("tmp.{ext}"));

        let _job = self.job.lock().unwrap_or_else( |e| e.into_inner());
        let res = model.run( src, &tmp).and_then( |_| Ok( std::fs::rename( &tmp, dst)?));
        if res.is_err() { let _ = std::fs::remove_file( &tmp); }
        res
    }
}

fn load_model (model_dir: &Path, path: &Path)->std::result::Result<SuperResModel,String> {
    let name = path.file_stem().map( |s| s.to_string_lossy().to_string()).unwrap_or_default();
    if !is_valid_model_name( &name) { return Err( "invalid model name (only [A-Za-z0-9_-] without '__')".into()) }

    let src = std::fs::read_to_string( path).map_err( |e| e.to_string())?;
    let config: SuperResModelConfig = ron::Options::default()
        // `info: ".."` instead of `info: Some("..")` and `External( cmd: ..)` instead of `External( ExtProcConfig( cmd: ..))`
        .with_default_extension( ron::extensions::Extensions::IMPLICIT_SOME | ron::extensions::Extensions::UNWRAP_VARIANT_NEWTYPES)
        .from_str( &src).map_err( |e| e.to_string())?;
    if config.scale < 1 { return Err( format!("invalid scale {}", config.scale)) }

    match &config.backend {
        SuperResBackend::Onnx { file, .. } => {
            if !cfg!(feature="onnx") { return Err( "ONNX models require the odin_image 'onnx' feature".into()) }
            if !model_dir.join( file).is_file() { return Err( format!("model file {file} not found")) }
        }
        SuperResBackend::External(_) => {}
    }
    let ext_proc = match &config.backend {
        SuperResBackend::External( proc_config) => Some( external_proc( proc_config)?),
        _ => None
    };

    Ok( SuperResModel {
        name, config, model_dir: model_dir.to_path_buf(), ext_proc,
        #[cfg(feature="onnx")] onnx: OnceLock::new(),
    })
}

/// the checked external program of a model: it has to exist and its arguments can only use [`EXTERNAL_VARIABLES`]
fn external_proc (config: &ExtProcConfig)->std::result::Result<ExtProc,String> {
    let proc = ExtProc::try_from( config).map_err( |e| format!("program {:?}: {e}", config.cmd))?;
    if let Some(v) = proc.variables().into_iter().find( |v| !EXTERNAL_VARIABLES.contains( &v.as_str())) {
        return Err( format!("unknown variable {{{v}}} in args (supported: {{input}}, {{output}}, {{scale}}, {{model_dir}})"))
    }
    Ok( if proc.timeout.is_none() { proc.with_timeout( DEFAULT_TIMEOUT) } else { proc })
}

/// the process wide registry of the models in the [`default_super_res_model_dir`] (loaded on first use)
pub fn super_res_registry ()->&'static SuperResRegistry {
    static REGISTRY: LazyLock<SuperResRegistry> = LazyLock::new( || SuperResRegistry::load( default_super_res_model_dir()));
    &REGISTRY
}
