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

//! the [`OrbitalHotspotActor`] imports hotspots for the completed overpasses of a single satellite. It does not compute
//! overpasses itself - it is a downstream actor of the [`OverpassActor`] for the same satellite, which sends it the
//! initial overpasses ([`SetOverpasses`]) and subsequent changes ([`AddOverpasses`]).
//!
//! [`spawn_orbital_actors`] creates and connects the [`OverpassActor`]s and data product actors for a list of
//! satellites, and [`OrbitalActors::add_services`] adds the respective micro services to a `SpaServiceList`

use std::{any::Any, collections::VecDeque, sync::Arc, time::Duration, path::{Path,PathBuf}};
use bit_set::BitSet;
use chrono::{DateTime, Local, TimeDelta, Utc};

use odin_build::pkg_cache_dir;
use odin_actor::prelude::*;
use odin_server::prelude::*;
use odin_job::{JobHandle, JobScheduler};
use odin_gdal::wms_srv::WmsService;
use odin_common::{
    datetime::{self, secs},
    geo::GeoPolygon,
    json_writer::{JsonWritable, JsonWriter}
};
use crate::{
    errors::{OdinOrbitalError, Result, op_failed},
    firms::{OliHotspotImporter, ViirsHotspotImporter, FirmsConfig},
    hotspot_service::{HotspotSat, OrbitalHotspotService},
    overpass_actor::{OverpassActor, OverpassActorMsg, OverpassStore, OverpassUpdate},
    overpass_service::{OverpassSat, OrbitalOverpassService},
    mosaic_actor::{MosaicOverpasses, MosaicSource, MosaicSourceKind, MosaicStore, MosaicUpdate, OrbitalMosaicActor, OrbitalMosaicActorMsg, OrbitalMosaicConfig},
    mosaic_service::{OrbitalMosaic, OrbitalMosaicService},
    snapshot::{SnapshotConfig, SnapshotSource},
    sentinel2_snapshot::Sentinel2SnapshotSource,
    mosaic_snapshot::MosaicSnapshotSource,
    snapshot_service::{OrbitalSnapshotService, OrbitalSnapshots},
    sentinel2::Sentinel2L1cMosaicSource,
    sentinel3_olci::Sentinel3OlciMosaicSource,
    jpss_viirs::JpssViirsMosaicSource,
    sentinel2_hotspots::{Sentinel2HotspotConfig, Sentinel2HotspotImporter},
    edge_hotspots::EdgeHotspotImporter,
    cdse::{CdseClient, CdseConfig},
    sentinel3_hotspots::{Sentinel3HotspotConfig, Sentinel3HotspotImporter},
    load_config, save_retrieved_hotspots_to, tle_store::SpaceTrackTleStore,
    CompletedOverpass, HotspotImporter, HotspotList, OrbitalSatelliteInfo, Overpass
};

// retry interval and max retry duration are defined by the HotspotImporter (default 10min/60min)

/// we don't retry if the next overpass ends within this time (its retrieval will also cover the last one)
const NEXT_OVERPASS_THRESHOLD: TimeDelta = TimeDelta::minutes(30);

/// the snapshot data of an OrbitalHotspotActor
pub struct HotspotActorData {
    pub completed: VecDeque<CompletedOverpass<HotspotList>>,
}

impl HotspotActorData {
    pub fn serialize_collapsed_hotspots (&self)->String {
        let mut w = JsonWriter::with_capacity( self.completed.len() * 128);
        w.write_array(|w|{
            for co in &self.completed {
                if let Some(hotspots) = &co.data {
                    hotspots.write_collapsed_json_to(w);
                }
            }
        });
        w.to_string()
    }
}

/// actor that imports hotspot data for the completed overpasses of a single satellite
pub struct OrbitalHotspotActor <I,A,H>
    where
        I: HotspotImporter + Send,
        A: DataRefAction<HotspotActorData>,
        H: for <'a> DataAction<Vec<&'a HotspotList>>
{
    sat_info: Arc<OrbitalSatelliteInfo>,
    importer: Option<I>, // None while a retrieval task owns it (see [`RetrievalDone`])
    scheduler: JobScheduler,
    retrieval_job: Option<JobHandle>,

    data: HotspotActorData,
    upcoming: VecDeque<Arc<Overpass>>, // mirror of the OverpassActor upcoming list (needed for retry decisions)
    last_retrieval: Option<DateTime<Utc>>,
    initialized: bool,
    cache_dir: PathBuf,

    //--- our connectors
    init_action: A, // to announce once we have data
    hotspot_action: H, // to be executed when we have new hotspots for completed overpasses
}

impl <I,A,H> OrbitalHotspotActor <I,A,H>
    where
        I: HotspotImporter + Send + 'static,
        A: DataRefAction<HotspotActorData>,
        H: for <'a> DataAction<Vec<&'a HotspotList>>
{
    pub fn new (sat_info: Arc<OrbitalSatelliteInfo>, importer: I, init_action: A, hotspot_action: H)->Self {
        let data = HotspotActorData { completed: VecDeque::with_capacity( sat_info.max_completed) };
        Self {
            sat_info, importer: Some(importer), scheduler: JobScheduler::new(), retrieval_job: None,
            data, upcoming: VecDeque::new(), last_retrieval: None, initialized: false, cache_dir: pkg_cache_dir!(),
            init_action, hotspot_action
        }
    }

    fn name (&self)->&str { &self.sat_info.name }

    fn push_completed (&mut self, co: CompletedOverpass<HotspotList>) {
        self.data.completed.push_back( co);
        while self.data.completed.len() > self.sat_info.max_completed.max(1) { self.data.completed.pop_front(); }
    }

    /// (re-)initialize from an OverpassActor snapshot. Hotspot data of overpasses we already have is preserved
    async fn set_overpasses (&mut self, msg: SetOverpasses, hself: ActorHandle<OrbitalHotspotActorMsg>)->Result<()> {
        let mut old: VecDeque<CompletedOverpass<HotspotList>> = std::mem::take( &mut self.data.completed);
        for o in msg.completed {
            let data = old.iter_mut().find( |co| co.overpass.start == o.start).and_then( |co| co.data.take());
            self.push_completed( CompletedOverpass { overpass: o, data });
        }
        self.upcoming = msg.upcoming.into();

        if !self.initialized {
            self.restore_cached_hotspots();

            // importers that don't import initially process overpasses in scheduled (background) retrievals
            if let Some(importer) = self.importer.as_mut().filter( |imp| imp.import_initially()) {
                if !self.data.completed.is_empty() {
                    let retrieved = importer.import_hotspots( self.sat_info.back_days, &mut self.data.completed).await?;
                    info!("{} got {} initial hotspot lists", self.name(), retrieved.count());
                    save_retrieved_hotspots_to( &self.cache_dir, &retrieved, &self.data.completed)?;
                    self.last_retrieval = Some( datetime::utc_now());
                }
            }
            self.initialized = true;
            self.init_action.execute( &self.data).await;
        }

        self.schedule_next_retrieval( hself);
        Ok(())
    }

    /// set hotspot lists of completed overpasses without data from our cache dir (if the importer accepts them)
    fn restore_cached_hotspots (&mut self) {
        let Some(importer) = self.importer.as_mut() else { return };
        let mut n_restored = 0;
        for cop in self.data.completed.iter_mut().filter( |cop| cop.data.is_none()) {
            match HotspotList::load_from( &self.cache_dir, &cop.overpass) {
                Ok(Some(hs)) => {
                    cop.data = Some(hs);
                    if importer.restore( cop) { n_restored += 1 } else { cop.data = None }
                }
                Ok(None) => {}
                Err(e) => eprintln!("ignoring cached {} hotspots: {e}", self.sat_info.name)
            }
        }
        if n_restored > 0 { println!("{} restored {n_restored} cached hotspot lists", self.sat_info.name) }
    }

    /// process an OverpassActor update
    fn add_overpasses (&mut self, msg: AddOverpasses, hself: ActorHandle<OrbitalHotspotActorMsg>) {
        for o in msg.completed {
            self.upcoming.retain( |u| u.start != o.start);
            if !self.data.completed.iter().any( |co| co.overpass.start == o.start) {
                self.push_completed( CompletedOverpass::new( o));
            }
        }
        for o in msg.upcoming {
            if !self.upcoming.iter().any( |u| u.start == o.start) { self.upcoming.push_back( o) }
        }

        if self.initialized { self.schedule_next_retrieval( hself) }
    }

    /// when should we try to retrieve hotspots for the last completed overpass (if at all)
    fn get_next_schedule (&self, importer: &I, now: DateTime<Utc>)->Option<DateTime<Utc>> {
        if importer.covers_previous_overpasses() {
            self.get_next_overpass_schedule( importer, self.data.completed.back()?, now)
        } else { // each overpass is retrieved separately - check all that are not complete yet
            self.data.completed.iter().filter_map( |co| self.get_next_overpass_schedule( importer, co, now)).min()
        }
    }

    /// when should we try to retrieve hotspots for the given completed overpass (if at all)
    fn get_next_overpass_schedule (&self, importer: &I, cop: &CompletedOverpass<HotspotList>, now: DateTime<Utc>)->Option<DateTime<Utc>> {
        if importer.is_complete( cop) { return None } // we already have (all) data for this overpass
        if importer.last_reported() >= cop.overpass.end { return None } // we got newer data but none for this overpass

        let t_first = importer.get_download_schedule( cop.overpass.end);
        if now < t_first { return Some(t_first) } // first download not yet due
        if self.last_retrieval.map( |t| t < t_first).unwrap_or(true) { return Some(now) } // first download overdue

        // retries
        if now - t_first > importer.max_retry_duration() { return None } // give up
        if importer.covers_previous_overpasses() {
            if let Some(next) = self.upcoming.front() {
                if next.end - now < NEXT_OVERPASS_THRESHOLD { return None } // the next retrieval will cover it
            }
        }
        Some( now + importer.retry_interval())
    }

    fn schedule_next_retrieval (&mut self, hself: ActorHandle<OrbitalHotspotActorMsg>) {
        if let Some(jh) = self.retrieval_job.take() { self.scheduler.abort_job( jh); }
        let Some(importer) = self.importer.as_ref() else { return }; // retrieval running - re-scheduled when done

        if let Some(t) = self.get_next_schedule( importer, datetime::utc_now()) {
            info!("{} scheduled next hotspot retrieval at local {}", self.name(), DateTime::<Local>::from(t));
            match self.scheduler.schedule_at( &t, move |_ctx| {
                hself.retry_send_msg( 3, Duration::from_secs(10), RetrieveData{}); // retry if queue is full
            }) {
                Ok(jh) => self.retrieval_job = Some(jh),
                Err(e) => error!("{} failed to schedule hotspot retrieval: {e}", self.sat_info.name)
            }
        }
    }

    /// start a retrieval for incomplete overpasses. Since retrievals can take a long time (e.g. processing Sentinel-2
    /// tiles) they run in a separate task that owns the importer and a copy of our completed overpasses, so that we can
    /// still respond to snapshot requests. The task reports back with a [`RetrievalDone`] message
    fn retrieve_data (&mut self, hself: ActorHandle<OrbitalHotspotActorMsg>)->Result<()> {
        self.retrieval_job = None;
        let Some(importer) = self.importer.as_ref() else { return Ok(()) }; // already retrieving

        let incomplete = if importer.covers_previous_overpasses() {
            self.data.completed.back().map( |co| !importer.is_complete( co)).unwrap_or(false)
        } else {
            self.data.completed.iter().any( |co| !importer.is_complete( co))
        };
        if !incomplete {
            self.schedule_next_retrieval( hself);
            return Ok(())
        }

        self.last_retrieval = Some( datetime::utc_now());
        let mut importer = self.importer.take().unwrap();
        let mut completed = self.data.completed.clone();
        let task_name = format!("{}-hotspot-retrieval", self.name());

        let res = spawn( &task_name, async move {
            let res = importer.import_hotspots( 1, &mut completed).await.map_err( |e| e.to_string());
            let result: Box<dyn Any + Send> = Box::new( RetrievalResult { importer, completed, res });
            if let Err(e) = hself.send_msg( RetrievalDone(result)).await { error!("failed to report hotspot retrieval: {e}") }
        });
        if let Err(e) = res { // the importer is gone, we can't retrieve anymore
            eprintln!("ERROR: failed to spawn {task_name} task, no further {} hotspot retrievals: {e}", self.name());
            return Err( e.into())
        }
        Ok(())
    }

    /// merge the hotspot lists of a finished retrieval task, save and broadcast them and schedule the next retrieval
    async fn retrieval_done (&mut self, msg: RetrievalDone, hself: ActorHandle<OrbitalHotspotActorMsg>)->Result<()> {
        let result = msg.0.downcast::<RetrievalResult<I>>().map_err( |_| op_failed!("unexpected retrieval result type"))?;
        let RetrievalResult { importer, completed, res } = *result;
        self.importer = Some(importer);

        match res {
            Ok(retrieved) => {
                // our completed overpasses might have changed while the task was running - match by overpass start
                let mut merged = BitSet::new();
                for (i, cop) in completed.into_iter().enumerate() {
                    if !retrieved.contains(i) { continue }
                    if let Some(j) = self.data.completed.iter().position( |co| co.overpass.start == cop.overpass.start) {
                        self.data.completed[j].data = cop.data;
                        merged.insert(j);
                    }
                }
                info!("{} retrieved {} hotspot lists", self.name(), merged.count());
                save_retrieved_hotspots_to( &self.cache_dir, &merged, &self.data.completed)?;

                let hotspots: Vec<&HotspotList> = merged.iter().filter_map( |i| self.data.completed[i].data.as_ref()).collect();
                if !hotspots.is_empty() {
                    self.hotspot_action.execute( hotspots).await;
                }
            }
            Err(e) => { error!("failed to retrieve hotspots for {}: {e}", self.name()) }
        }

        self.schedule_next_retrieval( hself);
        Ok(())
    }

    async fn exec_snapshot (&mut self, action: DynDataRefAction<HotspotActorData>) {
        action.execute( &self.data).await;
    }

    fn terminate (&mut self) {
        self.scheduler.abort();
    }
}

/// message from the OverpassActor with its current completed and upcoming overpasses (initial or after re-init)
#[derive(Debug,Clone)] pub struct SetOverpasses { pub completed: Vec<Arc<Overpass>>, pub upcoming: Vec<Arc<Overpass>> }

/// message from the OverpassActor with newly completed and newly computed upcoming overpasses
#[derive(Debug,Clone)] pub struct AddOverpasses { pub completed: Vec<Arc<Overpass>>, pub upcoming: Vec<Arc<Overpass>> }

/// internal message that triggers retrieval of new hotspots for completed overpasses
#[derive(Debug,Clone)] pub struct RetrieveData{}

/// external message to request current hotspots
#[derive(Debug)] pub struct ExecSnapshotAction(pub DynDataRefAction<HotspotActorData>);

/// internal message from a retrieval task that returns the importer and the retrieved hotspots. The payload is a
/// type erased `RetrievalResult` since actor message sets can't be generic over the importer type
pub struct RetrievalDone(Box<dyn Any + Send>);
impl std::fmt::Debug for RetrievalDone {
    fn fmt (&self, f: &mut std::fmt::Formatter<'_>)->std::fmt::Result { write!( f, "RetrievalDone") }
}

struct RetrievalResult<I> {
    importer: I,
    completed: VecDeque<CompletedOverpass<HotspotList>>, // the task copy, `res` indices refer to this
    res: std::result::Result<BitSet,String>,
}

define_actor_msg_set! { pub OrbitalHotspotActorMsg = SetOverpasses | AddOverpasses | RetrieveData | RetrievalDone | ExecSnapshotAction }

impl_actor! { match msg for Actor<OrbitalHotspotActor<I,A,H>, OrbitalHotspotActorMsg>
    where
        I: HotspotImporter + Send + 'static,
        A: DataRefAction<HotspotActorData>,
        H: for <'a> DataAction<Vec<&'a HotspotList>>
    as

    _Start_ => cont! {
        if let Err(e) = self.scheduler.run() { error!("{} failed to start scheduler: {e}", self.name()) }
    }

    SetOverpasses => cont! {
        let hself = self.hself.clone();
        if let Err(e) = self.set_overpasses( msg, hself).await { error!("{} setting overpasses failed: {e}", self.name()) }
    }

    AddOverpasses => cont! {
        let hself = self.hself.clone();
        self.add_overpasses( msg, hself);
    }

    ExecSnapshotAction => cont! {
       self.exec_snapshot( msg.0).await;
    }

    RetrieveData => cont! {
        let hself = self.hself.clone();
        if let Err(e) = self.retrieve_data( hself) { error!("{} hotspot retrieval failed: {e}", self.name()) }
    }

    RetrievalDone => cont! {
        let hself = self.hself.clone();
        if let Err(e) = self.retrieval_done( msg, hself).await { error!("{} hotspot retrieval failed: {e}", self.name()) }
    }

    _Terminate_ => stop! {
        self.terminate();
    }
}

/* #region spawning and wiring ********************************************************************************/

/// the actors for a list of orbital satellites, as returned by [`spawn_orbital_actors`]
pub struct OrbitalActors {
    pub overpass_sats: Vec<OverpassSat>,
    pub hotspot_sats: Vec<HotspotSat>,
    pub mosaics: Vec<OrbitalMosaic>,
    pub snapshots: Option<(Arc<OrbitalSnapshots>, ActorHandle<SpaServerMsg>)>,
}

impl OrbitalActors {
    /// add the micro services for our actors (the overpass service has to come first since it also provides the
    /// JS module and the satellite list)
    pub fn add_services (self, svc_list: SpaServiceList)->SpaServiceList {
        let OrbitalActors { overpass_sats, hotspot_sats, mosaics, snapshots } = self;
        let svc_list = svc_list
            .add( build_service!( => OrbitalOverpassService::new( overpass_sats)))
            .add( build_service!( => OrbitalHotspotService::new( hotspot_sats)));
        let svc_list = if mosaics.is_empty() { svc_list } else { svc_list.add( build_service!( => OrbitalMosaicService::new( mosaics))) };
        match snapshots {
            Some((snapshots, hserver)) => svc_list.add( build_service!( => OrbitalSnapshotService::new( snapshots, hserver))),
            None => svc_list
        }
    }
}

/// create (and connect) the [`OverpassActor`]s and data product actors for the given satellite configs. Hotspot
/// actors are only created for satellites with instruments we have hotspot importers for. For each of the
/// `mosaic_configs` (e.g. Sentinel-2 and Sentinel-3 OLCI) we also create a [`OrbitalMosaicActor`] for all satellites
/// of its [`MosaicSourceKind`] (all mosaic actors share a single WMS)
pub fn spawn_orbital_actors (actor_system: &mut ActorSystem, hserver: ActorHandle<SpaServerMsg>,
                             region: GeoPolygon, firms_config: FirmsConfig, mosaic_configs: Vec<OrbitalMosaicConfig>,
                             sat_infos: &Vec<&str>) -> Result<OrbitalActors>
{
    let cache_dir = pkg_cache_dir!();
    let region = Arc::new(region);
    let sat_infos = OrbitalSatelliteInfo::from_filenames(sat_infos)?;
    let mut overpass_sats: Vec<OverpassSat> = Vec::with_capacity( sat_infos.len());
    let mut hotspot_sats: Vec<HotspotSat> = Vec::with_capacity( sat_infos.len());
    let mut cdse: Option<Arc<CdseClient>> = None; // shared by all importers that use the Copernicus Data Space

    //--- the (multi-satellite) mosaic actors
    let mut mosaics: Vec<OrbitalMosaic> = Vec::new();
    let mut wms: Option<Arc<WmsService>> = None; // shared by all mosaic actors
    let mut has_olci_mosaics = false; // Sentinel-3 snapshots are read from OLCI mosaics
    let mut has_viirs_mosaics = false; // JPSS snapshots are read from VIIRS mosaics
    for config in mosaic_configs {
        let wms = wms.get_or_insert_with( || Arc::new( WmsService::new( config.wms.clone(), pkg_cache_dir!().join("mosaics").join("wms"), None))).clone();
        let mosaic = match config.source {
            MosaicSourceKind::Sentinel2 => match Sentinel2L1cMosaicSource::new() {
                Ok(source) => spawn_mosaic_actor( actor_system, &hserver, &sat_infos, config, source, wms)?,
                Err(e) => { odin_common::report_config_error( format!("no Sentinel-2 mosaics: cannot create mosaic source: {e}")); None }
            }
            MosaicSourceKind::Sentinel3Olci => match get_cdse_client( &mut cdse) {
                Ok(client) => {
                    let source = Sentinel3OlciMosaicSource::new( client, config.true_color.clone());
                    let mosaic = spawn_mosaic_actor( actor_system, &hserver, &sat_infos, config, source, wms)?;
                    has_olci_mosaics |= mosaic.is_some();
                    mosaic
                }
                Err(e) => { odin_common::report_config_error( format!("no Sentinel-3 OLCI mosaics: invalid or missing cdse.ron config: {e}")); None }
            }
            MosaicSourceKind::JpssViirs => {
                let source = JpssViirsMosaicSource::new( config.true_color.clone());
                let mosaic = spawn_mosaic_actor( actor_system, &hserver, &sat_infos, config, source, wms)?;
                has_viirs_mosaics |= mosaic.is_some();
                mosaic
            }
        };
        if let Some(mosaic) = mosaic { mosaics.push( mosaic) }
    }
    let names: Vec<&str> = sat_infos.iter()
        .filter( |si| (crate::sentinel2::platform_for_sat_id( si.sat_id).is_some() || crate::sentinel3::platform_for_sat_id( si.sat_id).is_some()
                       || crate::jpss_viirs::is_viirs_mosaic_sat( si.sat_id))
                      && !mosaics.iter().any( |m| m.sat_ids.contains( &si.sat_id)))
        .map( |si| si.name.as_str()).collect();
    if !names.is_empty() {
        println!("NOTE: no true color mosaics for {} (no mosaic config, e.g. sentinel-2_mosaic.ron, sentinel-3_mosaic.ron or jpss_mosaic.ron)", names.join(", "));
    }

    //--- the snapshot store (no actor, captures are executed by the service route handlers)
    let mut snapshot_sources: Vec<(SnapshotConfig, Arc<dyn SnapshotSource>)> = Vec::new();
    if sat_infos.iter().any( |si| crate::sentinel2::platform_for_sat_id( si.sat_id).is_some()) {
        if let Some(config) = load_snapshot_config( "Sentinel-2", "sentinel-2_snapshot.ron") {
            match Sentinel2SnapshotSource::new() {
                Ok(source) => snapshot_sources.push( (config, Arc::new( source))),
                Err(e) => odin_common::report_config_error( format!("no Sentinel-2 snapshots: {e}"))
            }
        }
    }
    if sat_infos.iter().any( |si| crate::sentinel3::platform_for_sat_id( si.sat_id).is_some()) {
        if !has_olci_mosaics {
            println!("NOTE: no Sentinel-3 snapshots (they require OLCI mosaics, see sentinel-3_mosaic.ron)");
        } else if let Some(config) = load_snapshot_config( "Sentinel-3", "sentinel-3_snapshot.ron") {
            snapshot_sources.push( (config, Arc::new( MosaicSnapshotSource::olci())));
        }
    }
    if sat_infos.iter().any( |si| crate::jpss_viirs::is_viirs_mosaic_sat( si.sat_id)) {
        if !has_viirs_mosaics {
            println!("NOTE: no JPSS snapshots (they require VIIRS mosaics, see jpss_mosaic.ron)");
        } else if let Some(config) = load_snapshot_config( "JPSS", "jpss_snapshot.ron") {
            snapshot_sources.push( (config, Arc::new( MosaicSnapshotSource::viirs())));
        }
    }
    let snapshots = if snapshot_sources.is_empty() { None } else {
        match OrbitalSnapshots::new( snapshot_sources, &sat_infos) {
            Ok(snapshots) => snapshots.map( |s| (Arc::new(s), hserver.clone())),
            Err(e) => { odin_common::report_config_error( format!("no snapshots: {e}")); None }
        }
    };

    for sat_info in sat_infos {
        let name = sat_info.name.clone();
        let hmosaic: Option<ActorHandle<OrbitalMosaicActorMsg>> = mosaics.iter()
            .find( |m| m.sat_ids.contains( &sat_info.sat_id))
            .map( |m| m.hactor.clone());

        //--- the data product actors (have to be spawned first since the OverpassActor actions refer to them)
        let hhotspot: Option<ActorHandle<OrbitalHotspotActorMsg>> = match sat_info.instrument.as_str() {
            "VIIRS" => {
                let importer = ViirsHotspotImporter::new( firms_config.clone(), sat_info.clone(), cache_dir.clone());
                Some( spawn_hotspot_actor( actor_system, &hserver, sat_info.clone(), importer)?)
            }
            "OLI" => {
                let importer = OliHotspotImporter::new( firms_config.clone(), sat_info.clone(), cache_dir.clone());
                Some( spawn_hotspot_actor( actor_system, &hserver, sat_info.clone(), importer)?)
            }
            "MSI" => { // Sentinel-2 - we compute hotspots ourselves from L1C tiles, or import them from an edge server
                match load_config::<Sentinel2HotspotConfig>( "sentinel-2_hotspots.ron") {
                    Ok(config) => match config.edge.clone() {
                        Some(edge) => {
                            println!("{} hotspots are imported from delta edge server {}", sat_info.name, edge.url);
                            let importer = EdgeHotspotImporter::new( edge, sat_info.clone(), config.initial_delay, config.poll_interval, config.max_poll_duration);
                            Some( spawn_hotspot_actor( actor_system, &hserver, sat_info.clone(), importer)?)
                        }
                        None => match Sentinel2HotspotImporter::new( config, sat_info.clone()) {
                            Ok(importer) => Some( spawn_hotspot_actor( actor_system, &hserver, sat_info.clone(), importer)?),
                            Err(e) => {
                                odin_common::report_config_error( format!("no {} hotspots: Sentinel-2 detection data missing: {e}", sat_info.name));
                                None
                            }
                        }
                    }
                    Err(e) => {
                        odin_common::report_config_error( format!("no {} hotspots: invalid or missing sentinel-2_hotspots.ron config: {e}", sat_info.name));
                        None
                    }
                }
            }
            "SLSTR" => { // Sentinel-3 - we import the NRT FRP product from the Copernicus Data Space
                match load_config::<Sentinel3HotspotConfig>( "sentinel-3_hotspots.ron") {
                    Ok(config) => match get_cdse_client( &mut cdse) {
                        Ok(client) => match Sentinel3HotspotImporter::new( config, sat_info.clone(), client) {
                            Ok(importer) => Some( spawn_hotspot_actor( actor_system, &hserver, sat_info.clone(), importer)?),
                            Err(e) => {
                                odin_common::report_config_error( format!("no {} hotspots: invalid sentinel-3_hotspots.ron config: {e}", sat_info.name));
                                None
                            }
                        }
                        Err(e) => {
                            odin_common::report_config_error( format!("no {} hotspots: invalid or missing cdse.ron config: {e}", sat_info.name));
                            None
                        }
                    }
                    Err(e) => {
                        odin_common::report_config_error( format!("no {} hotspots: invalid or missing sentinel-3_hotspots.ron config: {e}", sat_info.name));
                        None
                    }
                }
            }
            _ => None // no hotspot import for this instrument
        };
        if let Some(h) = &hhotspot { hotspot_sats.push( HotspotSat::new( sat_info.clone(), h.clone())) }

        //--- the OverpassActor
        let overpass_id = Arc::new( format!("{name}-overpass"));

        let init_action = dataref_action!(
            let hserver: ActorHandle<SpaServerMsg> = hserver.clone(),
            let overpass_id: Arc<String> = overpass_id.clone(),
            let hhotspot: Option<ActorHandle<OrbitalHotspotActorMsg>> = hhotspot.clone(),
            let hmosaic: Option<ActorHandle<OrbitalMosaicActorMsg>> = hmosaic.clone() =>
            |store: &OverpassStore| {
                if let Some(hhotspot) = hhotspot {
                    let msg = SetOverpasses { completed: store.completed.iter().cloned().collect(), upcoming: store.upcoming.iter().cloned().collect() };
                    hhotspot.retry_send_msg( 3, secs(10), msg)?;
                }
                if let Some(hmosaic) = hmosaic {
                    hmosaic.retry_send_msg( 3, secs(10), MosaicOverpasses( store.completed.iter().cloned().collect()))?;
                }
                Ok( hserver.retry_send_msg( 3, secs(10), DataAvailable::new::<OverpassStore>( overpass_id))? )
            }
        );

        let update_action = dataref_action!(
            let hserver: ActorHandle<SpaServerMsg> = hserver.clone(),
            let hhotspot: Option<ActorHandle<OrbitalHotspotActorMsg>> = hhotspot.clone(),
            let hmosaic: Option<ActorHandle<OrbitalMosaicActorMsg>> = hmosaic.clone() =>
            |update: &OverpassUpdate| {
                if let Some(hhotspot) = hhotspot {
                    let msg = AddOverpasses { completed: update.completed.clone(), upcoming: update.upcoming.clone() };
                    hhotspot.retry_send_msg( 3, secs(10), msg)?;
                }
                if let Some(hmosaic) = hmosaic {
                    if !update.completed.is_empty() {
                        hmosaic.retry_send_msg( 3, secs(10), MosaicOverpasses( update.completed.clone()))?;
                    }
                }
                if !update.upcoming.is_empty() { // clients move completed overpasses themselves
                    let ws_msg = ws_msg_from_json( OrbitalOverpassService::mod_path(), "overpasses", &update.serialize_collapsed_upcoming());
                    hserver.retry_send_msg( 3, secs(10), BroadcastWsMsg { ws_msg })?;
                }
                Ok(())
            }
        );

        let tle_store = SpaceTrackTleStore::new( load_config("spacetrack.ron")?, sat_info.clone(), Some(cache_dir.clone()));
        let hoverpass = spawn_actor!( actor_system, overpass_id.as_str(),
            OverpassActor::new( sat_info.clone(), region.clone(), tle_store, init_action, update_action)
        )?;
        overpass_sats.push( OverpassSat::new( sat_info, hoverpass));
    }

    Ok( OrbitalActors { overpass_sats, hotspot_sats, mosaics, snapshots })
}

/// the shared CDSE client, created from `cdse.ron` when we first need it
fn get_cdse_client (cdse: &mut Option<Arc<CdseClient>>)->Result<Arc<CdseClient>> {
    if let Some(client) = cdse { return Ok( client.clone()) }
    let client = Arc::new( CdseClient::new( load_config::<CdseConfig>( "cdse.ron")?)?);
    *cdse = Some( client.clone());
    Ok(client)
}

/// spawn a mosaic actor for the satellites of `sat_infos` that are handled by `source` (None if there are none)
fn load_snapshot_config (what: &str, fname: &str)->Option<SnapshotConfig> {
    match load_config::<SnapshotConfig>( fname) {
        Ok(config) => Some(config),
        Err(e) => { odin_common::report_config_error( format!("no {what} snapshots: invalid or missing {fname} config: {e}")); None }
    }
}

fn spawn_mosaic_actor<S: MosaicSource> (actor_system: &mut ActorSystem, hserver: &ActorHandle<SpaServerMsg>, sat_infos: &[Arc<OrbitalSatelliteInfo>],
                                        config: OrbitalMosaicConfig, source: S, wms: Arc<WmsService>) -> Result<Option<OrbitalMosaic>>
{
    let sat_ids: Vec<u32> = sat_infos.iter().map( |si| si.sat_id).filter( |id| source.handles( *id)).collect();
    if sat_ids.is_empty() { return Ok(None) }
    let actor_id = format!("{}-mosaics", source.name());
    let mosaic_id = Arc::new( actor_id.clone());

    let init_action = dataref_action!(
        let hserver: ActorHandle<SpaServerMsg> = hserver.clone(),
        let mosaic_id: Arc<String> = mosaic_id.clone() =>
        |_store: &MosaicStore| {
            Ok( hserver.retry_send_msg( 3, secs(10), DataAvailable::new::<MosaicStore>( mosaic_id))? )
        }
    );

    let update_action = dataref_action!(
        let hserver: ActorHandle<SpaServerMsg> = hserver.clone() =>
        |update: &MosaicUpdate| {
            let ws_msg = ws_msg_from_json( OrbitalMosaicService::mod_path(), "mosaicUpdate", &update.to_json());
            Ok( hserver.retry_send_msg( 3, secs(10), BroadcastWsMsg { ws_msg })? )
        }
    );

    let hactor = spawn_actor!( actor_system, &actor_id, OrbitalMosaicActor::new( config, source, wms.clone(), init_action, update_action))?;
    Ok( Some( OrbitalMosaic { hactor, wms, sat_ids }))
}

fn spawn_hotspot_actor<I> (actor_system: &mut ActorSystem, hserver: &ActorHandle<SpaServerMsg>, sat_info: Arc<OrbitalSatelliteInfo>, importer: I)
    ->Result<ActorHandle<OrbitalHotspotActorMsg>>
    where I: HotspotImporter + Send + Sync + 'static
{
    let hotspot_id = Arc::new( format!("{}-hotspots", sat_info.name));

    let init_action = dataref_action!( // just let the service know we have data
        let hserver: ActorHandle<SpaServerMsg> = hserver.clone(),
        let hotspot_id: Arc<String> = hotspot_id.clone() =>
        |_data: &HotspotActorData| {
            Ok( hserver.retry_send_msg( 3, secs(10), DataAvailable::new::<HotspotActorData>( hotspot_id))? )
        }
    );

    let hotspot_action = data_action!( // broadcast new hotspots
        let hserver: ActorHandle<SpaServerMsg> = hserver.clone() =>
        |hotspots: Vec<&HotspotList>| {
            let ws_msg = ws_msg_from_json( OrbitalHotspotService::mod_path(), "hotspots", &HotspotList::to_collapsed_json_array(&hotspots));
            Ok( hserver.retry_send_msg( 3, secs(10), BroadcastWsMsg { ws_msg })? )
        }
    );

    Ok( spawn_actor!( actor_system, hotspot_id.as_str(), OrbitalHotspotActor::new( sat_info, importer, init_action, hotspot_action))? )
}

/* #endregion spawning and wiring */
