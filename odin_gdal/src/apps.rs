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

//! safe wrappers for the GDAL command line utilities that are available as library functions (gdal_utils.h), i.e.
//! `gdal_translate`, `gdalwarp` and `gdaltindex`. Options are passed as the same string arguments that would be used on
//! the command line (e.g. `&["-of", "COG", "-co", "COMPRESS=WEBP"]`), which gives us access to the full feature set
//! of these utilities (including features such as `-mask`, `-ovr AUTO` or GTI creation that are not otherwise exposed)

use std::{ffi::{CString, c_char, c_int}, path::Path, ptr};
use gdal::{Dataset, cpl::CslStringList};
use gdal_sys::{
    GDALDatasetH,
    GDALTranslate, GDALTranslateOptionsNew, GDALTranslateOptionsFree,
    GDALWarp, GDALWarpAppOptionsNew, GDALWarpAppOptionsFree,
    GDALTileIndex, GDALTileIndexOptionsNew, GDALTileIndexOptionsFree,
    GDALRasterize, GDALRasterizeOptionsNew, GDALRasterizeOptionsFree
};
use crate::{Pixel, Raster, read_raster_window_from_ds, errors::{Result, OdinGdalError, last_gdal_error, misc_error, reset_last_gdal_error}};

/// make sure GDAL drivers are registered. This normally happens implicitly when the gdal crate opens the first
/// dataset, but the utility functions might be called before (e.g. `tile_index`), in which case they fail silently
fn ensure_drivers_registered () {
    static REGISTER: std::sync::Once = std::sync::Once::new();
    REGISTER.call_once( || gdal::DriverManager::register_all());
}

fn to_csl (args: &[&str])->Result<CslStringList> {
    ensure_drivers_registered();
    let mut csl = CslStringList::new();
    for a in args { csl.add_string( a)? }
    Ok(csl)
}

fn path_cstring (path: &Path)->Result<CString> {
    let s = path.to_str().ok_or_else( || OdinGdalError::InvalidFileName( path.display().to_string()))?;
    Ok( CString::new( s)?)
}

fn check_result (fn_name: &str, h_ds: GDALDatasetH, usage_error: c_int)->Result<Dataset> {
    if usage_error != 0 {
        Err( misc_error( format!("invalid {fn_name} arguments: {}", last_gdal_error())))
    } else if h_ds.is_null() {
        Err( misc_error( format!("{fn_name} failed: {}", last_gdal_error())))
    } else {
        Ok( unsafe { Dataset::from_c_dataset( h_ds) })
    }
}

/// `gdal_translate` equivalent - store (a converted version of) `src` in `dst`. Returns the (open) target dataset
pub fn translate (src: &Dataset, dst: impl AsRef<Path>, args: &[&str])->Result<Dataset> {
    let csl = to_csl( args)?;
    let c_dst = path_cstring( dst.as_ref())?;
    let mut usage_error: c_int = 0;
    reset_last_gdal_error();

    unsafe {
        let opts = GDALTranslateOptionsNew( csl.as_ptr() as *mut *mut c_char, ptr::null_mut());
        if opts.is_null() { return Err( misc_error( format!("invalid gdal_translate options {args:?}: {}", last_gdal_error()))) }
        let h_ds = GDALTranslate( c_dst.as_ptr(), src.c_dataset(), opts, &mut usage_error);
        GDALTranslateOptionsFree( opts);
        check_result( "gdal_translate", h_ds, usage_error)
    }
}

/// `gdalwarp` equivalent - warp (and mosaic) `srcs` into a new `dst` dataset. Returns the (open) target dataset
pub fn warp (srcs: &[&Dataset], dst: impl AsRef<Path>, args: &[&str])->Result<Dataset> {
    let csl = to_csl( args)?;
    let c_dst = path_cstring( dst.as_ref())?;
    let mut h_srcs: Vec<GDALDatasetH> = srcs.iter().map( |ds| ds.c_dataset()).collect();
    let mut usage_error: c_int = 0;
    reset_last_gdal_error();

    unsafe {
        let opts = GDALWarpAppOptionsNew( csl.as_ptr() as *mut *mut c_char, ptr::null_mut());
        if opts.is_null() { return Err( misc_error( format!("invalid gdalwarp options {args:?}: {}", last_gdal_error()))) }
        let h_ds = GDALWarp( c_dst.as_ptr(), ptr::null_mut(), h_srcs.len() as c_int, h_srcs.as_mut_ptr(), opts, &mut usage_error);
        GDALWarpAppOptionsFree( opts);
        check_result( "gdalwarp", h_ds, usage_error)
    }
}

/// `gdaltindex` equivalent - create a vector tile index (e.g. a GDAL Raster Tile Index `*.gti.gpkg`) for the raster
/// datasets `srcs` (file names or GDAL paths). Returns the (open) index dataset
pub fn tile_index (dst: impl AsRef<Path>, srcs: &[&str], args: &[&str])->Result<Dataset> {
    let csl = to_csl( args)?;
    let c_dst = path_cstring( dst.as_ref())?;
    let c_srcs: Vec<CString> = srcs.iter().map( |s| CString::new( *s)).collect::<std::result::Result<_,_>>()?;
    let p_srcs: Vec<*const c_char> = c_srcs.iter().map( |s| s.as_ptr()).collect();
    let mut usage_error: c_int = 0;
    reset_last_gdal_error();

    unsafe {
        let opts = GDALTileIndexOptionsNew( csl.as_ptr() as *mut *mut c_char, ptr::null_mut());
        if opts.is_null() { return Err( misc_error( format!("invalid gdaltindex options {args:?}: {}", last_gdal_error()))) }
        let h_ds = GDALTileIndex( c_dst.as_ptr(), p_srcs.len() as c_int, p_srcs.as_ptr(), opts, &mut usage_error);
        GDALTileIndexOptionsFree( opts);
        check_result( "gdaltindex", h_ds, usage_error)
    }
}

/// `gdal_rasterize` equivalent - burn the vector features of `src` into a new raster dataset `dst` (args have to
/// specify the target size or resolution, e.g. `&["-a", "BIOME_NUM", "-te", .., "-ts", .., "-ot", "Byte"]`).
/// Returns the (open) target dataset
pub fn rasterize (src: &Dataset, dst: impl AsRef<Path>, args: &[&str])->Result<Dataset> {
    let csl = to_csl( args)?;
    let c_dst = path_cstring( dst.as_ref())?;
    let mut usage_error: c_int = 0;
    reset_last_gdal_error();

    unsafe {
        let opts = GDALRasterizeOptionsNew( csl.as_ptr() as *mut *mut c_char, ptr::null_mut());
        if opts.is_null() { return Err( misc_error( format!("invalid gdal_rasterize options {args:?}: {}", last_gdal_error()))) }
        let h_ds = GDALRasterize( c_dst.as_ptr(), ptr::null_mut(), src.c_dataset(), opts, &mut usage_error);
        GDALRasterizeOptionsFree( opts);
        check_result( "gdal_rasterize", h_ds, usage_error)
    }
}

//--- path based variants (no GDAL types in the interface). Sources are file names or GDAL paths (e.g. `/vsis3/..`)

fn open_src (src: &str)->Result<Dataset> {
    Dataset::open( src).map_err( |e| misc_error( format!("failed to open {src}: {e}")))
}

/// `gdal_translate` of the raster file `src` into `dst` (closed when the function returns)
pub fn translate_file (src: &str, dst: impl AsRef<Path>, args: &[&str])->Result<()> {
    let src_ds = open_src( src)?;
    translate( &src_ds, dst, args)?;
    Ok(())
}

/// `gdalwarp` of the raster files `srcs` into `dst` (closed when the function returns)
pub fn warp_files (srcs: &[&str], dst: impl AsRef<Path>, args: &[&str])->Result<()> {
    let src_dss = srcs.iter().map( |s| open_src( s)).collect::<Result<Vec<_>>>()?;
    let src_refs: Vec<&Dataset> = src_dss.iter().collect();
    warp( &src_refs, dst, args)?;
    Ok(())
}

/// `gdalwarp` of the raster files `srcs` into an in-memory raster with all bands converted to `T`. `args` must not
/// contain an output format (`-of`)
pub fn warp_files_to_raster<T: Pixel> (srcs: &[&str], args: &[&str])->Result<Raster<T>> {
    let src_dss = srcs.iter().map( |s| open_src( s)).collect::<Result<Vec<_>>>()?;
    let src_refs: Vec<&Dataset> = src_dss.iter().collect();
    let mut mem_args: Vec<&str> = vec!["-of", "MEM"];
    mem_args.extend_from_slice( args);
    let ds = warp( &src_refs, "", &mem_args)?;
    let (w, h) = ds.raster_size();
    read_raster_window_from_ds( &ds, &[], 0, 0, w, h)
}

/// `gdal_rasterize` of the vector file `src` into the raster file `dst` (closed when the function returns)
pub fn rasterize_file (src: &str, dst: impl AsRef<Path>, args: &[&str])->Result<()> {
    let src_ds = open_src( src)?;
    rasterize( &src_ds, dst, args)?;
    Ok(())
}

/// `gdaltindex` of the raster files `srcs` into the tile index `dst` (closed when the function returns)
pub fn tile_index_file (dst: impl AsRef<Path>, srcs: &[&str], args: &[&str])->Result<()> {
    tile_index( dst, srcs, args)?;
    Ok(())
}
