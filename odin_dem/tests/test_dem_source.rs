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

//! DemSource configuration checks (a missing DEM file is a configuration error that is reported on the console)

use std::path::PathBuf;
use odin_common::fs::EnvPathBuf;
use odin_dem::DemSource;

#[tokio::test]
async fn test_missing_dem_file () {
    let src = DemSource::File( EnvPathBuf( PathBuf::from("/does/not/exist/dem.vrt")));
    let err = src.check().unwrap_err();
    assert!( err.to_string().contains("/does/not/exist/dem.vrt"), "{err}"); // error names the path

    // queries fail with the same (named) error instead of a GDAL null pointer
    let err = src.get_heights( None, &[(-122.0, 37.0)]).await.unwrap_err();
    assert!( err.to_string().contains("/does/not/exist/dem.vrt"), "{err}");

    assert!( DemSource::Server("http://localhost:9019".into()).check().is_ok()); // servers are not checked
}
