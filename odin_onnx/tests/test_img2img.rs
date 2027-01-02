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

//! tests of tiled image-to-image inference with a minimal 2x nearest neighbor upscaling model
//! (`resources/test_sr_nearest_x2.onnx`, see `resources/make_test_sr_model.py`)

use image::{Rgb, RgbImage};
use odin_onnx::img2img::{Img2ImgConfig, Img2ImgModel};

const MODEL: &str = "resources/test_sr_nearest_x2.onnx";

fn test_image (w: u32, h: u32)->RgbImage {
    RgbImage::from_fn( w, h, |x, y| Rgb([ (x * 5 % 256) as u8, (y * 7 % 256) as u8, ((x * y) % 256) as u8 ]))
}

#[test]
fn test_tiled_upscale () {
    // tile cores of 16 pixels with 4 context pixels - the 50x37 image has partial tiles at the right and bottom
    let model = Img2ImgModel::load( MODEL, Img2ImgConfig { tile: 16, overlap: 4, threads: 1 }).unwrap();
    assert_eq!( model.fixed_size(), None);

    let img = test_image( 50, 37);
    let out = model.run( &img).unwrap();
    assert_eq!( out.dimensions(), (100, 74));

    for (x, y, p) in out.enumerate_pixels() {
        assert_eq!( p, img.get_pixel( x / 2, y / 2), "pixel {x},{y}");
    }
}

#[test]
fn test_single_tile () {
    let model = Img2ImgModel::load( MODEL, Img2ImgConfig::default()).unwrap();
    let img = test_image( 7, 5);
    let out = model.run( &img).unwrap();
    assert_eq!( out.dimensions(), (14, 10));
    assert_eq!( out.get_pixel( 13, 9), img.get_pixel( 6, 4));
}

#[test]
fn test_missing_model () {
    assert!( Img2ImgModel::load( "resources/no_such_model.onnx", Img2ImgConfig::default()).is_err());
}
