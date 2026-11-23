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

//! command line tool to store recorded AlertCalifornia images (screenshots, downloads) under canonical, unambiguous
//! names that are derived from the image overlay text:
//! `<camera>__<YYYY-mm-dd_HHMMSS>__<zoom>__<azimut>.<ext>` (Pacific Time, zoom and azimuth rounded to integers).
//! This is meant to be the standard source for image labeling tools.
//!
//! With `--recursive` the input and output directories are root directories, i.e. images in each immediate
//! `<input_dir>/<subdir>` are stored in the respective `<output_dir>/<subdir>`.
//!
//! Output files that already exist and are newer than their input files are skipped. Input files that have the
//! output format are copied verbatim (no re-encoding). Lossy WEBP images are encoded with GDAL (the `image` crate
//! only supports lossless WEBP encoding)

use std::{fs, path::{Path, PathBuf}, time::SystemTime};
use anyhow::{Result, anyhow};
use chrono_tz::America::Los_Angeles;
use clap::ValueEnum;
use image::{DynamicImage, ImageFormat, codecs::jpeg::JpegEncoder};
use odin_common::define_cli;
use odin_alertca::overlay::{ImageOverlay, read_image_overlay};
use odin_gdal::{Buffer, DriverManager, RasterCreationOptions, get_mem_driver};
use odin_image::ocr::{OcrEngine, create_default_ocr_engine};

/// default quality of re-encoded images
const JPEG_QUALITY: u8 = 90;
const WEBP_QUALITY: u8 = 85;

#[derive(Debug, Clone, Copy, PartialEq, ValueEnum)]
enum OutputFormat { Jpg, Png, Webp }

impl OutputFormat {
    fn extension (&self)->&'static str {
        match self { OutputFormat::Jpg => "jpg", OutputFormat::Png => "png", OutputFormat::Webp => "webp" }
    }

    fn default_quality (&self)->u8 {
        match self { OutputFormat::Jpg => JPEG_QUALITY, OutputFormat::Png => 100, OutputFormat::Webp => WEBP_QUALITY }
    }

    fn matches_extension (&self, ext: &str)->bool {
        let ext = ext.to_ascii_lowercase();
        match self {
            OutputFormat::Jpg => ext == "jpg" || ext == "jpeg",
            OutputFormat::Png => ext == "png",
            OutputFormat::Webp => ext == "webp",
        }
    }
}

define_cli! { ARGS [about="normalize_files - store AlertCalifornia images under canonical names <camera>__<YYYY-mm-dd_HHMMSS>__<zoom>__<azimuth>.<ext> extracted from their overlay text"] =
    format: OutputFormat [help="output image format", short, long, value_enum, default_value="jpg"],
    quality: Option<u8> [help="quality [1-100] of jpg (default 90) and webp (default 85) images. webp quality 100 is lossless",
                         short, long, value_parser=clap::value_parser!(u8).range(1..=100)],
    delete: bool [help="delete processed input files (after the output was stored or if an up-to-date output already exists)", short, long],
    recursive: bool [help="process all immediate subdirectories <input_dir>/<subdir> with images into <output_dir>/<subdir>", short, long],
    input_dir: PathBuf [help="directory with input *.jpg, *.png or *.webp images (root dir if --recursive)", default_value="."],
    output_dir: PathBuf [help="directory to store the normalized images in (root dir if --recursive), created if it does not exist", default_value="."]
}

/// number of stored, skipped and failed files
#[derive(Default)]
struct Stats { n_stored: usize, n_skipped: usize, n_failed: usize }

fn main ()->Result<()> {
    if !ARGS.input_dir.is_dir() { return Err( anyhow!("input directory {:?} not found", ARGS.input_dir)) }

    let engine = create_default_ocr_engine()?;
    let mut stats = Stats::default();

    if ARGS.recursive {
        for (subdir, files) in input_subdirs( &ARGS.input_dir, &ARGS.output_dir)? {
            normalize_files( &engine, &files, &ARGS.output_dir.join( subdir), &mut stats)?;
        }
    } else {
        let files = input_files( &ARGS.input_dir)?;
        normalize_files( &engine, &files, &ARGS.output_dir, &mut stats)?;
    }

    let n = stats.n_stored + stats.n_skipped + stats.n_failed;
    eprintln!("{n} input files: {} stored, {} skipped, {} failed", stats.n_stored, stats.n_skipped, stats.n_failed);
    Ok(())
}

/// the sorted (name, image files) of all immediate subdirectories of `root` that contain images. The output root dir
/// is excluded in case it is a subdir of `root`. Files are collected before we start writing (input and output dirs can
/// be the same)
fn input_subdirs (root: &Path, output_root: &Path)->Result<Vec<(std::ffi::OsString, Vec<PathBuf>)>> {
    let mut subdirs: Vec<PathBuf> = fs::read_dir( root)?
        .filter_map( |e| e.ok().map( |e| e.path()))
        .filter( |p| p.is_dir() && !is_same_file( p, output_root))
        .collect();
    subdirs.sort();

    let mut list = Vec::new();
    for dir in subdirs {
        let files = input_files( &dir)?;
        if !files.is_empty() {
            if let Some(name) = dir.file_name() { list.push( (name.to_os_string(), files)) }
        }
    }
    Ok(list)
}

/// normalize `files` into `output_dir` (which is created if it does not exist)
fn normalize_files (engine: &OcrEngine, files: &[PathBuf], output_dir: &Path, stats: &mut Stats)->Result<()> {
    fs::create_dir_all( output_dir)?;

    for path in files {
        match normalize_file( engine, path, output_dir) {
            Ok(true) => stats.n_stored += 1,
            Ok(false) => stats.n_skipped += 1,
            Err(e) => { stats.n_failed += 1; eprintln!("ERROR {:?}: {e}", path) }
        }
    }
    Ok(())
}

/// the sorted image files in `dir` (not recursive)
fn input_files (dir: &Path)->Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = fs::read_dir( dir)?
        .filter_map( |e| e.ok().map( |e| e.path()))
        .filter( |p| p.is_file() && p.extension().and_then( |e| e.to_str())
            .map( |e| matches!( e.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "png" | "webp"))
            .unwrap_or(false))
        .collect();
    files.sort();
    Ok(files)
}

/// `<camera>__<YYYY-mm-dd_HHMMSS>__<zoom>__<azimut>` with local (Pacific Time) date and rounded zoom and azimuth
fn canonical_name (ov: &ImageOverlay)->String {
    let date = ov.date.with_timezone( &Los_Angeles).format( "%Y-%m-%d_%H%M%S");
    let azimut = (ov.azimut.round() as i64).rem_euclid( 360); // 359.6 -> 0
    format!("{}__{}__{}__{}", ov.camera, date, ov.zoom.round() as i64, azimut)
}

/// store the normalized version of the file at `path`. Returns false if the output was skipped
fn normalize_file (engine: &OcrEngine, path: &Path, output_dir: &Path)->Result<bool> {
    let args = &*ARGS;
    let ov = read_image_overlay( engine, path)?;
    let out_path = output_dir.join( format!("{}.{}", canonical_name( &ov), args.format.extension()));

    if out_path.is_file() {
        if is_same_file( path, &out_path) { return Ok(false) } // already normalized - never delete it

        if mtime( &out_path)? > mtime( path)? {
            eprintln!("skipped {:?}: {:?} is up to date", path, out_path);
            if args.delete { fs::remove_file( path)? }
            return Ok(false)
        }
    }

    let is_output_format = path.extension().and_then( |e| e.to_str())
        .map( |e| args.format.matches_extension( e)).unwrap_or(false);

    if is_output_format { // no need to re-encode (and lose quality)
        fs::copy( path, &out_path)?;
    } else {
        let quality = args.quality.unwrap_or( args.format.default_quality());
        save_image( path, &out_path, args.format, quality)?;
    }
    println!("{}", out_path.display());

    if args.delete { fs::remove_file( path)? }
    Ok(true)
}

fn save_image (path: &Path, out_path: &Path, format: OutputFormat, quality: u8)->Result<()> {
    let img = image::open( path)?;
    match format {
        OutputFormat::Jpg => {
            let mut w = std::io::BufWriter::new( fs::File::create( out_path)?);
            img.into_rgb8().write_with_encoder( JpegEncoder::new_with_quality( &mut w, quality))?;
        }
        OutputFormat::Png => img.save_with_format( out_path, ImageFormat::Png)?,
        OutputFormat::Webp => save_webp( img, out_path, quality)?,
    }
    Ok(())
}

/// save as (lossy) RGB WEBP through GDAL - the `image` crate only supports lossless WEBP encoding
fn save_webp (img: DynamicImage, out_path: &Path, quality: u8)->Result<()> {
    let rgb = img.into_rgb8();
    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
    let raw = rgb.into_raw(); // interleaved RGB

    let mem_ds = get_mem_driver().create_with_band_type::<u8,_>( "", w, h, 3)?;
    for b in 0..3 {
        let data: Vec<u8> = raw.iter().skip(b).step_by(3).copied().collect();
        let mut buf = Buffer::new( (w,h), data);
        mem_ds.rasterband( b+1)?.write( (0,0), (w,h), &mut buf)?;
    }

    let opts = if quality >= 100 {
        RasterCreationOptions::from_iter( ["LOSSLESS=YES".to_string()])
    } else {
        RasterCreationOptions::from_iter( [format!("QUALITY={quality}")])
    };
    let webp_driver = DriverManager::get_driver_by_name( "WEBP")?;
    mem_ds.create_copy( &webp_driver, out_path, &opts)?;

    // GDAL might add a PAM sidecar file (*.aux.xml) - we don't need it for plain images
    let _ = fs::remove_file( format!("{}.aux.xml", out_path.display()));
    Ok(())
}

fn is_same_file (a: &Path, b: &Path)->bool {
    match (fs::canonicalize( a), fs::canonicalize( b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false
    }
}

fn mtime (path: &Path)->Result<SystemTime> {
    Ok( fs::metadata( path)?.modified()?)
}
