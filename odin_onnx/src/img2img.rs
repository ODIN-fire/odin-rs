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

//! image-to-image models such as super resolution (upscaling), denoising or restoration models. Images of arbitrary size
//! are processed in overlapping tiles so that memory use of the inference is bounded and there are no seams at tile
//! borders (only the inner part of each processed tile is used for the output).
//!
//! Models have one `[1,3,H,W]` float input and one `[1,3,H*s,W*s]` float output (RGB in planar order with values in
//! \[0,1\], which is the common format of PyTorch super resolution models exported to ONNX, e.g. Real-ESRGAN). The
//! scale factor `s` is determined from the output of the first tile. Models with fixed input sizes are supported
//! (tiles are then padded with replicated border pixels).

use std::{path::Path, sync::{LazyLock, Mutex}};
use image::{Rgb, RgbImage};
use ndarray::Array4;
use ort::{
    environment::Environment,
    session::{Session, builder::GraphOptimizationLevel},
    value::{TensorRef, ValueType},
};
use serde::{Deserialize, Serialize};
use crate::errors::{Result, OdinOnnxError};

/// the process wide ONNX runtime environment (created on first use)
static ENVIRONMENT: LazyLock<std::result::Result<Environment,String>> = LazyLock::new( || {
    ort::init().build().map_err( |e| e.to_string())
});

fn environment ()->Result<&'static Environment> {
    ENVIRONMENT.as_ref().map_err( |e| OdinOnnxError::OpFailed( format!("cannot create ONNX runtime environment: {e}")))
}

/// tiling and runtime parameters of an [`Img2ImgModel`]
#[derive(Debug,Clone,Serialize,Deserialize)]
#[serde(default)]
pub struct Img2ImgConfig {
    /// width and height of the tile cores (input pixels). Ignored for models with fixed input sizes
    pub tile: u32,
    /// number of context pixels that are added on each side of a tile core (and discarded in the output)
    pub overlap: u32,
    /// number of threads used for inference (0: ONNX runtime default, i.e. number of physical cores)
    pub threads: usize,
}

impl Default for Img2ImgConfig {
    fn default ()->Self { Img2ImgConfig { tile: 256, overlap: 16, threads: 0 } }
}

/// a loaded image-to-image model. Inference is serialized (the session is locked while a tile is processed)
pub struct Img2ImgModel {
    session: Mutex<Session>,
    fixed_size: Option<(u32,u32)>, // (width,height) of models with fixed input sizes
    config: Img2ImgConfig,
}

impl Img2ImgModel {
    /// load the ONNX model at `path`. This fails if the model does not have a single `[1,3,H,W]` input
    pub fn load (path: impl AsRef<Path>, config: Img2ImgConfig)->Result<Self> {
        let path = path.as_ref();
        let mut builder = Session::builder( environment()?)?
            .with_optimization_level( GraphOptimizationLevel::Level3).map_err( ort::Error::from)?;
        if config.threads > 0 { builder = builder.with_intra_threads( config.threads).map_err( ort::Error::from)? }
        let session = builder.commit_from_file( path)?;

        let fixed_size = match session.inputs() {
            [input] => match input.dtype() {
                ValueType::Tensor { shape, .. } if shape.len() == 4 && (shape[1] == 3 || shape[1] < 0) => {
                    (shape[2] > 0 && shape[3] > 0).then( || (shape[3] as u32, shape[2] as u32))
                }
                t => return Err( OdinOnnxError::OpFailed( format!("{path:?} has unsupported input type {t:?} (expected [1,3,H,W] tensor)")))
            }
            inputs => return Err( OdinOnnxError::OpFailed( format!("{path:?} has {} inputs (expected 1)", inputs.len())))
        };
        if let Some((w,h)) = fixed_size {
            if w <= 2*config.overlap || h <= 2*config.overlap {
                return Err( OdinOnnxError::OpFailed( format!("fixed input size {w}x{h} of {path:?} too small for overlap {}", config.overlap)))
            }
        }

        Ok( Img2ImgModel { session: Mutex::new( session), fixed_size, config })
    }

    /// the input size of models with fixed input dimensions
    pub fn fixed_size (&self)->Option<(u32,u32)> { self.fixed_size }

    /// run the model on `img`, returning the (e.g. upscaled) output image. This is blocking and compute intensive
    pub fn run (&self, img: &RgbImage)->Result<RgbImage> {
        let (w, h) = img.dimensions();
        if w == 0 || h == 0 { return Err( OdinOnnxError::OpFailed( "empty input image".into())) }

        let ov = self.config.overlap;
        let (tw, th) = match self.fixed_size {
            Some((fw,fh)) => (fw - 2*ov, fh - 2*ov),
            None => (self.config.tile.max(16), self.config.tile.max(16))
        };

        let mut out: Option<(RgbImage,u32)> = None; // output image and scale factor (known after the first tile)
        for cy0 in (0..h).step_by( th as usize) {
            for cx0 in (0..w).step_by( tw as usize) {
                let core = (cx0, cy0, (cx0 + tw).min(w), (cy0 + th).min(h));
                self.process_tile( img, core, &mut out)?;
            }
        }
        Ok( out.unwrap().0) // there was at least one tile
    }

    fn process_tile (&self, img: &RgbImage, core: (u32,u32,u32,u32), out: &mut Option<(RgbImage,u32)>)->Result<()> {
        let (w, h) = img.dimensions();
        let (cx0, cy0, cx1, cy1) = core;
        let ov = self.config.overlap;

        // the input region (core plus context, clipped to the image). Fixed size models get the region at the
        // top left of their input, the remainder is padded with replicated border pixels
        let (px0, py0) = (cx0.saturating_sub( ov), cy0.saturating_sub( ov));
        let (px1, py1) = ((cx1 + ov).min(w), (cy1 + ov).min(h));
        let (iw, ih) = self.fixed_size.unwrap_or( (px1 - px0, py1 - py0));

        let mut input = Array4::<f32>::zeros( (1, 3, ih as usize, iw as usize));
        for y in 0..ih {
            let sy = (py0 + y).min( py1 - 1);
            for x in 0..iw {
                let sx = (px0 + x).min( px1 - 1);
                let Rgb([r,g,b]) = *img.get_pixel( sx, sy);
                let (xi, yi) = (x as usize, y as usize);
                input[[0,0,yi,xi]] = r as f32 / 255.0;
                input[[0,1,yi,xi]] = g as f32 / 255.0;
                input[[0,2,yi,xi]] = b as f32 / 255.0;
            }
        }

        let mut session = self.session.lock().unwrap();
        let outputs = session.run( ort::inputs![ TensorRef::from_array_view( &input)? ])?;
        let res = outputs[0].try_extract_array::<f32>()?;
        let shape = res.shape();
        if shape.len() != 4 || shape[0] != 1 || shape[1] != 3 {
            return Err( OdinOnnxError::OpFailed( format!("unsupported output shape {shape:?} (expected [1,3,H,W])")))
        }
        let (ow, oh) = (shape[3] as u32, shape[2] as u32);
        let s = ow / iw;
        if s == 0 || ow != iw * s || oh != ih * s {
            return Err( OdinOnnxError::OpFailed( format!("output size {ow}x{oh} is no integer multiple of input size {iw}x{ih}")))
        }

        let (out_img, scale) = out.get_or_insert_with( || (RgbImage::new( w * s, h * s), s));
        if *scale != s { return Err( OdinOnnxError::OpFailed( format!("inconsistent output scale {s} (expected {scale})"))) }

        let to_u8 = |v: f32| (v.clamp( 0.0, 1.0) * 255.0).round() as u8;
        for y in (cy0 * s)..(cy1 * s) {
            let ry = (y - py0 * s) as usize;
            for x in (cx0 * s)..(cx1 * s) {
                let rx = (x - px0 * s) as usize;
                out_img.put_pixel( x, y, Rgb([ to_u8( res[[0,0,ry,rx]]), to_u8( res[[0,1,ry,rx]]), to_u8( res[[0,2,ry,rx]]) ]));
            }
        }
        Ok(())
    }
}
