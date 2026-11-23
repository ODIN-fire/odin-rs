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

//! example application that runs OverpassActors for the given satellites and prints their announcements

use std::sync::Arc;
use odin_actor::prelude::*;
use odin_build::pkg_cache_dir;
use odin_common::{define_cli, geo::GeoPolygon};
use odin_orbital::{
    init_orbital_data, load_config, load_region_config, OrbitalSatelliteInfo,
    overpass_actor::{OverpassActor, OverpassStore, OverpassUpdate},
    tle_store::SpaceTrackTleStore
};

define_cli! { ARGS [about="monitor overpasses of given satellites"] =
    region: String [help="filename of region config", short, long, default_value="conus.ron"],
    sat_infos: Vec<String> [help="filenames of OrbitalSatelliteInfo configs"]
}

run_actor_system!( actor_system => {
    let cache_dir = pkg_cache_dir!();
    init_orbital_data();
    let region: Arc<GeoPolygon> = Arc::new( load_region_config( &ARGS.region)?);

    for fname in &ARGS.sat_infos {
        let sat_info: Arc<OrbitalSatelliteInfo> = Arc::new( load_config( fname)?);
        let tle_store = SpaceTrackTleStore::new( load_config("spacetrack.ron")?, sat_info.clone(), Some(cache_dir.clone()));

        spawn_actor!( actor_system, sat_info.name.clone(),
            OverpassActor::new( sat_info.clone(), region.clone(), tle_store,
                dataref_action!( => |store: &OverpassStore| {
                    println!("-- {} initialized with {} completed and {} upcoming overpasses",
                             store.sat_info.name, store.completed.len(), store.upcoming.len());
                    for o in &store.completed { println!("   completed: {o}") }
                    for o in &store.upcoming { println!("   upcoming:  {o}") }
                    Ok(())
                }),
                dataref_action!( => |update: &OverpassUpdate| {
                    println!("-- update for {}: {} completed, {} new upcoming", update.sat_id, update.completed.len(), update.upcoming.len());
                    for o in &update.completed { println!("   completed: {o}") }
                    for o in &update.upcoming { println!("   upcoming:  {o}") }
                    Ok(())
                })
            )
        )?;
    }

    Ok(())
});
