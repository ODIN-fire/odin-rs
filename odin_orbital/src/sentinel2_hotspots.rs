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

//! the [`HotspotImporter`] for Sentinel-2 MSI, which computes hotspots from L1C tiles (see [`crate::sentinel2_fire`])
//! instead of importing them from an external service. Since tiles of an overpass become available over several hours
//! (possibly out of order) the importer processes new tiles of each recent overpass on every retrieval and publishes
//! the accumulated (de-duplicated) hotspots, i.e. hotspot lists are updated until all tiles of the overpass have been
//! processed or the max poll duration is exceeded.

use std::{collections::{HashMap, HashSet, VecDeque}, sync::Arc, time::Duration};
use async_trait::async_trait;
use bit_set::BitSet;
use chrono::{DateTime, TimeDelta, Utc};
use futures::{FutureExt, StreamExt, stream};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use odin_common::{datetime::{self, deserialize_duration}, geo::GeoRect};
use crate::{set_hotspot_heights,
    CompletedOverpass, HotspotImporter, HotspotList, OrbitalSatelliteInfo,
    biome::BiomeMap,
    copernicus::{load_kdtree, TileKdTree},
    errors::{Result, OdinOrbitalError, op_failed},
    sentinel2::{EXPECTED_TILES_STEP_KM, SWATH_MARGIN_KM},
    sentinel2_fire::{dedup_fires, detect_tile_fires, fire_to_hotspot, DetectionOptions, FireHistory, FirePixel},
    sentinel2_l1c::{get_cdse_overpass_tiles, get_swath_tiles_with_margin, AwsL1cSource, L1cSource, L1cTile},
};

/// configuration of Sentinel-2 hotspot detection (`sentinel2_hotspots.ron`)
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Sentinel2HotspotConfig {
    /// optional area of interest - if not set we process the whole overpass swath
    #[serde(default)]
    pub bbox: Option<GeoRect>,

    /// delay after overpass end until we first look for tiles (L1C tiles are on AWS ~2.8h after sensing)
    #[serde(deserialize_with="deserialize_duration")]
    pub initial_delay: Duration,

    /// interval between polls for new tiles
    #[serde(deserialize_with="deserialize_duration")]
    pub poll_interval: Duration,

    /// max time after overpass end we poll for new tiles. Older overpasses are not processed
    #[serde(deserialize_with="deserialize_duration")]
    pub max_poll_duration: Duration,

    /// max number of concurrently processed tiles
    pub max_jobs: usize,

    /// use the ESA cloud mask to skip opaque cloud pixels (less download, can miss fires below smoke)
    pub use_cloud_mask: bool,

    /// download whole band files if more than this fraction of blocks is needed
    pub full_read_fraction: f64,

    /// flag persistent sources (gas flares, industrial sites, rooftops) based on the fire history
    pub persistence: bool,

    /// if set, user servers import hotspots from a delta edge server (e.g. `serve_s2_hotspots`) instead of computing
    /// them locally. The timing parameters above are then used for edge queries. Ignored by edge servers
    #[serde(default)]
    pub edge: Option<crate::edge_hotspots::EdgeHotspotConfig>,

    /// optional DEM to set terrain heights of hotspot positions (without it positions are on the ellipsoid surface,
    /// which shows as parallax between hotspot points and their ground clamped footprints if terrain is displayed)
    #[serde(default)]
    pub dem: Option<odin_dem::DemSource>,
}

/// processing state of an overpass
#[derive(Default)]
struct OverpassState {
    done: HashSet<String>,          // processed tile part ids (e.g. "S2C_11SKR_20261126_0")
    tiles: HashSet<String>,         // MGRS tile ids with at least one processed part
    n_expected: Option<usize>,      // number of tiles according to the catalog
    fires: Vec<(L1cTile,FirePixel)>,
    complete: bool,
}

pub struct Sentinel2HotspotImporter {
    config: Sentinel2HotspotConfig,
    sat_info: Arc<OrbitalSatelliteInfo>,
    client: Client,
    source: Arc<dyn L1cSource>,
    kdtree: TileKdTree,
    biomes: BiomeMap,
    history: Option<FireHistory>,
    states: HashMap<DateTime<Utc>,OverpassState>, // keyed by overpass start
}

impl Sentinel2HotspotImporter {
    pub fn new (config: Sentinel2HotspotConfig, sat_info: Arc<OrbitalSatelliteInfo>)->Result<Self> {
        let source: Arc<dyn L1cSource> = Arc::new( AwsL1cSource::new()?);
        let kdtree = load_kdtree().map_err( |e| op_failed!("failed to load Sentinel-2 tile kd-tree: {e}"))?;
        let biomes = BiomeMap::new()?;
        if let Some(dem) = &config.dem { dem.check().map_err( |e| op_failed!("invalid S2 hotspot DEM: {e}"))? } // reports config errors
        let history = if config.persistence { Some( FireHistory::new( FireHistory::default_dir())?) } else { None };
        Ok( Sentinel2HotspotImporter { config, sat_info, client: Client::new(), source, kdtree, biomes, history, states: HashMap::new() })
    }

    fn too_old (&self, cop: &CompletedOverpass<HotspotList>, now: DateTime<Utc>)->bool {
        now - cop.overpass.end > TimeDelta::from_std( self.config.max_poll_duration).unwrap_or( TimeDelta::hours(12))
    }

    /// process the new tiles of an overpass. Returns true if the hotspot list has changed
    async fn process_overpass (&mut self, cop: &mut CompletedOverpass<HotspotList>)->Result<bool> {
        let overpass = cop.overpass.clone();
        let bbox = self.config.bbox.as_ref().map( |r| r.to_wsen_degrees());
        let state = self.states.entry( overpass.start).or_default();

        let tile_ids = match get_cdse_overpass_tiles( &self.client, &overpass, bbox).await {
            Ok(ids) => { state.n_expected = Some( ids.len()); ids }
            Err(e) => {
                eprintln!("CDSE catalog query for S2 overpass {} failed ({e}), using swath prediction", overpass.start);
                get_swath_tiles_with_margin( &self.kdtree, &overpass, bbox, EXPECTED_TILES_STEP_KM, SWATH_MARGIN_KM)
            }
        };
        if state.n_expected == Some(0) { // nothing to process - report an empty (complete) list
            state.complete = true;
            if cop.data.is_none() {
                cop.data = Some( HotspotList::new( &overpass, Vec::new()).with_status( true, Some((0,Some(0)))));
                return Ok(true)
            }
            return Ok(false)
        }

        let tiles = self.source.get_tiles( &self.client, &overpass, &tile_ids).await?;
        let new_tiles: Vec<L1cTile> = tiles.into_iter().filter( |t| !state.done.contains( &t.id())).collect();
        if new_tiles.is_empty() { return Ok(false) }

        let opts = DetectionOptions { full_read_fraction: self.config.full_read_fraction, use_cloud_mask: self.config.use_cloud_mask };
        let (client, source, biomes) = (&self.client, &self.source, &self.biomes);
        let futs: Vec<_> = new_tiles.iter().map( |t| {
            let opts = &opts;
            async move { (t, detect_tile_fires( client, source, t, biomes, opts).await) }.boxed()
        }).collect();
        let results: Vec<_> = stream::iter( futs).buffer_unordered( self.config.max_jobs.max(1)).collect().await;

        let state = self.states.get_mut( &overpass.start).unwrap();
        let mut changed = false;
        for (tile, res) in results {
            match res {
                Ok(mut tf) => {
                    if let Some(h) = &self.history {
                        if let Err(e) = h.update( tile, &mut tf.fires) { eprintln!("failed to update S2 fire history: {e}") }
                    }
                    state.done.insert( tile.id());
                    state.tiles.insert( tile.tile_id.clone());
                    for f in tf.fires { state.fires.push( (tile.clone(), f)) }
                    changed = true;
                }
                Err(e) => eprintln!("S2 hotspot detection for {} failed: {e}", tile.id()) // retried on next poll
            }
        }
        if let Some(n) = state.n_expected { if state.tiles.len() >= n { state.complete = true } }

        if changed || cop.data.is_none() {
            let fires = dedup_fires( state.fires.clone());
            let hotspots = fires.iter().map( |(t,f)| fire_to_hotspot( f, t, &overpass)).collect();
            let progress = Some( (state.tiles.len(), state.n_expected));
            let mut hsl = HotspotList::new( &overpass, hotspots).with_status( state.complete, progress);
            if let Some(dem) = &self.config.dem { // after HotspotList::new since clusters are computed on the ellipsoid
                if let Err(e) = set_hotspot_heights( &mut hsl.hotspots, dem).await { eprintln!("failed to set S2 hotspot heights: {e}") }
            }
            cop.data = Some( hsl);
            return Ok(true)
        }
        Ok(false)
    }
}

#[async_trait]
impl HotspotImporter for Sentinel2HotspotImporter {
    async fn import_hotspots (&mut self, _n_days: usize, cops: &mut VecDeque<CompletedOverpass<HotspotList>>)->Result<BitSet> {
        let now = datetime::utc_now();
        let mut retrieved = BitSet::new();
        let delay = TimeDelta::from_std( self.config.initial_delay).unwrap_or( TimeDelta::hours(2));

        for (i, cop) in cops.iter_mut().enumerate() {
            if self.is_complete( cop) || now < cop.overpass.end + delay { continue }
            match self.process_overpass( cop).await {
                Ok(true) => { retrieved.insert(i); }
                Ok(false) => {}
                Err(e) => eprintln!("S2 hotspot detection for {} overpass {} failed: {e}", self.sat_info.name, cop.overpass.start)
            }
        }

        let starts: HashSet<DateTime<Utc>> = cops.iter().map( |c| c.overpass.start).collect();
        self.states.retain( |k,_| starts.contains( k)); // forget overpasses that were dropped
        Ok(retrieved)
    }

    fn last_reported (&self)->DateTime<Utc> { DateTime::<Utc>::MIN_UTC } // each overpass is processed separately

    fn get_download_schedule (&self, overpass_end: DateTime<Utc>)->DateTime<Utc> {
        overpass_end + TimeDelta::from_std( self.config.initial_delay).unwrap_or( TimeDelta::hours(2))
    }

    fn is_complete (&self, cop: &CompletedOverpass<HotspotList>)->bool {
        !cop.overpass.is_descending() // MSI only acquires during daytime
        || self.states.get( &cop.overpass.start).map( |s| s.complete).unwrap_or(false)
        || self.too_old( cop, datetime::utc_now())
    }

    fn retry_interval (&self)->TimeDelta { TimeDelta::from_std( self.config.poll_interval).unwrap_or( TimeDelta::minutes(30)) }

    fn max_retry_duration (&self)->TimeDelta {
        TimeDelta::from_std( self.config.max_poll_duration.saturating_sub( self.config.initial_delay)).unwrap_or( TimeDelta::hours(8))
    }

    fn covers_previous_overpasses (&self)->bool { false }

    /// complete cached lists are not processed again. Incomplete ones are shown until they are re-processed (we can't
    /// restore which tiles were done, i.e. this starts again from scratch if the overpass is still in our poll window)
    fn restore (&mut self, cop: &CompletedOverpass<HotspotList>)->bool {
        if let Some(hs) = &cop.data {
            if hs.complete {
                let state = self.states.entry( cop.overpass.start).or_default();
                state.complete = true;
                state.n_expected = hs.progress.and_then( |(_,n)| n);
            }
        }
        true
    }

    fn import_initially (&self)->bool { false } // processing L1C tiles can take a long time
}
