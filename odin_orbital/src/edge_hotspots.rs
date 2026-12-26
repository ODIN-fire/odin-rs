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

//! hotspot import from delta edge servers (see `odin_server::delta_edge`). Edge servers (such as `serve_s2_hotspots`)
//! publish one product per satellite (`<sat-name>-hotspots`) with one partition per overpass, each partition holding
//! the [`Hotspot`]s of this overpass as delta or snapshot chunks.
//!
//! This module contains both sides:
//! - publishing: [`partition_update`] translates [`HotspotList`]s into `PartitionUpdate`s for a `DeltaEdgeServer`
//! - importing: the [`EdgeHotspotImporter`] is a [`HotspotImporter`] for user servers that polls the edge server and
//!   matches its partitions with the locally computed overpasses (by satellite and time overlap, since overpasses can
//!   be computed from different TLEs and regions)

use std::{collections::VecDeque, sync::Arc, time::Duration};
use async_trait::async_trait;
use bit_set::BitSet;
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use odin_common::fname::FilenameBuilder;
use odin_common::{datetime, net::ApiKey};
use odin_server::delta_edge::{DeltaEdgeClient, EdgeItem, PartitionInfo, PartitionSpec, PartitionState, PartitionUpdate, Progress};
use crate::{
    CompletedOverpass, Hotspot, HotspotImporter, HotspotList, OrbitalSatelliteInfo, Overpass,
    errors::{Result, OdinOrbitalError}, op_failed,
};

/// tolerance for matching edge partitions with local overpasses
const MATCH_TOLERANCE: TimeDelta = TimeDelta::minutes(1);

/// min interval between edge server queries (regardless of server `Retry-After` hints)
const MIN_RETRY_INTERVAL: TimeDelta = TimeDelta::minutes(1);

/// the edge product name for hotspots of the given satellite
pub fn hotspot_product (sat_info: &OrbitalSatelliteInfo)->String { format!("{}-hotspots", sat_info.name) }

/// the (filename compatible) edge partition id for an overpass
pub fn partition_id (sat_id: u32, start: DateTime<Utc>)->String {
    FilenameBuilder::new().push_int( sat_id as i64).push_hmsz_dtg( &start).finish_stem() // e.g. "40697__2026-12-16-184900z"
}

/// the edge item for a hotspot. The key is the rounded ECEF position. The cluster size is not published since it
/// depends on other hotspots (clients recompute it from all hotspots of the partition)
pub fn hotspot_item (h: &Hotspot)->Result<EdgeItem> {
    let key = format!("{:.0},{:.0},{:.0}", h.pos.x, h.pos.y, h.pos.z);
    let mut v = serde_json::to_value( h).map_err( |e| op_failed!("failed to serialize hotspot: {e}"))?;
    if let Some(o) = v.as_object_mut() { o.remove( "cluster"); }
    Ok( EdgeItem { key, json: v.to_string() })
}

fn partition_spec (sat_id: u32, start: DateTime<Utc>, end: DateTime<Utc>)->PartitionSpec {
    PartitionSpec { id: partition_id( sat_id, start), start, end, meta: Some( serde_json::json!({ "satId": sat_id })) }
}

/// the partition update for a (complete or partial) hotspot list
pub fn partition_update (list: &HotspotList, next_update: Option<DateTime<Utc>>)->Result<PartitionUpdate> {
    let items = list.hotspots.iter().map( hotspot_item).collect::<Result<Vec<EdgeItem>>>()?;
    let state = if list.complete { PartitionState::Complete } else { PartitionState::Partial };
    Ok( PartitionUpdate {
        spec: partition_spec( list.sat_id, list.start, list.end),
        state,
        items: Some( items),
        progress: list.progress.map( |(done,expected)| Progress { done, expected }),
        next_update: if list.complete { None } else { next_update },
    })
}

/// the partition update for a completed overpass that has no hotspot data yet
pub fn pending_partition_update (overpass: &Overpass, next_update: Option<DateTime<Utc>>)->PartitionUpdate {
    PartitionUpdate {
        spec: partition_spec( overpass.sat_id, overpass.start, overpass.end),
        state: PartitionState::Pending, items: None, progress: None, next_update
    }
}

/// config for importing hotspots from a delta edge server
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct EdgeHotspotConfig {
    /// base url of the edge server including its name, e.g. "http://edge.local:9010/s2_hotspots"
    pub url: String,

    /// product name (default is `<sat-name>-hotspots`)
    #[serde(default)]
    pub product: Option<String>,

    /// access key if the edge server is protected (`access` in its ServerConfig)
    #[serde(default)]
    pub api_key: Option<ApiKey>,

    /// only descending (daytime) overpasses have data (e.g. Sentinel-2 MSI). Other overpasses are complete without data
    #[serde(default)]
    pub descending_only: bool,
}

/// the edge data we have for a partition
struct EdgePartition {
    info: PartitionInfo,
    hotspots: Vec<Hotspot>,
    changed: bool, // since last import
}

/// [`HotspotImporter`] that gets its hotspots from a delta edge server
pub struct EdgeHotspotImporter {
    sat_info: Arc<OrbitalSatelliteInfo>,
    config: EdgeHotspotConfig,
    client: DeltaEdgeClient,
    initial_delay: TimeDelta,  // after overpass end until we first query
    poll_interval: TimeDelta,  // default retry interval if the server has no estimate
    max_poll_duration: TimeDelta, // after overpass end - after this we consider overpasses complete
    partitions: Vec<EdgePartition>,
    retry_after: Option<Duration>, // last server hint
}

impl EdgeHotspotImporter {
    pub fn new (config: EdgeHotspotConfig, sat_info: Arc<OrbitalSatelliteInfo>,
                initial_delay: Duration, poll_interval: Duration, max_poll_duration: Duration)->Self {
        let product = config.product.clone().unwrap_or_else( || hotspot_product( &sat_info));
        let client = DeltaEdgeClient::new( reqwest::Client::new(), &config.url, &product).with_api_key( config.api_key.clone());
        let td = |d: Duration, def: TimeDelta| TimeDelta::from_std( d).unwrap_or( def);

        EdgeHotspotImporter {
            sat_info, config, client,
            initial_delay: td( initial_delay, TimeDelta::hours(2)),
            poll_interval: td( poll_interval, TimeDelta::minutes(30)),
            max_poll_duration: td( max_poll_duration, TimeDelta::hours(10)),
            partitions: Vec::new(),
            retry_after: None,
        }
    }

    fn matches (&self, p: &PartitionInfo, op: &Overpass)->bool {
        let sat_ok = p.meta.as_ref().and_then( |m| m.get("satId")).and_then( |v| v.as_u64()).map( |id| id == op.sat_id as u64).unwrap_or(true);
        sat_ok && p.start <= op.end + MATCH_TOLERANCE && p.end >= op.start - MATCH_TOLERANCE
    }

    fn find_partition (&self, op: &Overpass)->Option<usize> {
        self.partitions.iter().position( |p| self.matches( &p.info, op))
    }

    fn update_partitions (&mut self, updates: Vec<odin_server::delta_edge::EdgePartitionData<Hotspot>>) {
        for upd in updates {
            match self.partitions.iter_mut().find( |p| p.info.id == upd.info.id) {
                Some(p) => {
                    if upd.replace { p.hotspots = upd.items } else { p.hotspots.extend( upd.items) }
                    p.info = upd.info;
                    p.changed = true;
                }
                None => self.partitions.push( EdgePartition { info: upd.info, hotspots: upd.items, changed: true })
            }
        }
    }
}

#[async_trait]
impl HotspotImporter for EdgeHotspotImporter {
    async fn import_hotspots (&mut self, _n_days: usize, cops: &mut VecDeque<CompletedOverpass<HotspotList>>)->Result<BitSet> {
        let mut retrieved = BitSet::new();
        let Some(from) = cops.front().map( |c| c.overpass.start - MATCH_TOLERANCE) else { return Ok(retrieved) };

        let res = self.client.poll::<Hotspot>( Some(from), None).await
            .map_err( |e| op_failed!("{} edge hotspot query failed: {e}", self.sat_info.name))?;
        self.retry_after = res.retry_after;
        if res.reset { self.partitions.clear() }
        self.update_partitions( res.partitions);

        for (i,cop) in cops.iter_mut().enumerate() {
            if let Some(idx) = self.find_partition( &cop.overpass) {
                let p = &self.partitions[idx];
                if p.info.state != PartitionState::Pending && (p.changed || cop.data.is_none()) {
                    let complete = p.info.state.is_final();
                    let progress = p.info.progress.as_ref().map( |pr| (pr.done, pr.expected));
                    cop.data = Some( HotspotList::new( &cop.overpass, p.hotspots.clone()).with_status( complete, progress));
                    retrieved.insert( i);
                }
            }
        }

        for p in self.partitions.iter_mut() { p.changed = false }
        self.partitions.retain( |p| p.info.end >= from); // older ones are not in our completed overpasses anymore
        Ok(retrieved)
    }

    fn last_reported (&self)->DateTime<Utc> { DateTime::<Utc>::MIN_UTC } // each overpass is checked separately

    fn get_download_schedule (&self, overpass_end: DateTime<Utc>)->DateTime<Utc> {
        overpass_end + self.initial_delay
    }

    fn is_complete (&self, cop: &CompletedOverpass<HotspotList>)->bool {
        if self.config.descending_only && !cop.overpass.is_descending() { return true }
        if datetime::utc_now() - cop.overpass.end > self.max_poll_duration { return true } // edge server gave up
        match self.find_partition( &cop.overpass) {
            Some(idx) => self.partitions[idx].info.state.is_final() && cop.data.is_some(),
            None => false
        }
    }

    fn retry_interval (&self)->TimeDelta {
        match self.retry_after {
            Some(d) => TimeDelta::from_std( d).unwrap_or( self.poll_interval).clamp( MIN_RETRY_INTERVAL, self.poll_interval),
            None => self.poll_interval
        }
    }

    fn max_retry_duration (&self)->TimeDelta { self.max_poll_duration - self.initial_delay }

    fn covers_previous_overpasses (&self)->bool { false }
}
