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

//! tests for the odin_gdal raster value types (Raster, RasterInfo, WriteOptions, RasterWriter)

use odin_build::TestDir;
use odin_gdal::{
    BandInfo, Crs, GeoGrid, PixelType, Raster, RasterWriter, WriteOptions, RasterFormat, Compression, Resampling, ColorInterp,
    read_raster_info, read_raster, read_raster_window, write_raster, errors::Result
};

fn nodatas (bands: &[BandInfo])->Vec<Option<f64>> { bands.iter().map( |b| b.nodata).collect() }

fn test_grid (width: usize, height: usize)->GeoGrid {
    GeoGrid::north_up( -122.0, 38.0, 0.01, 0.01, width, height, Crs::WGS84)
}

fn ramp (grid: &GeoGrid, scale: f32)->Vec<f32> {
    (0..grid.len()).map( |i| i as f32 * scale).collect()
}

#[test]
fn test_write_read_gtiff ()->Result<()> {
    let tmp = TestDir::new( "raster_gtiff");
    let path = tmp.join( "ramp.tif");
    let grid = test_grid( 40, 30);

    let mut raster = Raster::from_values( grid.clone(), ramp( &grid, 0.5), Some(-1.0))?;
    raster.push_band( ramp( &grid, 2.0), BandInfo::new( None))?;
    raster.set( 0, 3, 2, -1.0);

    // GeoTIFF only has one nodata value for all bands
    assert!( write_raster( &path, &raster, &WriteOptions::gtiff()).is_err());
    assert!( !path.exists() && !tmp.join( "ramp.tmp.tif").exists());
    raster.band_info[1].nodata = Some(-1.0);

    write_raster( &path, &raster, &WriteOptions::gtiff().with_predictor())?;
    assert!( path.is_file());
    assert!( !tmp.join( "ramp.tmp.tif").exists()); // temp file renamed

    let info = read_raster_info( &path)?;
    assert_eq!( info.n_bands(), 2);
    assert_eq!( info.pixel_type, Some(PixelType::F32));
    assert_eq!( nodatas( &info.band_info), vec![Some(-1.0), Some(-1.0)]);
    assert_eq!( info.grid.width, 40);
    assert_eq!( info.grid.height, 30);
    assert_eq!( info.grid.crs, Some(Crs::WGS84));
    assert!( info.grid.is_north_up());
    for (a,b) in info.grid.geo_transform.iter().zip( grid.geo_transform.iter()) { assert!( (a-b).abs() < 1e-12) }

    let r: Raster<f32> = read_raster( &path, &[])?;
    assert_eq!( r.n_bands(), 2);
    assert_eq!( r.bands, raster.bands);
    assert_eq!( r.get( 0, 3, 2), -1.0);

    let r2: Raster<f64> = read_raster( &path, &[2])?; // single band, converted
    assert_eq!( r2.n_bands(), 1);
    assert_eq!( r2.get( 0, 5, 1), ((40 + 5) as f32 * 2.0) as f64);

    assert!( read_raster::<f32>( &path, &[3]).is_err());
    Ok(())
}

#[test]
fn test_read_window ()->Result<()> {
    let tmp = TestDir::new( "raster_window");
    let path = tmp.join( "ramp.tif");
    let grid = test_grid( 20, 10);
    write_raster( &path, &Raster::from_values( grid.clone(), ramp( &grid, 1.0), None)?, &WriteOptions::gtiff())?;

    let w: Raster<f32> = read_raster_window( &path, &[1], 5, 2, 4, 3)?;
    assert_eq!( (w.width(), w.height()), (4, 3));
    assert_eq!( w.get( 0, 0, 0), (2 * 20 + 5) as f32);
    assert_eq!( w.get( 0, 3, 2), (4 * 20 + 8) as f32);

    let (west, _, _, north) = w.grid.bounds();
    assert!( (west - (-122.0 + 5.0 * 0.01)).abs() < 1e-9);
    assert!( (north - (38.0 - 2.0 * 0.01)).abs() < 1e-9);

    assert!( read_raster_window::<f32>( &path, &[1], 18, 0, 4, 3).is_err()); // outside
    Ok(())
}

#[test]
fn test_write_png ()->Result<()> {
    let tmp = TestDir::new( "raster_png");
    let path = tmp.join( "rgb.png");
    let grid = GeoGrid::new( 16, 8, [0.0, 1.0, 0.0, 0.0, 0.0, 1.0], None);
    let mut raster = Raster::<u8>::filled( grid, 3, 0, None);
    raster.set( 0, 1, 1, 255);
    raster.set( 2, 15, 7, 128);

    let opts = WriteOptions::for_path( &path)?;
    assert_eq!( opts.format, RasterFormat::Png);
    write_raster( &path, &raster, &opts)?;

    let r: Raster<u8> = read_raster( &path, &[])?;
    assert_eq!( r.n_bands(), 3);
    assert_eq!( r.bands, raster.bands);
    assert_eq!( r.grid.crs, None);
    Ok(())
}

#[test]
fn test_raster_writer ()->Result<()> {
    let tmp = TestDir::new( "raster_writer");
    let path = tmp.join( "strips.tif");
    let grid = test_grid( 600, 512);
    let opts = WriteOptions::gtiff().with_compression( Compression::Zstd).with_tiles( 256).with_overviews( Resampling::Average);

    let mut w = RasterWriter::<u16>::create( &path, &grid, 1, Some(0.0), &opts)?;
    for y0 in (0..grid.height).step_by( 256) {
        let values: Vec<u16> = (0..grid.width * 256).map( |i| ((y0 * grid.width + i) % 60000) as u16).collect();
        w.write_band_rows( 1, y0, 256, &values)?;
    }
    assert!( !path.exists()); // not yet finished
    w.finish()?;

    let r: Raster<u16> = read_raster( &path, &[1])?;
    assert_eq!( nodatas( &r.band_info), vec![Some(0.0)]);
    assert_eq!( r.get( 0, 10, 300), ((300 * 600 + 10) % 60000) as u16);
    Ok(())
}

#[test]
fn test_raster_writer_interleaved ()->Result<()> {
    let tmp = TestDir::new( "raster_writer_rgba");
    let path = tmp.join( "rgba.tif");
    let grid = test_grid( 8, 4);

    let mut w = RasterWriter::<u8>::create( &path, &grid, 4, None, &WriteOptions::gtiff())?;
    w.set_color_interpretation( &[ColorInterp::Red, ColorInterp::Green, ColorInterp::Blue, ColorInterp::Alpha])?;
    let rgba: Vec<u8> = (0..grid.len()).flat_map( |i| [i as u8, 10, 20, 255]).collect();
    w.write_interleaved_rows( 0, 4, &rgba)?;
    w.finish()?;

    let r: Raster<u8> = read_raster( &path, &[])?;
    assert_eq!( r.get( 0, 5, 2), (2 * 8 + 5) as u8);
    assert_eq!( r.get( 1, 5, 2), 10);
    assert_eq!( r.get( 3, 0, 0), 255);
    Ok(())
}

#[test]
fn test_unfinished_writer_removes_tmp ()->Result<()> {
    let tmp = TestDir::new( "raster_writer_drop");
    let path = tmp.join( "dropped.tif");
    {
        let _w = RasterWriter::<f32>::create( &path, &test_grid( 4, 4), 1, None, &WriteOptions::gtiff())?;
        assert!( tmp.join( "dropped.tmp.tif").exists());
    }
    assert!( !tmp.join( "dropped.tmp.tif").exists());
    assert!( !path.exists());
    Ok(())
}

#[test]
fn test_band_metadata ()->Result<()> {
    let tmp = TestDir::new( "raster_metadata");
    let path = tmp.join( "md.tif");
    let grid = test_grid( 4, 4);
    let mut raster = Raster::<f32>::filled( grid, 2, 1.0, None);
    raster.set_band_metadata_item( 1, "GRIB_ELEMENT", "TMP");
    raster.band_info[1].description = Some("temperature".into());
    raster.band_info[1].scale = Some(0.5);
    raster.set_metadata_item( "forecast_epoch", "1767000000");
    assert_eq!( raster.band_metadata_item( 1, "GRIB_ELEMENT"), Some("TMP"));
    write_raster( &path, &raster, &WriteOptions::gtiff())?;

    let info = read_raster_info( &path)?;
    assert_eq!( info.band_metadata_item( 2, "GRIB_ELEMENT"), Some("TMP"));
    assert_eq!( info.band_metadata_item( 1, "GRIB_ELEMENT"), None);
    assert_eq!( info.find_bands( |k,v| k == "GRIB_ELEMENT" && v == "TMP"), vec![2]);

    let r: Raster<f32> = read_raster( &path, &[2])?;
    assert_eq!( r.band_metadata_item( 0, "GRIB_ELEMENT"), Some("TMP"));
    assert_eq!( r.band_info[0].description.as_deref(), Some("temperature"));
    assert_eq!( r.band_info[0].scale, Some(0.5));
    assert_eq!( r.metadata_item( "forecast_epoch"), Some("1767000000"));
    assert_eq!( info.metadata_item( "forecast_epoch"), Some("1767000000"));
    assert_eq!( info.find_band( &[("GRIB_ELEMENT","TMP")]), Some(2));
    assert_eq!( info.find_band( &[("GRIB_ELEMENT","TMP"),("X","Y")]), None);
    Ok(())
}

#[test]
fn test_warp_raster ()->Result<()> {
    use odin_gdal::{CrsTransform, WarpTarget, warp_raster};

    // 10x10 UTM 10N grid of 1km cells around -123,38 with a nodata cell
    let (x0, y0) = CrsTransform::new( &Crs::WGS84, &Crs::Epsg(32610))?.transform_point( -123.0, 38.0)?;
    let grid = GeoGrid::north_up( x0, y0, 1000.0, 1000.0, 10, 10, Crs::Epsg(32610));
    let mut utm = Raster::<f32>::filled( grid, 2, 5.0, Some(-1.0));
    utm.bands[1].iter_mut().for_each( |v| *v = 7.0);
    utm.set_band_metadata_item( 1, "NAME", "seven");

    let (w,s,e,n) = CrsTransform::new( &Crs::Epsg(32610), &Crs::WGS84)?.transform_bounds( utm.grid.bounds())?;
    let (w,s,e,n) = (w - 0.05, s - 0.05, e + 0.05, n + 0.05); // target extends beyond the source grid
    let tgt = WarpTarget::new( Crs::WGS84).with_bounds( w, s, e, n).with_size( 20, 16).with_src_nodata( -1.0).with_nodata( -1.0);
    let wgs84 = warp_raster( &utm, &tgt)?;

    assert_eq!( (wgs84.width(), wgs84.height(), wgs84.n_bands()), (20, 16, 2));
    assert_eq!( wgs84.grid.crs, Some(Crs::WGS84));
    assert_eq!( nodatas( &wgs84.band_info), vec![Some(-1.0), Some(-1.0)]);
    let (ww,ws,we,wn) = wgs84.grid.bounds();
    assert!( (ww-w).abs() < 1e-9 && (ws-s).abs() < 1e-9 && (we-e).abs() < 1e-9 && (wn-n).abs() < 1e-9);
    assert_eq!( wgs84.get( 0, 10, 8), 5.0); // center cells have source data
    assert_eq!( wgs84.get( 1, 10, 8), 7.0);
    assert_eq!( wgs84.get( 0, 0, 0), -1.0); // outside of the source grid
    assert_eq!( wgs84.get( 1, 19, 15), -1.0);
    assert_eq!( wgs84.band_metadata_item( 1, "NAME"), Some("seven"));

    let plain = Raster::<u8>::filled( GeoGrid::new( 2, 2, [0.0,1.0,0.0,0.0,0.0,1.0], None), 1, 0, None);
    assert!( warp_raster( &plain, &tgt).is_err()); // no source CRS
    Ok(())
}
