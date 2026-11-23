/*
 * Copyright © 2025, United States Government, as represented by the Administrator of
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

#![allow(unused)]

/// example application to run a single OrbitalHotspotActor (fed by an OverpassActor for the same satellite)

use std::sync::Arc;
use odin_actor::prelude::*;
use odin_orbital::{
    hotspot_actor::{OrbitalHotspotActor, OrbitalHotspotActorMsg, HotspotActorData, SetOverpasses, AddOverpasses},
    overpass_actor::{OverpassActor, OverpassStore, OverpassUpdate},
    firms::ViirsHotspotImporter, tle_store::SpaceTrackTleStore, *
};
use odin_build::pkg_cache_dir;
use odin_common::{define_cli, datetime::secs, geo::GeoPolygon};

define_cli! { ARGS [about="monitor overpasses and hotspots for given satellite"] =
    region: String [help="filename of region", short, long, default_value="conus.ron"],
    sat_info: String [help="filename of OrbitalSatelliteInfo config"]
}

run_actor_system!( actor_system => {
    let cache_dir = pkg_cache_dir!();
    init_orbital_data();
    let sat_info: Arc<OrbitalSatelliteInfo> =  Arc::new( load_config( &ARGS.sat_info)?);
    let region: Arc<GeoPolygon> = Arc::new( load_region_config( &ARGS.region)?);

    let hhotspots = spawn_actor!( actor_system, "hotspots",
        OrbitalHotspotActor::new(
            sat_info.clone(),
            ViirsHotspotImporter::new( load_config("firms.ron")?, sat_info.clone(), cache_dir.clone()),
            dataref_action!( => |data: &HotspotActorData| {
                println!("-- hotspot actor initialized with {} completed overpasses", data.completed.len());
                for co in &data.completed {
                    println!("   {}: {} hotspots", co.overpass, co.data.as_ref().map( |h| h.hotspots.len()).unwrap_or(0));
                }
                Ok(())
            }),
            data_action!( => |hs: Vec<&HotspotList>| {
                println!("-- got {} new hotspot lists starting at {:?}", hs.len(), hs.first().map(|h| h.start));
                Ok(())
            })
        )
    )?;

    let _hoverpasses = spawn_actor!( actor_system, "overpasses",
        OverpassActor::new(
            sat_info.clone(),
            region,
            SpaceTrackTleStore::new( load_config("spacetrack.ron")?, sat_info.clone(), Some(cache_dir.clone())),
            dataref_action!( let hhotspots: ActorHandle<OrbitalHotspotActorMsg> = hhotspots.clone() => |store: &OverpassStore| {
                println!("-- {} completed and {} upcoming overpasses", store.completed.len(), store.upcoming.len());
                let msg = SetOverpasses { completed: store.completed.iter().cloned().collect(), upcoming: store.upcoming.iter().cloned().collect() };
                Ok( hhotspots.retry_send_msg( 3, secs(10), msg)? )
            }),
            dataref_action!( let hhotspots: ActorHandle<OrbitalHotspotActorMsg> = hhotspots.clone() => |update: &OverpassUpdate| {
                for o in &update.completed { println!("-- completed: {o}") }
                for o in &update.upcoming { println!("-- upcoming:  {o}") }
                let msg = AddOverpasses { completed: update.completed.clone(), upcoming: update.upcoming.clone() };
                Ok( hhotspots.retry_send_msg( 3, secs(10), msg)? )
            })
        )
    )?;

    Ok(())
});
