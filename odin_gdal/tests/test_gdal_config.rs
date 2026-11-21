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

//! tests for GdalConfig (GDAL_CACHEMAX), which is applied when the odin_gdal crate is loaded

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
