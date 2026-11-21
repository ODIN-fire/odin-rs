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

//! test for get_linear_range with a coordinate variable like the GOES-R `x` scan angles (scaled Int16 indices)

use gdal::{DriverManager, raster::Buffer};
use odin_gdal::get_linear_range;

#[test]
fn test_linear_range () {
    let n = 2500;
    let (scale, offset) = (5.6e-05, -0.101332); // GOES-19 CONUS C13 x variable

    let driver = DriverManager::get_driver_by_name("MEM").unwrap();
    let ds = driver.create_with_band_type::<i16,_>( "", n, 1, 1).unwrap();
    let mut band = ds.rasterband(1).unwrap();
    band.set_scale( scale).unwrap();
    band.set_offset( offset).unwrap();
    let raw: Vec<i16> = (0..n as i16).collect();
    band.write( (0,0), (n,1), &mut Buffer::new( (n,1), raw)).unwrap();

    let r = get_linear_range::<f64>( &ds, 1).unwrap();
    assert_eq!( r.len(), n);
    assert!( (r.inc() - scale).abs() < 1e-12, "{}", r.inc());
    assert!( (r.at(0) - offset).abs() < 1e-12);
    assert!( (r.at(n-1) - (offset + scale * (n-1) as f64)).abs() < 1e-12, "{}", r.at(n-1)); // last value is exact
}
