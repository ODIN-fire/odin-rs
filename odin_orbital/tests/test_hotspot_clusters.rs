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

//! tests for hotspot cluster computation

use chrono::Utc;
use uom::si::{f64::Length, length::meter};
use odin_common::{angle::{Angle180, Latitude, Longitude}, cartesian3::Cartesian3};
use odin_orbital::{Hotspot, HotspotConfidence, compute_hotspot_clusters};

/// a hotspot with a square footprint of `size` meters at an ECEF offset of (dy,dz) meters from a point on the equator
fn hotspot (dy: f64, dz: f64, size: f64)->Hotspot {
    let pos = Cartesian3 { x: 6378137.0, y: dy, z: dz };
    Hotspot {
        pos: pos.clone(), lon: Longitude::from_degrees(0.0), lat: Latitude::from_degrees(0.0),
        area: [pos.clone(), pos.clone(), pos.clone(), pos],
        scan: Length::new::<meter>(size), track: Length::new::<meter>(size),
        rot: Angle180::from_degrees(0.0), dist: Length::new::<meter>(0.0),
        date: Utc::now(), conf: Some(HotspotConfidence::Medium), temp: None, frp: None, cluster: None
    }
}

#[test]
fn test_clusters() {
    let mut hs = vec![
        // 3 pixel L-shaped cluster with a diagonal neighbor (20m pixels)
        hotspot( 0.0, 0.0, 20.0), hotspot( 20.0, 0.0, 20.0), hotspot( 40.0, 20.0, 20.0),
        // isolated pixel (2 pixels gap)
        hotspot( 100.0, 0.0, 20.0),
        // pair of 30m (Landsat) pixels
        hotspot( 0.0, 1000.0, 30.0), hotspot( 30.0, 1000.0, 30.0),
        // low resolution (VIIRS) pixels are not clustered
        hotspot( 0.0, 5000.0, 375.0), hotspot( 375.0, 5000.0, 375.0),
    ];
    compute_hotspot_clusters( &mut hs);

    let sizes: Vec<Option<u32>> = hs.iter().map( |h| h.cluster).collect();
    assert_eq!( sizes, vec![ Some(3), Some(3), Some(3), Some(1), Some(2), Some(2), None, None]);
}

#[test]
fn test_chain_cluster() {
    // a fire line of 50 connected pixels is one cluster, even across spatial hash cells
    let mut hs: Vec<Hotspot> = (0..50).map( |i| hotspot( i as f64 * 20.0, i as f64 * 5.0, 20.0)).collect();
    compute_hotspot_clusters( &mut hs);
    assert!( hs.iter().all( |h| h.cluster == Some(50)));
}
