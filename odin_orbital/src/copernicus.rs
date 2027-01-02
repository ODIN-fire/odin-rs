/*
 * Copyright © 2026, United States Government, as represented by the Administrator of
 * the National Aeronautics and Space Administration. All rights reserved.
 *
 * The “ODIN” software is licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License. You may obtain a copy
 * of the License at http://www.apache.org/licenses/LICENSE-2.0.
 *
 * Unless required by applicable law or agreed to in writing, software distributed under
 * the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND,
 * either express or implied. See the License for the specific language governing permissions
 * and limitations under the License.
 */
use odin_common::geo::GeoRect;
use std::{fs,collections::HashSet, num::NonZero};
use kiddo::{ImmutableKdTree, KdTree, dist::SquaredEuclidean, leaf_strategies::VecOfArenas, stem_strategies::eytzinger::Eytzinger};
use rkyv::{ from_bytes, {rancor::Error as RkyvError}};
use odin_build::pkg_data_dir;
use uom::si::{f64::Length, length::meter};
use crate::{errors::Result,overpass::Overpass};

pub type TileKdTree = KdTree<f64, u64, Eytzinger, VecOfArenas<f64,u64,3,32>,3,32>;

pub fn tile_enc (tile_id: &str)->u64 {
    let tc = tile_id.as_bytes();

    let tile_enc: u64 =
        tc[0] as u64
        | (tc[1] as u64) << 8
        | (tc[2] as u64) << 16
        | (tc[3] as u64) << 32
        | (tc[4] as u64) << 40;
    tile_enc
}

pub fn tile_dec (tile_enc: u64)->String {
    let bs: [u8;5] = [
        (tile_enc & 0xff) as u8,
        ((tile_enc >> 8) & 0xff) as u8,
        ((tile_enc >> 16) & 0xff) as u8,
        ((tile_enc >> 32) & 0xff) as u8,
        ((tile_enc >> 40) & 0xff) as u8
    ];

    String::from_utf8_lossy(&bs).into()
}

pub fn load_kdtree ()->Result<TileKdTree> {
    let path = pkg_data_dir!().join("s2a-tiles.rkyv");
    let bytes = fs::read( &path)?;
    Ok( from_bytes::<TileKdTree,RkyvError>(&bytes)? )
}

pub fn get_overpass_tiles (kdtree: &TileKdTree, overpass: &Overpass, radius: Length)->Vec<String> {
    let mut set: HashSet<String> = HashSet::new();
    let dist = radius.get::<meter>().powi(2);

    let track = &overpass.track;
    for ecef in track {
        let nearest = kdtree
            .query( &[ecef.x, ecef.y, ecef.z])
            .best_n_within::<SquaredEuclidean<f64>>( dist, NonZero::new(64 as usize).unwrap())
            .execute();

        for nn in nearest.iter() {
            let tile_id = tile_dec(nn.item);
            set.insert( tile_id);
        }
    }

    let mut tiles = Vec::from_iter(set);
    tiles.sort();

    tiles
}

/// get the tiles within `radius` of the ground track points of `overpass` that are inside of the optional `bbox`
/// \[west,south,east,north\] (degrees). Without bbox this is the same as [`get_overpass_tiles`]
pub fn get_overpass_tiles_in_bbox (kdtree: &TileKdTree, overpass: &Overpass, radius: Length, bbox: Option<[f64;4]>)->Vec<String> {
    let Some(bbox) = bbox else { return get_overpass_tiles( kdtree, overpass, radius) };

    let mut set: HashSet<String> = HashSet::new();
    let dist = radius.get::<meter>().powi(2);

    for ecef in &overpass.track {
        let c = odin_common::cartographic::Cartographic::from(ecef);
        let (lon, lat) = (c.longitude.to_degrees(), c.latitude.to_degrees());
        if lon < bbox[0] || lon > bbox[2] || lat < bbox[1] || lat > bbox[3] { continue }

        let nearest = kdtree
            .query( &[ecef.x, ecef.y, ecef.z])
            .best_n_within::<SquaredEuclidean<f64>>( dist, NonZero::new(64 as usize).unwrap())
            .execute();
        for nn in nearest.iter() { set.insert( tile_dec(nn.item)); }
    }

    let mut tiles = Vec::from_iter(set);
    tiles.sort();
    tiles
}

/// get the tiles that cover the swath of `overpass` (inside of the optional `bbox`).
/// This samples the swath area on a regular grid with about `step_km` spacing and returns the tiles with the nearest
/// center for each sample point, i.e. it is more accurate than [`get_overpass_tiles`] (which has to use a search radius
/// that either misses swath edge tiles or includes tiles outside of the swath). The bbox and the swath are extended by
/// one step to include tiles that are only partially covered. This is still a slight underestimate since STAC searches
/// also return tiles that only overlap by a sliver (MGRS tiles overlap by ~10km)
pub fn get_swath_tiles (kdtree: &TileKdTree, overpass: &Overpass, bbox: Option<&GeoRect>, step_km: f64)->Vec<String> {
    get_swath_tiles_with_margin( kdtree, overpass, bbox, step_km, step_km)
}

/// the same as [`get_swath_tiles`] but with an explicit `margin_km` by which the swath (and the optional bbox) are
/// extended. Use a generous margin (e.g. 30km) if the result is only used to probe for existing tiles, i.e. if false
/// positives are cheap but missing swath edge tiles is not acceptable
pub fn get_swath_tiles_with_margin (kdtree: &TileKdTree, overpass: &Overpass, bbox: Option<&GeoRect>, step_km: f64, margin_km: f64)->Vec<String> {
    use odin_common::{cartographic::Cartographic, cartesian3::Cartesian3};

    let mut set: HashSet<String> = HashSet::new();
    if overpass.track.len() < 2 { return Vec::new() }
    let Some(sb) = overpass.swath_bbox() else { return Vec::new() };
    let d_lat = step_km / 111.32;
    let m_lat = margin_km / 111.32;
    let m_lon = |lat0: f64, lat1: f64| m_lat / lat0.abs().max( lat1.abs()).min(89.0).to_radians().cos();
    let sb = { let ml = m_lon( sb[1], sb[3]); [sb[0]-ml, sb[1]-m_lat, sb[2]+ml, sb[3]+m_lat] };
    let b = match bbox.map( |r| r.to_wsen_degrees()) {
        Some(b) => { // extend since tiles touching the bbox count as intersecting
            let ml = m_lon( b[1], b[3]);
            [(b[0]-ml).max(sb[0]), (b[1]-m_lat).max(sb[1]), (b[2]+ml).min(sb[2]), (b[3]+m_lat).min(sb[3])]
        }
        None => sb
    };
    if b[0] >= b[2] || b[1] >= b[3] { return Vec::new() }

    let max_dist = overpass.mean_swath_width.get::<meter>() + margin_km * 1000.0; // swath edge tiles count if partially covered
    let mut lat = b[1];
    while lat <= b[3] {
        let d_lon = d_lat / lat.to_radians().cos().max(0.01);
        let mut lon = b[0];
        while lon <= b[2] {
            let p: Cartesian3 = Cartographic::from_degrees( lon, lat, 0.0).into();
            let tp = overpass.closest_track_point( &p);
            if (&p - &tp).length() <= max_dist {
                let nearest = kdtree.query( &[p.x, p.y, p.z]).nearest_one::<SquaredEuclidean<f64>>().execute();
                set.insert( tile_dec( nearest.item));
            }
            lon += d_lon;
        }
        lat += d_lat;
    }

    let mut tiles = Vec::from_iter(set);
    tiles.sort();
    tiles
}
