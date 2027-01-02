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

//! the default hotspot importer configs have to parse with and without the optional `dem` and `bbox` entries

use odin_orbital::{firms::FirmsConfig, sentinel2_hotspots::Sentinel2HotspotConfig};

fn config_src (name: &str)->String {
    std::fs::read_to_string( format!("{}/configs/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

#[test]
fn test_firms_dem() {
    for name in ["firms.ron", "firms-aus.ron"] {
        let src = config_src( name);
        let config: FirmsConfig = ron::from_str( &src).unwrap();
        assert!( config.dem.is_some());
        assert!( config.bbox.is_some());

        let line = src.lines().find( |l| l.trim_start().starts_with( "dem:")).unwrap();
        let config: FirmsConfig = ron::from_str( &src.replace( line, "")).unwrap(); // dem is optional
        assert!( config.dem.is_none());
    }
}

#[test]
fn test_sentinel2_dem() {
    let src = config_src( "sentinel-2_hotspots.ron");
    let config: Sentinel2HotspotConfig = ron::from_str( &src).unwrap();
    assert!( config.dem.is_none());

    let config: Sentinel2HotspotConfig = ron::from_str( &src.replace( "//dem:", "dem:")).unwrap();
    assert!( config.dem.is_some());
}

#[test]
fn test_bbox() {
    // FIRMS bbox is optional (global download)
    let src = config_src( "firms.ron");
    let start = src.find( "    bbox:").unwrap();
    let end = start + src[start..].find( ")),").unwrap() + 3;
    let config: FirmsConfig = ron::from_str( &format!("{}{}", &src[..start], &src[end..])).unwrap();
    assert!( config.bbox.is_none());

    // the commented S2 bbox example has to be valid and use the same type
    let src = config_src( "sentinel-2_hotspots.ron");
    let line = src.lines().find( |l| l.trim_start().starts_with( "bbox:")).unwrap();
    let example = line.split( "// e.g. ").nth(1).unwrap();
    let config: Sentinel2HotspotConfig = ron::from_str( &src.replace( line, &format!("    bbox: {example},"))).unwrap();
    assert_eq!( config.bbox.unwrap().to_wsen_degrees(), [-125.0, 32.0, -114.0, 42.5]);
}
