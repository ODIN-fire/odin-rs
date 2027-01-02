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

//! tests for the odin_gdal CrsTransform and NcFile abstractions

use std::path::Path;
use gdal::{DriverManager, Metadata, raster::{Buffer, RasterCreationOptions}};
use odin_build::TestDir;
use odin_gdal::{Crs, CrsTransform, NcFile, errors::Result};

#[test]
fn test_crs_transform ()->Result<()> {
    let ct = CrsTransform::new( &Crs::WGS84, &Crs::Epsg(32610))?; // UTM 10N, central meridian -123
    let (x, y) = ct.transform_point( -123.0, 0.0)?;
    assert!( (x - 500000.0).abs() < 1e-3, "x={x}");
    assert!( y.abs() < 1e-3, "y={y}");

    let mut xs = [-123.0, -122.0];
    let mut ys = [37.0, 38.0];
    ct.transform_points( &mut xs, &mut ys)?;
    assert!( xs[0] < 500000.0 + 1e-3 && xs[1] > 500000.0);
    assert!( ys[1] > ys[0]);

    let back = CrsTransform::new( &Crs::Epsg(32610), &Crs::WGS84)?;
    let (lon, lat) = back.transform_point( xs[1], ys[1])?;
    assert!( (lon - -122.0).abs() < 1e-9 && (lat - 38.0).abs() < 1e-9);

    let (w,s,e,n) = back.transform_bounds( (xs[0], ys[0], xs[1], ys[1]))?;
    assert!( w <= -123.0 + 1e-9 && e >= -122.0 - 1e-9 && s <= 37.0 + 1e-9 && n >= 38.0 - 1e-9);

    assert!( ct.transform_points( &mut [0.0], &mut []).is_err());
    Ok(())
}

/// create a (classic) netCDF file with a scaled 2-dim i16 variable `Band1` and a global `title` attribute
fn create_nc_file (path: &Path) { create_nc_file_with( path, &[]) }

/// create a netCDF file with the given netCDF driver creation options (e.g. `FORMAT=NC4` for a HDF5 based file)
fn create_nc_file_with (path: &Path, opts: &[&str]) {
    let mem = DriverManager::get_driver_by_name("MEM").unwrap();
    let mut ds = mem.create_with_band_type::<i16,_>( "", 4, 3, 1).unwrap();
    ds.set_geo_transform( &[0.0, 1.0, 0.0, 3.0, 0.0, -1.0]).unwrap();
    ds.set_metadata_item( "NC_GLOBAL#title", "odin test", "").unwrap();
    let mut band = ds.rasterband(1).unwrap();
    band.set_scale( 0.5).unwrap();
    band.set_offset( 10.0).unwrap();
    let values: Vec<i16> = (0..12).collect();
    band.write( (0,0), (4,3), &mut Buffer::new( (4,3), values)).unwrap();

    let nc = DriverManager::get_driver_by_name("netCDF").unwrap();
    ds.create_copy( &nc, path, &RasterCreationOptions::from_iter( opts.iter().copied())).unwrap();
}

fn check_nc (nc: &NcFile)->Result<()> {
    assert_eq!( nc.attribute_string( "title")?, "odin test");
    assert_eq!( nc.var_shape( "Band1")?, vec![3, 4]);
    assert_eq!( nc.var_len( "Band1")?, 12);
    assert_eq!( nc.var_attribute_f64( "Band1", "scale_factor")?, Some(0.5));
    assert_eq!( nc.var_attribute_f64( "Band1", "no_such_attr")?, None);

    let raw: Vec<i16> = nc.read_var( "Band1")?;
    assert_eq!( raw.len(), 12);
    let mut sorted = raw.clone();
    sorted.sort();
    assert_eq!( sorted, (0..12).collect::<Vec<i16>>()); // row order depends on the netCDF bottom-up convention

    let scaled = nc.read_var_scaled( "Band1")?;
    for (r,s) in raw.iter().zip( scaled.iter()) { assert_eq!( *s, *r as f64 * 0.5 + 10.0) }

    assert!( nc.read_var::<f32>( "no_such_var").is_err());
    Ok(())
}

#[test]
fn test_nc_file ()->Result<()> {
    let tmp = TestDir::new( "nc_file");
    let path = tmp.join( "test.nc");
    create_nc_file( &path);

    check_nc( &NcFile::open( &path)?)?;

    let data = std::fs::read( &path)?;
    {
        let nc1 = NcFile::from_bytes( "test.nc", data.clone())?; // concurrently open memory files get unique names
        let nc2 = NcFile::from_bytes( "test.nc", data)?;
        check_nc( &nc1)?;
        check_nc( &nc2)?;
    }
    assert!( NcFile::from_bytes( "garbage.nc", vec![1,2,3]).is_err());
    Ok(())
}

/// concurrent reads of the same netCDF-4 data through the GDAL netCDF driver (`.nc` names) and the GDAL HDF5 driver
/// (`.h5` names, as for JPSS VIIRS SDRs). Both end up in libhdf5, which is usually not built thread-safe. Without the
/// odin_gdal HDF5 lock this crashed (SIGSEGV in `H5I__register`)
#[test]
fn test_concurrent_nc_hdf5 ()->Result<()> {
    let tmp = TestDir::new( "nc_hdf5_concurrent");
    let path = tmp.join( "test4.nc");
    create_nc_file_with( &path, &["FORMAT=NC4"]);
    let data = std::sync::Arc::new( std::fs::read( &path)?);

    let threads: Vec<_> = (0..8).map( |i| {
        let data = data.clone();
        std::thread::spawn( move || {
            let name = if i % 2 == 0 { "test4.nc" } else { "test4.h5" };
            for _ in 0..50 {
                let nc = NcFile::from_bytes( name, data.as_ref().clone()).expect( name);
                let v: Vec<i16> = nc.read_var( "Band1").expect( name);
                assert_eq!( v.len(), 12, "{name}");
                let _ = nc.attribute_string( "title");
            }
        })
    }).collect();
    for t in threads { assert!( t.join().is_ok()) }
    Ok(())
}
