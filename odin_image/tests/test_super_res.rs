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

//! tests of the super resolution model registry (`odin_image::super_res`). ONNX models are tested with a minimal 2x
//! nearest neighbor model (`resources/test_sr_nearest_x2.onnx`, see `odin_onnx/resources/make_test_sr_model.py`)

use std::path::Path;
use image::{Rgb, RgbImage};
use odin_build::{TestDir, TestRoot};
use odin_image::super_res::{SuperResRegistry, is_valid_model_name};

fn write (dir: &TestDir, name: &str, contents: &str) { std::fs::write( dir.join( name), contents).unwrap() }

fn test_image (path: &Path, w: u32, h: u32) {
    RgbImage::from_fn( w, h, |x, y| Rgb([ (x * 9 % 256) as u8, (y * 5 % 256) as u8, 128 ])).save( path).unwrap();
}

#[test]
fn test_model_names () {
    assert!( is_valid_model_name( "realesr-general-x4v3"));
    assert!( is_valid_model_name( "webcam_x2"));
    for name in ["", "a__b", "_a", "a_", "a.b", "a/b", "a b"] { assert!( !is_valid_model_name( name), "{name}") }
}

#[test]
fn test_registry_skips_invalid_models () {
    let dir = TestDir::new("super_res_invalid");
    write( &dir, "missing-file.ron", r#"SuperResModelConfig( label: "x", scale: 2, backend: Onnx( file: "none.onnx"))"#);
    write( &dir, "missing-program.ron", r#"SuperResModelConfig( label: "x", scale: 2, backend: External( cmd: "odin-no-such-program"))"#);
    write( &dir, "bad-var.ron", r#"SuperResModelConfig( label: "x", scale: 2, backend: External( cmd: "cp", args: "{input} {target}"))"#);
    write( &dir, "bad__name.ron", r#"SuperResModelConfig( label: "x", scale: 2, backend: External( cmd: "cp"))"#);
    write( &dir, "syntax.ron", "SuperResModelConfig( label: ");
    write( &dir, "readme.txt", "not a model");
    write( &dir, "._copy.ron", "AppleDouble file of an external drive");

    let registry = SuperResRegistry::load( dir.path());
    assert!( registry.models().is_empty());
    assert!( SuperResRegistry::load( dir.join("no-such-dir")).models().is_empty());
}

#[cfg(unix)]
#[test]
fn test_external_model () {
    let dir = TestDir::new("super_res_external");
    write( &dir, "copy.ron", r#"SuperResModelConfig( label: "copy", info: "test copy", scale: 1, targets: ["webcam"],
        backend: External( cmd: "cp", args: "{input} {output}", timeout: "10s"))"#);
    write( &dir, "fail.ron", r#"SuperResModelConfig( label: "fail", scale: 1, backend: External( cmd: "false"))"#);

    let registry = SuperResRegistry::load( dir.path());
    let infos = registry.model_infos( "webcam");
    assert_eq!( infos.iter().map( |m| m.name.as_str()).collect::<Vec<_>>(), vec!["copy", "fail"]); // no targets: all
    assert_eq!( registry.model_infos( "satellite").len(), 1);
    assert_eq!( infos[0].info.as_deref(), Some("test copy"));

    let src = dir.join("img.png");
    test_image( &src, 20, 10);
    let dst = dir.join("img__sr-copy.png");
    registry.upscale( "copy", &src, &dst).unwrap();
    assert_eq!( std::fs::read( &src).unwrap(), std::fs::read( &dst).unwrap());

    let dst = dir.join("img__sr-fail.png");
    assert!( registry.upscale( "fail", &src, &dst).is_err());
    assert!( !dst.exists() && !dir.join("img__sr-fail.tmp.png").exists());
    assert!( registry.upscale( "unknown", &src, &dst).is_err());
}

#[cfg(feature="onnx")]
#[test]
fn test_onnx_model () {
    let dir = TestDir::new("super_res_onnx");
    std::fs::copy( "resources/test_sr_nearest_x2.onnx", dir.join("nearest.onnx")).unwrap();
    write( &dir, "nearest-x2.ron", r#"SuperResModelConfig( label: "nearest", scale: 2, targets: ["satellite"], max_output_pixels: 10000,
        backend: Onnx( file: "nearest.onnx", tiling: ( tile: 16, overlap: 2 )))"#);

    let registry = SuperResRegistry::load( dir.path());
    assert_eq!( registry.model_infos( "satellite").len(), 1);
    assert!( registry.model_infos( "webcam").is_empty());

    let src = dir.join("img.png");
    test_image( &src, 30, 21);
    let dst = dir.join("img__sr-nearest-x2.png");
    registry.upscale( "nearest-x2", &src, &dst).unwrap();

    let img = image::open( &src).unwrap().to_rgb8();
    let out = image::open( &dst).unwrap().to_rgb8();
    assert_eq!( out.dimensions(), (60, 42));
    for (x, y, p) in out.enumerate_pixels() { assert_eq!( p, img.get_pixel( x/2, y/2)) }

    // JPEG output
    let dst = dir.join("img__sr-nearest-x2.jpg");
    registry.upscale( "nearest-x2", &src, &dst).unwrap();
    assert_eq!( image::image_dimensions( &dst).unwrap(), (60, 42));

    // 100x60 input would have 24000 output pixels (max 10000)
    let src = dir.join("large.png");
    test_image( &src, 100, 60);
    assert!( registry.upscale( "nearest-x2", &src, &dir.join("large__sr-nearest-x2.png")).is_err());
}

#[test]
fn test_image_proc_config () { // the shipped external image processors have to parse (the programs are not installed)
    let _root = TestRoot::new(); // $ODIN_ROOT is expanded in `cmd`
    let src = std::fs::read_to_string( concat!( env!("CARGO_MANIFEST_DIR"), "/configs/image_proc.ron")).unwrap();
    let procs: Vec<odin_common::process::ExtProcConfig> = ron::from_str( &src).unwrap();
    assert!( !procs.is_empty());
    for p in &procs { odin_common::process::ExtProc::parse_arg_template( &p.args).unwrap(); }
}
