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

//! the [`OverpassActor`] computes and publishes the overpasses of a single satellite over a macro region. It is the
//! data product independent part of orbital satellite processing - downstream actors (e.g. for hotspots or true color
//! mosaics) subscribe to its announcements and retrieve their respective data products for completed overpasses.
//!
//! The actor keeps a [`OverpassStore`] with completed (time sorted, oldest first, at most `max_completed`) and
//! upcoming overpasses. It wakes up shortly after the end of the next upcoming overpass, moves all overpasses that have
//! ended into the completed list, computes new upcoming overpasses if required and then announces the changes as a
//! [`OverpassUpdate`]. Subscribers that start later can request the current state with [`ExecOverpassSnapshotAction`].
//!
//! Overpasses are shared as `Arc<Overpass>` since they include the full ground track. Overpasses are identified by
//! `(sat_id, start)`. The full overpass (with track) is also saved to the cache dir (see [`Overpass::save_to`]) so that
//! clients can retrieve tracks on demand

use std::{collections::VecDeque, path::PathBuf, sync::Arc, time::Duration};
use chrono::{DateTime, Local, TimeDelta, Utc};
use odin_build::pkg_cache_dir;
use odin_actor::prelude::*;
use odin_job::JobScheduler;
use odin_common::{datetime, json_writer::JsonWriter, geo::GeoPolygon};
use crate::{
    OrbitalSatelliteInfo, Overpass, TleStore,
    duration_days, duration_std, instant_from_datetime, instant_now,
    errors::Result,
    overpass::{OverpassCalculator, save_overpasses_to}
};

/// how long after the end of an overpass we process it (to make sure it is completed)
const COMPLETION_MARGIN: TimeDelta = TimeDelta::seconds(10);

/// how long we wait for the next check if we don't have any upcoming overpasses
const NO_UPCOMING_RECHECK: TimeDelta = TimeDelta::hours(1);

/// how long we wait before we retry a failed initialization
const INIT_RETRY: TimeDelta = TimeDelta::minutes(10);

/// the current overpass state of a satellite
pub struct OverpassStore {
    pub sat_info: Arc<OrbitalSatelliteInfo>,
    pub completed: VecDeque<Arc<Overpass>>, // time sorted, oldest first
    pub upcoming: VecDeque<Arc<Overpass>>,  // time sorted, next first
}

impl OverpassStore {
    fn new (sat_info: Arc<OrbitalSatelliteInfo>)->Self {
        let completed = VecDeque::with_capacity( sat_info.max_completed);
        let upcoming = VecDeque::with_capacity( sat_info.max_upcoming);
        OverpassStore { sat_info, completed, upcoming }
    }

    pub fn sat_id (&self)->u32 { self.sat_info.sat_id }

    /// add a completed overpass, dropping the oldest ones if we exceed max_completed
    fn push_completed (&mut self, o: Arc<Overpass>) {
        self.completed.push_back( o);
        while self.completed.len() > self.sat_info.max_completed.max(1) { self.completed.pop_front(); }
    }

    /// collapsed (without track) JSON array of all completed and upcoming overpasses
    pub fn serialize_collapsed_overpasses (&self)->String {
        let mut w = JsonWriter::with_capacity( (self.completed.len() + self.upcoming.len()) * 256);
        w.write_array( |w| {
            for o in &self.completed { o.write_collapsed_json_to( w) }
            for o in &self.upcoming { o.write_collapsed_json_to( w) }
        });
        w.to_string()
    }
}

/// the changes of an overpass update
pub struct OverpassUpdate {
    pub sat_id: u32,
    pub completed: Vec<Arc<Overpass>>, // overpasses that have been moved from upcoming to completed
    pub upcoming: Vec<Arc<Overpass>>,  // newly computed upcoming overpasses
}

impl OverpassUpdate {
    pub fn is_empty (&self)->bool { self.completed.is_empty() && self.upcoming.is_empty() }

    /// collapsed (without track) JSON array of new upcoming overpasses (completed ones were already announced)
    pub fn serialize_collapsed_upcoming (&self)->String {
        let mut w = JsonWriter::with_capacity( self.upcoming.len() * 256);
        w.write_array( |w| { for o in &self.upcoming { o.write_collapsed_json_to( w) } });
        w.to_string()
    }
}

/// actor that computes and announces overpasses of a single satellite
pub struct OverpassActor<T,I,U>
    where T: TleStore + Send, I: DataRefAction<OverpassStore>, U: DataRefAction<OverpassUpdate>
{
    calculator: OverpassCalculator<T>,
    scheduler: JobScheduler,
    store: OverpassStore,
    cache_dir: PathBuf,

    init_action: I,   // executed once the initial overpasses have been computed
    update_action: U, // executed for each non-empty update
}

impl<T,I,U> OverpassActor<T,I,U>
    where T: TleStore + Send, I: DataRefAction<OverpassStore>, U: DataRefAction<OverpassUpdate>
{
    pub fn new (sat_info: Arc<OrbitalSatelliteInfo>, region: Arc<GeoPolygon>, tle_store: T, init_action: I, update_action: U)->Self {
        let calculator = OverpassCalculator::new( sat_info.clone(), region, tle_store);
        let store = OverpassStore::new( sat_info);
        OverpassActor { calculator, scheduler: JobScheduler::new(), store, cache_dir: pkg_cache_dir!(), init_action, update_action }
    }

    fn name (&self)->&str { &self.store.sat_info.name }

    /// compute the initial overpasses. If this fails (e.g. because TLEs could not be retrieved) we report and retry later
    async fn initialize (&mut self, hself: ActorHandle<OverpassActorMsg>) {
        if let Err(e) = self.try_initialize( hself.clone()).await {
            eprintln!("ERROR: {} overpass initialization failed (retry in {} min): {e}", self.name(), INIT_RETRY.num_minutes());
            error!("{} overpass initialization failed: {e}", self.name());

            let res = self.scheduler.schedule_at( &(datetime::utc_now() + INIT_RETRY), move |_ctx| {
                hself.retry_send_msg( 3, Duration::from_secs(10), InitializeOverpasses{});
            });
            if let Err(e) = res { error!("{} failed to schedule overpass initialization: {e}", self.store.sat_info.name) }
        }
    }

    async fn try_initialize (&mut self, hself: ActorHandle<OverpassActorMsg>)->Result<()> {
        self.calculator.initialize().await?;
        let overpasses = self.calculator.get_initial_overpasses().await?;
        save_overpasses_to( &self.cache_dir, &overpasses)?;

        let now = datetime::utc_now();
        self.store.completed.clear();
        self.store.upcoming.clear();
        for o in overpasses { // these are time sorted
            let o = Arc::new( o);
            // note we partition on end so that we don't miss data for an ongoing overpass
            if o.end <= now { self.store.push_completed( o) } else { self.store.upcoming.push_back( o) }
        }
        info!("{} initialized with {} completed and {} upcoming overpasses", self.name(), self.store.completed.len(), self.store.upcoming.len());

        self.init_action.execute( &self.store).await;
        self.schedule_next_update( hself);
        Ok(())
    }

    /// move completed overpasses, compute new upcoming ones if required and announce the changes
    async fn update (&mut self, hself: ActorHandle<OverpassActorMsg>)->Result<()> {
        let now = datetime::utc_now();
        let mut update = OverpassUpdate { sat_id: self.store.sat_id(), completed: Vec::new(), upcoming: Vec::new() };

        while self.store.upcoming.front().map( |o| o.end <= now).unwrap_or(false) {
            let o = self.store.upcoming.pop_front().unwrap();
            update.completed.push( o.clone());
            self.store.push_completed( o);
        }

        // replace completed overpasses with new upcoming ones. We don't short circuit on errors since we still want to
        // announce completed overpasses and re-schedule
        let n_completed = update.completed.len();
        if n_completed > 0 || self.store.upcoming.is_empty() {
            match self.compute_upcoming( n_completed).await {
                Ok(overpasses) => update.upcoming = overpasses,
                Err(e) => error!("{} failed to compute upcoming overpasses: {e}", self.name())
            }
        }

        if !update.is_empty() {
            info!("{} update with {} completed and {} new upcoming overpasses", self.name(), update.completed.len(), update.upcoming.len());
            self.update_action.execute( &update).await;
        }

        self.schedule_next_update( hself);
        Ok(())
    }

    /// compute up to `n` (or max_upcoming if we don't have any upcoming yet) new overpasses after the last upcoming one
    async fn compute_upcoming (&mut self, n: usize)->Result<Vec<Arc<Overpass>>> {
        let sat_info = self.store.sat_info.clone();
        let n = if self.store.upcoming.is_empty() { n.max( sat_info.max_upcoming).max(1) } else { n };

        let now = instant_now();
        let last_start = self.store.upcoming.back().or( self.store.completed.back()).map( |o| o.start);
        let t = match self.store.upcoming.back() {
            Some(o) => instant_from_datetime( o.start) + duration_std( o.mean_orbit_duration), // don't re-compute the last orbit
            None => now
        };
        let dur = (now + duration_days( sat_info.forward_days)) - t;
        if dur.as_hours() <= 0.0 { return Ok( Vec::new()) }

        let mut overpasses = self.calculator.get_overpasses( t, dur, n).await?;
        if let Some(last_start) = last_start { overpasses.retain( |o| o.start > last_start) } // make sure we don't duplicate
        save_overpasses_to( &self.cache_dir, &overpasses)?;

        let overpasses: Vec<Arc<Overpass>> = overpasses.into_iter().map( Arc::new).collect();
        for o in &overpasses { self.store.upcoming.push_back( o.clone()) }
        Ok( overpasses)
    }

    fn next_update_time (&self)->DateTime<Utc> {
        let now = datetime::utc_now();
        match self.store.upcoming.front() {
            Some(o) => (o.end + COMPLETION_MARGIN).max( now + COMPLETION_MARGIN),
            None => now + NO_UPCOMING_RECHECK
        }
    }

    fn schedule_next_update (&mut self, hself: ActorHandle<OverpassActorMsg>) {
        let t = self.next_update_time();
        info!("{} next overpass update at local {}", self.name(), DateTime::<Local>::from(t));

        let res = self.scheduler.schedule_at( &t, move |_ctx| {
            hself.retry_send_msg( 3, Duration::from_secs(10), UpdateOverpasses{}); // retry if queue is full
        });
        if let Err(e) = res { error!("{} failed to schedule overpass update: {e}", self.store.sat_info.name) }
    }

    async fn exec_snapshot (&mut self, action: DynDataRefAction<OverpassStore>) { // &mut since the actor is not Sync
        action.execute( &self.store).await;
    }

    fn terminate (&mut self) {
        self.scheduler.abort();
    }
}

/// internal message to retry a failed initialization
#[derive(Debug,Clone)] pub struct InitializeOverpasses{}

/// internal message that triggers moving completed overpasses and computing new upcoming ones
#[derive(Debug,Clone)] pub struct UpdateOverpasses{}

/// external message to execute an action with the current overpass store (e.g. for late subscribers)
#[derive(Debug)] pub struct ExecOverpassSnapshotAction(pub DynDataRefAction<OverpassStore>);

define_actor_msg_set! { pub OverpassActorMsg = InitializeOverpasses | UpdateOverpasses | ExecOverpassSnapshotAction }

impl_actor! { match msg for Actor<OverpassActor<T,I,U>, OverpassActorMsg>
    where T: TleStore + Send, I: DataRefAction<OverpassStore>, U: DataRefAction<OverpassUpdate>
    as

    _Start_ => cont! {
        let hself = self.hself.clone();
        if let Err(e) = self.scheduler.run() { error!("{} failed to start scheduler: {e}", self.name()) }
        self.initialize( hself).await;
    }

    InitializeOverpasses => cont! {
        let hself = self.hself.clone();
        self.initialize( hself).await;
    }

    UpdateOverpasses => cont! {
        let hself = self.hself.clone();
        if let Err(e) = self.update( hself).await { error!("{} overpass update failed: {e}", self.name()) }
    }

    ExecOverpassSnapshotAction => cont! {
        self.exec_snapshot( msg.0).await;
    }

    _Terminate_ => stop! {
        self.terminate();
    }
}
