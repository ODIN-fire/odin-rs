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

//! actors of a Sentinel-2 hotspot delta edge server: for each satellite an [`OverpassActor`] and an
//! [`OrbitalHotspotActor`] with a [`Sentinel2HotspotImporter`] (the same ones user servers use for local detection),
//! publishing to a `DeltaEdgeServer` instead of a `SpaServer`:
//!
//! - completed (descending) overpasses without data are published as `pending` partitions
//! - (partial or complete) hotspot lists are published as partition updates (the `DeltaEdgeStore` computes deltas)
//! - the estimated availability of the next overpass is published as `next_partition`

use std::{collections::VecDeque, sync::{Arc, Mutex}};
use chrono::{DateTime, TimeDelta, Utc};
use odin_actor::prelude::*;
use odin_build::pkg_cache_dir;
use odin_common::{datetime::{self, secs}, geo::GeoPolygon};
use odin_server::delta_edge::{DeltaEdgeServerMsg, SetNextPartition, UpdatePartition};
use crate::{
    HotspotList, OrbitalSatelliteInfo, Overpass, load_config,
    edge_hotspots::{hotspot_product, partition_update, pending_partition_update},
    errors::{Result, OdinOrbitalError}, op_failed,
    hotspot_actor::{AddOverpasses, HotspotActorData, OrbitalHotspotActor, OrbitalHotspotActorMsg, SetOverpasses},
    overpass_actor::{OverpassActor, OverpassStore, OverpassUpdate},
    sentinel2_hotspots::{Sentinel2HotspotConfig, Sentinel2HotspotImporter},
    tle_store::SpaceTrackTleStore,
};

/// timing parameters for publishing estimates
#[derive(Debug,Clone,Copy)]
struct EdgeTiming {
    initial_delay: TimeDelta,
    poll_interval: TimeDelta,
    max_poll_duration: TimeDelta,
}

impl EdgeTiming {
    fn new (config: &Sentinel2HotspotConfig)->Self {
        let td = |d: std::time::Duration, def: TimeDelta| TimeDelta::from_std( d).unwrap_or( def);
        EdgeTiming {
            initial_delay: td( config.initial_delay, TimeDelta::hours(2)),
            poll_interval: td( config.poll_interval, TimeDelta::minutes(30)),
            max_poll_duration: td( config.max_poll_duration, TimeDelta::hours(10)),
        }
    }

    /// estimated time of the next update of a partition that is not complete yet
    fn next_update (&self, overpass_end: DateTime<Utc>, now: DateTime<Utc>)->DateTime<Utc> {
        let first = overpass_end + self.initial_delay;
        if first > now { first } else { now + self.poll_interval }
    }

    fn is_processed (&self, overpass: &Overpass, now: DateTime<Utc>)->bool {
        overpass.is_descending() && now - overpass.end < self.max_poll_duration
    }
}

fn next_partition (upcoming: &VecDeque<Arc<Overpass>>, timing: &EdgeTiming)->Option<DateTime<Utc>> {
    upcoming.iter().filter( |o| o.is_descending()).map( |o| o.end + timing.initial_delay).min()
}

/// spawn the overpass and hotspot actors for the given Sentinel-2 satellite configs. Returns the product names
/// (one per satellite) the `DeltaEdgeStore` has to be opened with
pub fn spawn_s2_edge_actors (actor_system: &mut ActorSystem, hedge: ActorHandle<DeltaEdgeServerMsg>, region: GeoPolygon,
                             config: Sentinel2HotspotConfig, sat_infos: &Vec<&str>)->Result<Vec<String>>
{
    let cache_dir = pkg_cache_dir!();
    let region = Arc::new( region);
    let timing = EdgeTiming::new( &config);
    let sat_infos = OrbitalSatelliteInfo::from_filenames( sat_infos)?;
    let mut products = Vec::with_capacity( sat_infos.len());

    for sat_info in sat_infos {
        if sat_info.instrument != "MSI" {
            return Err( op_failed!("{} is not a Sentinel-2 MSI satellite (instrument: {})", sat_info.name, sat_info.instrument))
        }
        let name = sat_info.name.clone();
        let product = Arc::new( hotspot_product( &sat_info));
        products.push( product.to_string());

        //--- the hotspot actor
        let importer = Sentinel2HotspotImporter::new( config.clone(), sat_info.clone())?;

        let init_action = dataref_action!(
            let hedge: ActorHandle<DeltaEdgeServerMsg> = hedge.clone(),
            let product: Arc<String> = product.clone(),
            let timing: EdgeTiming = timing =>
            |data: &HotspotActorData| {
                let now = datetime::utc_now();
                for co in &data.completed {
                    let update = match &co.data {
                        Some(list) => partition_update( list, Some( timing.next_update( co.overpass.end, now)))?,
                        None if timing.is_processed( &co.overpass, now) => pending_partition_update( &co.overpass, Some( timing.next_update( co.overpass.end, now))),
                        None => continue
                    };
                    hedge.retry_send_msg( 3, secs(10), UpdatePartition { product: product.to_string(), update })?;
                }
                Ok(())
            }
        );

        let hotspot_action = data_action!(
            let hedge: ActorHandle<DeltaEdgeServerMsg> = hedge.clone(),
            let product: Arc<String> = product.clone(),
            let timing: EdgeTiming = timing =>
            |lists: Vec<&HotspotList>| {
                let now = datetime::utc_now();
                for list in lists {
                    let update = partition_update( list, Some( timing.next_update( list.end, now)))?;
                    info!("publishing {} {} hotspots of overpass {} (complete: {})", list.hotspots.len(), product, list.start, list.complete);
                    hedge.retry_send_msg( 3, secs(10), UpdatePartition { product: product.to_string(), update })?;
                }
                Ok(())
            }
        );

        let hotspot_id = format!("{name}-hotspots");
        let hhotspot = spawn_actor!( actor_system, &hotspot_id, OrbitalHotspotActor::new( sat_info.clone(), importer, init_action, hotspot_action))?;

        //--- the overpass actor. We mirror its upcoming overpasses to estimate the next partition
        let upcoming: Arc<Mutex<VecDeque<Arc<Overpass>>>> = Arc::new( Mutex::new( VecDeque::new()));

        let init_action = dataref_action!(
            let hedge: ActorHandle<DeltaEdgeServerMsg> = hedge.clone(),
            let hhotspot: ActorHandle<OrbitalHotspotActorMsg> = hhotspot.clone(),
            let product: Arc<String> = product.clone(),
            let upcoming: Arc<Mutex<VecDeque<Arc<Overpass>>>> = upcoming.clone(),
            let timing: EdgeTiming = timing =>
            |store: &OverpassStore| {
                let msg = SetOverpasses { completed: store.completed.iter().cloned().collect(), upcoming: store.upcoming.iter().cloned().collect() };
                hhotspot.retry_send_msg( 3, secs(10), msg)?;

                let date = {
                    let mut up = upcoming.lock().unwrap();
                    *up = store.upcoming.clone();
                    next_partition( &up, &timing)
                };
                Ok( hedge.retry_send_msg( 3, secs(10), SetNextPartition { product: product.to_string(), date })? )
            }
        );

        let update_action = dataref_action!(
            let hedge: ActorHandle<DeltaEdgeServerMsg> = hedge.clone(),
            let hhotspot: ActorHandle<OrbitalHotspotActorMsg> = hhotspot.clone(),
            let product: Arc<String> = product.clone(),
            let upcoming: Arc<Mutex<VecDeque<Arc<Overpass>>>> = upcoming.clone(),
            let timing: EdgeTiming = timing =>
            |update: &OverpassUpdate| {
                let msg = AddOverpasses { completed: update.completed.clone(), upcoming: update.upcoming.clone() };
                hhotspot.retry_send_msg( 3, secs(10), msg)?;

                let now = datetime::utc_now();
                for o in &update.completed {
                    if timing.is_processed( o, now) {
                        let update = pending_partition_update( o, Some( timing.next_update( o.end, now)));
                        hedge.retry_send_msg( 3, secs(10), UpdatePartition { product: product.to_string(), update })?;
                    }
                }

                let date = {
                    let mut up = upcoming.lock().unwrap();
                    up.retain( |u| !update.completed.iter().any( |c| c.start == u.start));
                    for o in &update.upcoming { if !up.iter().any( |u| u.start == o.start) { up.push_back( o.clone()) } }
                    next_partition( &up, &timing)
                };
                Ok( hedge.retry_send_msg( 3, secs(10), SetNextPartition { product: product.to_string(), date })? )
            }
        );

        let tle_store = SpaceTrackTleStore::new( load_config("spacetrack.ron")?, sat_info.clone(), Some( cache_dir.clone()));
        spawn_actor!( actor_system, &format!("{name}-overpass"),
            OverpassActor::new( sat_info.clone(), region.clone(), tle_store, init_action, update_action)
        )?;
    }

    Ok(products)
}
