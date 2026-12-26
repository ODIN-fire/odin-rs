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

//! tests for WMS layer rendering of different data types (odin_gdal::wms_srv)

use std::{collections::HashMap, path::{Path, PathBuf}};
use gdal::{DriverManager, raster::{Buffer, GdalType}, spatial_ref::SpatialRef};
use odin_common::fs::EnvPathBuf;
use odin_gdal::{
    cmap::CmapEntry, errors::Result, geods::GeoDsSrs,
    wms_srv::{WmsConfig, WmsGetMap, WmsLayer, WmsLayerConfig, WmsRequest, WmsService, WmsStyleConfig, parse_wms_request}
};

const N: usize = 100; // raster size (N x N cells of 0.01deg)
const BBOX: &str = "-122.0,37.0,-121.0,38.0";

fn tmp_dir ()->odin_build::TestDir { odin_build::TestDir::new( "wms_layer") }

/// create a N x N EPSG:4326 GeoTIFF covering BBOX
fn create_ds<T: GdalType + Copy> (path: &Path, vs: Vec<T>, nodata: Option<f64>) {
    let driver = DriverManager::get_driver_by_name("GTiff").unwrap();
    let mut ds = driver.create_with_band_type::<T,_>( path, N, N, 1).unwrap();
    ds.set_geo_transform( &[-122.0, 0.01, 0.0, 38.0, 0.0, -0.01]).unwrap();
    ds.set_spatial_ref( &SpatialRef::from_epsg(4326).unwrap()).unwrap();

    let mut band = ds.rasterband(1).unwrap();
    band.set_no_data_value( nodata).unwrap();
    band.write( (0,0), (N,N), &mut Buffer::new( (N,N), vs)).unwrap();
}

fn get_map (params: &str)->WmsGetMap {
    let q = format!("service=WMS&version=1.1.1&request=GetMap&format=image/png&layers=test&srs=EPSG:4326&bbox={BBOX}&width={N}&height={N}&{params}");
    let q: HashMap<String,String> = q.split('&').filter_map( |kv| kv.split_once('=')).map( |(k,v)| (k.to_string(), v.to_string())).collect();
    let Ok(WmsRequest::GetMap(gm)) = parse_wms_request( &q) else { panic!("not a GetMap request") };
    gm
}

fn layer_config (path: &Path, nodata: Vec<f64>, styles: Vec<WmsStyleConfig>)->WmsLayerConfig {
    WmsLayerConfig { name: "test".into(), title: "test".into(), descr: None, path: EnvPathBuf( path.to_path_buf()), nodata, styles }
}

/// render and decode PNG, returning a function to get RGBA pixel values at (col,row)
fn render (layer: &WmsLayer, gm: &WmsGetMap)->impl Fn(usize,usize)->[u8;4] + use<> {
    let style = layer.style_for( gm).expect("unknown style");
    let png = layer.render_png( style, gm).unwrap();
    let img = image::load_from_memory( &png).unwrap().to_rgba8();
    assert_eq!( img.dimensions(), (N as u32, N as u32));
    move |x,y| img.get_pixel( x as u32, y as u32).0
}

#[test]
fn test_float_alpha () {
    let tmp = tmp_dir();
    // values increase from west to east (0..0.99), NaN in the NW corner and declared nodata in the southern rows
    let mut vs: Vec<f32> = (0..N*N).map( |i| (i % N) as f32 / N as f32).collect();
    for y in 0..10 { for x in 0..10 { vs[y*N + x] = f32::NAN; } }
    for y in 90..N { for x in 0..N { vs[y*N + x] = -9999.0; } }

    let path = tmp.join( "wms_f32.tif");
    create_ds( &path, vs, Some(-9999.0));

    let layer = WmsLayer::new( &layer_config( &path, vec![], vec![ WmsStyleConfig::Alpha{ min: 0.0, max: 1.0 }]), None).unwrap();
    assert!( layer.lut_base.is_none()); // no value lookup tables for float data

    let px = render( &layer, &get_map( "styles=alpha&color=0000ff&ndcolor=ff00ff80"));
    assert_eq!( px(50,50), [0,0,255,128]);   // value 0.5
    assert_eq!( px(0,50), [0,0,255,0]);      // value 0.0 is transparent
    assert_eq!( px(5,5), [255,0,255,128]);   // NaN
    assert_eq!( px(50,95), [255,0,255,128]); // declared nodata

    // cmap styles require 8 or 16 bit integer data
    let reader = |_: &Path| -> Result<Vec<CmapEntry>> { Ok( vec![]) };
    let res = WmsLayer::new( &layer_config( &path, vec![], vec![ WmsStyleConfig::Cmap( EnvPathBuf( path.clone()))]), Some(&reader));
    assert!( res.is_err());
}

#[test]
fn test_byte_cmap () {
    let tmp = tmp_dir();
    // values 0,1,2 repeating from west to east, declared nodata 255 in the southern rows, configured nodata 3 in the NW corner
    let mut vs: Vec<u8> = (0..N*N).map( |i| ((i % N) % 3) as u8).collect();
    for y in 0..10 { for x in 0..10 { vs[y*N + x] = 3; } }
    for y in 90..N { for x in 0..N { vs[y*N + x] = 255; } }

    let path = tmp.join( "wms_u8.tif");
    create_ds( &path, vs, Some(255.0));

    let reader = |_: &Path| -> Result<Vec<CmapEntry>> {
        Ok( vec![
            CmapEntry{ value: 0, name: "zero".into(), rgb: [255,0,0], is_nodata: false },
            CmapEntry{ value: 1, name: "one".into(), rgb: [0,255,0], is_nodata: false },
            CmapEntry{ value: 2, name: "two".into(), rgb: [0,0,255], is_nodata: false },
        ])
    };
    let styles = vec![ WmsStyleConfig::Cmap( EnvPathBuf( PathBuf::from("dummy.csv"))), WmsStyleConfig::Alpha{ min: 0.0, max: 2.0 }];
    let layer = WmsLayer::new( &layer_config( &path, vec![3.0], styles), Some(&reader)).unwrap();
    assert_eq!( layer.lut_base, Some(0));
    assert!( layer.json_legend().is_some());

    let px = render( &layer, &get_map( "ndcolor=ff00ff80")); // default (first) style is cmap
    assert_eq!( px(30,50), [255,0,0,255]);   // 30 % 3 == 0
    assert_eq!( px(31,50), [0,255,0,255]);
    assert_eq!( px(32,50), [0,0,255,255]);
    assert_eq!( px(5,5), [255,0,255,128]);   // configured nodata
    assert_eq!( px(50,95), [255,0,255,128]); // declared nodata

    let px = render( &layer, &get_map( "styles=alpha&color=00ff00")); // nodata transparent by default
    assert_eq!( px(31,50), [0,255,0,128]);
    assert_eq!( px(50,95), [0,0,0,0]);
}

#[test]
fn test_feature_value () {
    let tmp = tmp_dir();
    let mut vs: Vec<u8> = (0..N*N).map( |i| ((i % N) % 3) as u8).collect();
    for y in 90..N { for x in 0..N { vs[y*N + x] = 255; } }

    let path = tmp.join( "wms_u8_gfi.tif");
    create_ds( &path, vs, Some(255.0));

    let reader = |_: &Path| -> Result<Vec<CmapEntry>> {
        Ok( vec![ CmapEntry{ value: 1, name: "one".into(), rgb: [0,255,0], is_nodata: false } ])
    };
    let layer = WmsLayer::new( &layer_config( &path, vec![], vec![ WmsStyleConfig::Cmap( EnvPathBuf( PathBuf::from("dummy.csv")))]), Some(&reader)).unwrap();

    // cell (31,50) has value 1, cell centers are at -122.0 + (col+0.5)*0.01, 38.0 - (row+0.5)*0.01
    let fv = layer.feature_value( GeoDsSrs::WGS84, -122.0 + 31.5*0.01, 38.0 - 50.5*0.01).unwrap();
    assert_eq!( fv.value, 1.0);
    assert!( !fv.is_nodata);
    assert_eq!( fv.name.as_deref(), Some("one"));

    let fv = layer.feature_value( GeoDsSrs::WGS84, -122.0 + 32.5*0.01, 38.0 - 50.5*0.01).unwrap();
    assert_eq!( fv.value, 2.0);
    assert!( fv.name.is_none()); // not in the color map

    let fv = layer.feature_value( GeoDsSrs::WGS84, -121.5, 37.05).unwrap(); // southern rows have declared nodata
    assert!( fv.is_nodata);

    let fv = layer.feature_value( GeoDsSrs::WGS84, -100.0, 37.5).unwrap(); // outside of dataset
    assert!( fv.is_nodata);
}

/// dynamic layers (e.g. downloaded time steps) that are added and removed at runtime
#[test]
fn test_dynamic_layers () {
    let tmp = tmp_dir();
    let path = tmp.join( "wms_dyn.tif");
    create_ds( &path, vec![1.0f32; N*N], None);
    let cache_dir = tmp.join( "wms_dyn_cache");

    let config = WmsConfig { title: "dynamic".into(), max_cache: 1024*1024, max_renders: 1, max_downsample: 16.0, layers: vec![] };
    let wms = WmsService::new( config, cache_dir.clone(), None);
    assert!( wms.layer_names().is_empty());

    let layer = |name: &str| {
        let mut lc = layer_config( &path, vec![], vec![ WmsStyleConfig::Alpha{ min: 0.0, max: 1.0 }]);
        lc.name = name.into();
        WmsLayer::new( &lc, None).unwrap()
    };
    wms.add_layer( layer("a"));
    wms.add_layer( layer("b"));
    assert_eq!( wms.layer_names(), vec!["a", "b"]);
    assert!( wms.layer("a").is_some() && wms.has_layer("b"));

    // replacing a layer keeps its position but removes its cached images
    let cached = cache_dir.join("a").join("style").join("img.png");
    std::fs::create_dir_all( cached.parent().unwrap()).unwrap();
    std::fs::write( &cached, b"png").unwrap();
    let old = wms.layer("a").unwrap();
    wms.add_layer( layer("a"));
    assert_eq!( wms.layer_names(), vec!["a", "b"]);
    assert!( !cached.exists());
    assert!( old.res_m > 0.0); // shared layers stay usable for requests that still hold them

    std::fs::create_dir_all( cached.parent().unwrap()).unwrap();
    std::fs::write( &cached, b"png").unwrap();
    assert!( wms.remove_layer("a"));
    assert!( !wms.remove_layer("a"));
    assert_eq!( wms.layer_names(), vec!["b"]);
    assert!( !cache_dir.join("a").exists());
}

#[test]
fn test_rgba () {
    let tmp = tmp_dir();
    // RGBA image: red west half, blue east half, transparent NW quadrant. Overviews are used for coarse requests
    let path = tmp.join( "wms_rgba.tif");
    {
        let driver = DriverManager::get_driver_by_name("GTiff").unwrap();
        let mut ds = driver.create_with_band_type::<u8,_>( &path, N, N, 4).unwrap();
        ds.set_geo_transform( &[-122.0, 0.01, 0.0, 38.0, 0.0, -0.01]).unwrap();
        ds.set_spatial_ref( &SpatialRef::from_epsg(4326).unwrap()).unwrap();
        for b in 0..4 {
            let vs: Vec<u8> = (0..N*N).map( |i| {
                let (x, y) = (i % N, i / N);
                match b {
                    0 => if x < N/2 { 255 } else { 0 },
                    1 => 0,
                    2 => if x < N/2 { 0 } else { 255 },
                    _ => if x < N/2 && y < N/2 { 0 } else { 255 }
                }
            }).collect();
            ds.rasterband( b+1).unwrap().write( (0,0), (N,N), &mut Buffer::new( (N,N), vs)).unwrap();
        }
        ds.build_overviews( "NEAREST", &[2, 4], &[]).unwrap();
    }

    let layer = WmsLayer::new( &layer_config( &path, vec![], vec![ WmsStyleConfig::Rgba ]), None).unwrap();
    let px = render( &layer, &get_map( "styles="));
    assert_eq!( px(10,10)[3], 0);            // transparent quadrant
    assert_eq!( px(10,70), [255,0,0,255]);   // red
    assert_eq!( px(90,30), [0,0,255,255]);   // blue

    // coarse request (4x larger area -> overview level 1), pixels outside the dataset are transparent
    let q = format!("service=WMS&version=1.1.1&request=GetMap&format=image/png&layers=test&srs=EPSG:4326&bbox=-123.5,35.5,-119.5,39.5&width={N}&height={N}&styles=");
    let q: HashMap<String,String> = q.split('&').filter_map( |kv| kv.split_once('=')).map( |(k,v)| (k.to_string(), v.to_string())).collect();
    let Ok(WmsRequest::GetMap(gm)) = parse_wms_request( &q) else { panic!("not a GetMap request") };
    let px = render( &layer, &gm);
    assert_eq!( px(5,5)[3], 0);              // outside
    assert_eq!( px(42,60), [255,0,0,255]);   // red part of the dataset (cols 37..62, rows 37..62)
    assert_eq!( px(58,45), [0,0,255,255]);   // blue part

    // non-byte data is rejected
    let fpath = tmp.join( "wms_rgba_f32.tif");
    create_ds( &fpath, vec![ 0.5f32; N*N], None);
    assert!( WmsLayer::new( &layer_config( &fpath, vec![], vec![ WmsStyleConfig::Rgba ]), None).is_err());
}
