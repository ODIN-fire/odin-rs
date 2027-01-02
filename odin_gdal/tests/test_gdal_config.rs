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

//! tests for GdalConfig (GDAL_CACHEMAX, GDAL_NUM_THREADS, OPJ_NUM_THREADS), which is applied when the odin_gdal crate is loaded

use odin_gdal::{GdalConfig, GdalCacheMax, load_config};

#[test]
fn test_cache_max_spec () {
    assert_eq!( GdalCacheMax::Mb(256).spec(), "256");
    assert_eq!( GdalCacheMax::Mb(200_000).spec(), (200_000u64 * 1024 * 1024).to_string()); // GDAL reads large values as bytes
    assert_eq!( GdalCacheMax::Percent(10.0).spec(), "10%");
    assert_eq!( GdalCacheMax::Percent(150.0).spec(), "100%");

    let c: GdalConfig = ron::from_str( "GdalConfig( cache_max: Some(Percent(7.5)))").unwrap();
    assert_eq!( c.cache_max, Some( GdalCacheMax::Percent(7.5)));
    let c: GdalConfig = ron::from_str( "GdalConfig()").unwrap();
    assert!( c.cache_max.is_none());
    assert_eq!( c.num_threads, Some(1)); // single threaded by default (JPEG2000 block cache defect)
    assert_eq!( GdalConfig::default().num_threads, Some(1)); // also without gdal.ron
    let c: GdalConfig = ron::from_str( "GdalConfig( num_threads: None)").unwrap();
    assert!( c.num_threads.is_none());
    let c: GdalConfig = ron::from_str( "GdalConfig( num_threads: Some(4))").unwrap();
    assert_eq!( c.num_threads, Some(4));
    assert_eq!( c.jp2_decode_threads, Some(4)); // default
    assert_eq!( GdalConfig::default().jp2_decode_threads, Some(4));
    let c: GdalConfig = ron::from_str( "GdalConfig( jp2_decode_threads: Some(8))").unwrap();
    assert_eq!( c.jp2_decode_threads, Some(8));
    let c: GdalConfig = ron::from_str( "GdalConfig( jp2_decode_threads: None)").unwrap();
    assert!( c.jp2_decode_threads.is_none());
    assert!( ron::from_str::<GdalConfig>( "GdalConfig( cache_max: Some(Gb(1)))").is_err());
}

#[test]
fn test_applied_at_init () {
    if std::env::var("GDAL_CACHEMAX").is_ok() { return } // explicit environment setting takes precedence
    let config: GdalConfig = load_config( "gdal.ron").unwrap();
    let Some(cache_max) = config.cache_max else { return };

    // the crate initializer has set the config option before GDAL allocated its cache
    assert_eq!( gdal::config::get_config_option( "GDAL_CACHEMAX", "").unwrap(), cache_max.spec());
    if let GdalCacheMax::Mb(mb) = cache_max {
        let n = unsafe { gdal_sys::GDALGetCacheMax64() };
        println!("GDAL cache max: {n} bytes");
        assert_eq!( n as u64, mb * 1024 * 1024);
    }
}

#[test]
fn test_num_threads_applied_at_init () {
    if std::env::var("GDAL_NUM_THREADS").is_ok() { return } // explicit environment setting takes precedence
    let config = match load_config::<GdalConfig>( "gdal.ron") { Ok(c) => c, Err(_) => GdalConfig::default() };
    let Some(n) = config.num_threads else { return };
    assert_eq!( gdal::config::get_config_option( "GDAL_NUM_THREADS", "").unwrap(), n.to_string());
}

#[test]
fn test_jp2_decode_threads_applied_at_init () {
    let config = match load_config::<GdalConfig>( "gdal.ron") { Ok(c) => c, Err(_) => GdalConfig::default() };
    let Some(n) = config.jp2_decode_threads else { return };
    // either set by the crate initializer or explicitly set in the environment (which takes precedence)
    let v = std::env::var("OPJ_NUM_THREADS").expect("OPJ_NUM_THREADS not set");
    assert!( !v.is_empty());
    println!("OPJ_NUM_THREADS={v} (config: {n})");
}
