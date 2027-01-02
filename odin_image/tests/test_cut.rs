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

use image::{GenericImageView, Rgb, RgbImage};
use odin_build::TestDir;
use odin_common::label::ImageRect;
use odin_image::{cut_image_file, OdinImageError};

fn test_image (w: u32, h: u32)->RgbImage {
    RgbImage::from_fn( w, h, |x, y| Rgb([ (x % 256) as u8, (y % 256) as u8, 128 ]))
}

#[test]
fn test_cut_png () {
    let dir = TestDir::new("cut_png");
    let src = dir.join("src.png");
    test_image( 64, 48).save( &src).unwrap();

    let dst = dir.join("src__1.png");
    let cut = cut_image_file( &src, &dst, &ImageRect { x: 10, y: 20, width: 100, height: 10 }, 95).unwrap();
    assert_eq!( (cut.src_width, cut.src_height), (64, 48));
    assert_eq!( cut.rect, ImageRect { x: 10, y: 20, width: 54, height: 10 }); // clipped

    let img = image::open( &dst).unwrap();
    assert_eq!( img.dimensions(), (54, 10));
    assert_eq!( img.to_rgb8().get_pixel( 0, 0), &Rgb([10, 20, 128])); // lossless

    // existing targets are not replaced
    match cut_image_file( &src, &dst, &ImageRect { x: 0, y: 0, width: 5, height: 5 }, 95) {
        Err(OdinImageError::IOError(e)) => assert_eq!( e.kind(), std::io::ErrorKind::AlreadyExists),
        other => panic!("expected AlreadyExists, got {other:?}")
    }
    assert_eq!( image::open( &dst).unwrap().dimensions(), (54, 10));

    // whole image and empty cuts are rejected (and don't create files)
    let dst2 = dir.join("src__2.png");
    assert!( matches!( cut_image_file( &src, &dst2, &ImageRect { x: 0, y: 0, width: 64, height: 48 }, 95), Err(OdinImageError::InvalidRegion(_))));
    assert!( matches!( cut_image_file( &src, &dst2, &ImageRect { x: 64, y: 0, width: 5, height: 5 }, 95), Err(OdinImageError::InvalidRegion(_))));
    assert!( !dst2.exists());
}

#[test]
fn test_cut_jpeg () {
    let dir = TestDir::new("cut_jpeg");
    let src = dir.join("src.jpg");
    test_image( 80, 60).save( &src).unwrap();

    let dst = dir.join("src__1.jpg");
    let cut = cut_image_file( &src, &dst, &ImageRect { x: 8, y: 16, width: 32, height: 24 }, 90).unwrap();
    assert_eq!( cut.rect, ImageRect { x: 8, y: 16, width: 32, height: 24 });
    assert_eq!( image::open( &dst).unwrap().dimensions(), (32, 24));
}
