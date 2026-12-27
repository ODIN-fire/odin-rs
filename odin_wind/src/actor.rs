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

use std::{collections::{HashMap,HashSet}, net::SocketAddr, path::{Path,PathBuf}, sync::Arc, fs::remove_file};
use chrono::{DateTime,Datelike,Timelike, Utc};
use odin_dem::DemSRS;
use reqwest::{self, Client};
use serde::{Serialize,Deserialize};

use odin_build::pkg_cache_dir;
use odin_common::{
    BoundingBox, collections::RingDeque,
    datetime::{hours,short_utc_datetime_string,utc_now},
    fs::{
        EnvPathBuf, basename, path_as_str, path_to_lossy_string, path_to_unchecked_string,
        replace_env_var_path, set_accessed
    },
    fname::FilenameBuilder, geo::GeoRect, pow2, sqrt,
    utm::{self, UtmPoint, UtmRect, UtmZone}
};
use odin_wx::{WxService, WxServiceList, AddDataSet, RemoveDataSet, WxDataSetRequest, WxFileAvailable};
use odin_actor::prelude::*;
use odin_server::prelude::*;
use odin_gdal::replace_nodata_in_file;
use crate::{
    errors::{OdinWindError,Result}, op_failed, get_tmp_path, run_wn, get_wn_out_basename,
    wx_10_contour_suffix, wx_10_grid_suffix, wx_10_vector_suffix, wx_80_contour_suffix, wx_80_grid_suffix,
    wx_80_vector_suffix, wx_wgs84_suffix, huvw_contour_suffix, huvw_grid_suffix, huvw_vector_suffix, huvw_wgs84_suffix,
    create_grid_csv, create_vector_csv, create_contour_json, huvw_wgs84_raster, wx_wgs84_raster,
    purge_old_forecasts, service::{self, WindService},
    write_huvw_csv_cell_vectors, write_huvw_csv_grid, write_windspeed_contour,
    AddWindClient, AddWindClientResponse, ExecSnapshotAction, Forecast, ForecastRegion, ForecastStore, RemoveWindClient,
    RemoveWindClientResponse, SubscribeResponse, WindConfig, WindRegion, WnJob, WnJobRegion, WX_HRRR
};

//macro_rules! info { ($fmt:literal $(, $arg:expr )* ) => { {print!("INFO: "); println!( $fmt $(, $arg)* )} } }
//macro_rules! error { ($fmt:literal $(, $arg:expr )* ) => { {eprint!("\x1b[32;1m \x1b[37m ERROR: "); eprint!( $fmt $(, $arg)* ); eprintln!("\x1b[0m")} } }

// TODO - put HRRR behind a Wx abstraction to support other weather sources

struct WnTask {
    join_handle: JoinHandle<()>,
    tx: MpscSender<WnJob>
}

/// the WindActor state. This reflects the data flow:
///
///  - client-request (from websocket/WindService) -> send HrrrDataSetRequest to HrrrActor
///  - HrrFileAvailable (from HrrrActor) -> schedule WnJob (to be processed sequentially by WnTask/WindNinja)
///  - Forecast (from WnTask) -> notify clients (through websocket)
pub struct WindActor<S,U> where S: DataAction<SubscribeResponse>, U: DataRefAction<Forecast>
{
    config: Arc<WindConfig>,

    cache_dir: Arc<PathBuf>,        // where to store computed forecasts
    wxs: WxServiceList,             // where to get weather reports from - this drives our data update

    wn_job_regions: HashMap<Arc<String>,WnJobRegion>, // data we need to schedule WnJobs once we get WxDataAvailable notifications from an HrrrActor
    forecast_store: ForecastStore, // data we need to store Forecast data and to inform clients once we get Forecast notifications from the WnTask

    subscribe_action: S,
    update_action: U,

    wn_task: Option<WnTask>,
    timer: Option<AbortHandle>, // to purge old forecasts
}

impl <S,U> WindActor<S,U> where S: DataAction<SubscribeResponse>, U: DataRefAction<Forecast> {
    pub fn new (config: WindConfig, wxs: WxServiceList, subscribe_action: S, update_action: U)->Self {
        let config = Arc::new(config);
        let cache_dir = Arc::new(pkg_cache_dir!());
        let wn_job_regions = HashMap::new();
        let forecast_store = HashMap::new();

        WindActor {
            config,
            cache_dir,
            wxs,
            wn_job_regions,
            forecast_store,
            subscribe_action, update_action,
            wn_task: None,
            timer: None,
        }
    }

    fn start (&mut self, hself: ActorHandle<WindActorMsg>)->Result<()> {
        let (tx, rx) = create_mpsc_sender_receiver::<WnJob>(64);
        let join_handle = spawn("wn_task", wn_loop( hself, self.config.windninja_cmd.clone(), self.cache_dir.clone(), rx))?;

        self.wn_task = Some( WnTask{join_handle, tx} );
        Ok(())
    }

    async fn add_client (&mut self, hself: ActorHandle<WindActorMsg>, msg: AddWindClient)->Result<()> {
        let rr = &msg.wn_region;
        let mut rejection: Option<String> = None;
        let mut is_new = false;

        if let Some(fcr) = self.forecast_store.get_mut( &rr.name) { // we already monitor this region but client might be new
            if fcr.bbox != rr.bbox { // check if coordinates are the same
                rejection = Some("region in use".to_string())
            } else {
                fcr.add_client( msg.remote_addr); // already monitored, just add new client
            }

        } else { // new region request -> get utm rect, send HRRR region request and add ForecastRegion to our store
            if let Ok(mut utm_rect) =  UtmRect::from_geo_rect( &rr.bbox, utm::GeoRectMapping::ExteriorGeo) {
                utm_rect.round(); // we only need meters
                match self.get_dem_file( rr.name.as_str(), &utm_rect).await {
                    Ok(dem_path) => { // Ok, we have a DEM for the region, now start the HRRR forecast retrieval for it and register the region
                        info!("adding region for {rr:?}");
                        let dem_path = Arc::new(dem_path);
                        let region = Arc::new( rr.name.clone());
                        let mut fcr = ForecastRegion::new( region.clone(), rr.bbox.clone(), self.config.max_forecasts);
                        fcr.add_client( msg.remote_addr);
                        self.forecast_store.insert( region.clone(), fcr);

                        let mut requests: Vec<Arc<WxDataSetRequest>> = Vec::with_capacity(self.wxs.len());
                        for wx in self.wxs.iter() {
                            info!("adding {} data set request for region {} from {}", wx.dataset_name(), region, wx.wx_name());
                            let bbox = rr.bbox.add_degrees( -0.2, -0.2, 0.2, 0.2); // make sure we cover the whole bbox or WindNinja might crash when interpolating
                            let request = Arc::new( wx.create_request( region.clone(), bbox, self.config.fc_duration));
                            wx.try_send_add_dataset(request.clone());
                            requests.push( request);
                        }
                        self.wn_job_regions.insert( region.clone(), WnJobRegion { dem_path, utm_rect, requests });
                        is_new = true; // accepted as new region to monitor

                    },
                    Err(e) => {
                        rejection = Some("no elevation data".to_string())
                    }
                }

            } else {
                rejection = Some("invalid region".to_string())
            }
        };

        let response = SubscribeResponse::Add( AddWindClientResponse {
            wn_region: msg.wn_region,
            is_new,
            rejection,
            remote_addr: Some(msg.remote_addr)
        });
        self.subscribe_action.execute(response).await.map_err(|e| OdinWindError::ActionFailure(e.to_string()))
    }

    async fn remove_client( &mut self, hself: ActorHandle<WindActorMsg>, msg: RemoveWindClient)->Result<()> {
        if let Some(region) = &msg.region { // this is for a single region
            if let Some(fr) = self.forecast_store.get_mut( region) {
                if fr.remove_client( &msg.remote_addr) && (fr.client_addrs.is_empty()) { // did we remove the last client for this region
                    self.remove_region( region).await?
                }
            }
        } else { // all regions for this client are dropped
            let mut dropped: Vec<Arc<String>> = Vec::new();
            for (region,fr) in self.forecast_store.iter_mut() {
                if fr.remove_client( &msg.remote_addr) && (fr.client_addrs.is_empty()) { dropped.push( fr.region.clone()); }
            }
            for region in dropped {
                self.remove_region( region.as_ref()).await?
            }
        }

        Ok(())
    }

    async fn remove_region (&mut self, region: &String)->Result<()> {
        if let Some(wri) = self.wn_job_regions.remove(region) {
            for (req,wx) in wri.requests.iter().zip( self.wxs.iter()) {
                info!("removing {} data set request for region {} from {}", wx.dataset_name(), region, wx.wx_name());
                wx.try_send_remove_dataset( req.clone());
            }

            let response = SubscribeResponse::Remove( RemoveWindClientResponse{region: region.to_string()} );
            self.subscribe_action.execute(response).await.map_err(|e| OdinWindError::ActionFailure(e.to_string()))?;
        }

        // TODO - should we remove the forecasts we already got for that region? Old forecasts are cleaned up anyways
        //self.forecast_store.remove( region);

        Ok(())
    }

    async fn get_dem_file (&self, region: &str, utm_rect: &UtmRect)->Result<PathBuf> {
        // TODO - should we compute instead of configure the resolution? we could compute from UTM bbox and the mesh resolution

        let fname = wn_dem_filename(region, &utm_rect);
        let path = self.cache_dir.join(fname);

        if path.is_file() { // we already have it in our cache.
            set_accessed( &path);  // update the time stamp so that we don't prematurely delete it (it rarely changes)
            return Ok(path)

        } else { // retrieve
            let bbox = &utm_rect.bbox;
            let epsg = utm_rect.epsg();
            let dem_res = self.config.dem_res;
            let srs = DemSRS::UTM{epsg};

            // nearest neighbour preserves the terrain roughness for the (coarser) WindNinja mesh
            match self.config.dem.get_res_dem( bbox, srs, dem_res, dem_res, odin_dem::ResampleAlg::NearestNeighbour, odin_dem::DemImgType::TIF, &path).await {
                Ok(()) => {
                    // WindNinja cannot handle nodata (e.g. for open sea) - replace it with sea level
                    replace_nodata_in_file( &path, 1, SEA_LEVEL_M)?;
                    Ok(path)
                }
                Err(e) => {
                    error!("DEM download of {:?} failed with {e}", &path);
                    Err( OdinWindError::DemError( format!("DEM download failed: {e}")) )
                }
            }
        }
    }

    async fn schedule_wn_job (&mut self, msg: WxFileAvailable)->Result<()> {
        info!("received WxFileAvailable notification for file {:?} from wx {}", msg.path, msg.request.wx_name);
        let region = msg.request.region.clone();
        let mesh_res = self.config.mesh_res;
        let wind_height = self.config.wind_height;

        let now = Utc::now();
        let low_cutoff_date = now - hours(1);
        let high_cutoff_date = now + self.config.fc_duration;

        if let Some(fcr) = self.forecast_store.get( &region) {
            if fcr.client_addrs.is_empty() { return Ok(()) }  // shortcut in case there are no more clients
        } else { return Err( op_failed!("unknown region {}", region) ) }

        let (dem_path, utm_bbox) = if let Some(wri) = self.wn_job_regions.get( &region) {
            (wri.dem_path.clone(), wri.utm_rect.bbox.clone())
        } else { return Err( op_failed!("no DEM path") ) };
        // the DEM is only retrieved when a region is added - make sure it is not scrubbed while the region is still active
        if set_accessed( dem_path.as_ref()).is_err() { warn!("failed to update access time of {:?}", dem_path) }

        if let Some(wx) = self.get_matching_wx( msg.request.as_ref()){ // do we have a WxService that created this request

            for (date,path) in msg.forecasts.iter().zip( wx.to_wx_grids( &msg)?) { // convert to HRRR compliant structure WindNinja can handle
                let region = region.clone();
                let date = date.clone();

                if date > low_cutoff_date && date < high_cutoff_date { // no point computing the past
                    let step = (date - msg.basedate).num_hours() as usize;
                    let dem_path = dem_path.clone();
                    let wx_src = msg.request.model_name.clone();
                    let wx_path = path.clone();
                    let wn_out_basename = Arc::new( get_wn_out_basename( region.as_str(), date, &utm_bbox, mesh_res, wx_src.as_str()) );

                    let wn_job = WnJob{region, date, step, mesh_res, wind_height, wx_src, wx_path, dem_path, wn_out_basename};

                    if wn_job.output_files_exist() {
                        info!("serving WnJob for region {} date {} from cache", wn_job.region, wn_job.date);
                        let forecast = Forecast::from(wn_job);
                        self.finish_forecast( forecast).await?;
                    } else {
                        if let Some(wn_task) = &self.wn_task {
                            info!("scheduling WnJob for region {} date {}", wn_job.region, wn_job.date);
                            let region = wn_job.region.clone();
                            let step = wn_job.step;
                            if let Err(e) = send( &wn_task.tx, wn_job).await {
                                error!("failed to queue WnJob {} at {}+{} : {e}", region, msg.basedate, step);
                            }
                        }
                    }
                }
            }
        }

        Ok(())
    }

    fn get_matching_wx (&self, request: &WxDataSetRequest)->Option<&Box<dyn WxService>> {
        self.wxs.iter().find( |wx| { wx.matches_request( request) } )
    }

    // TODO - this should be the same entry point for all potential wx systems (HRRR, ECMWF etc)
    async fn process_forecast (&mut self, forecast: Forecast)->Result<()> {
        info!("creating derived products for forecast {} date {} step {}", forecast.region, forecast.date, forecast.step);

        // translate the UTM WindNinja output back into WGS84 (epsg 4326) - this is the basis for derived data
        let huvw_wn_path = forecast.get_wn_output_path(); // the WindNinja huvw output filename (in UTM)
        let huvw_wgs84_path = forecast.get_wn_path( huvw_wgs84_suffix());
        info!("projecting UTM huvw WindNinja output: {:?} to WGS84 grid: {:?}", huvw_wn_path, huvw_wgs84_path);
        let huvw_ds = huvw_wgs84_raster( &huvw_wn_path, &huvw_wgs84_path)?;
        let huvw_bands: &[usize] = &[1, 2, 3, 4]; // GDAL band numbers are 1-based - this is our file so we can rely band numbers
        let s_band = 5; // the windspeed band

        create_grid_csv( &forecast.get_wn_path( huvw_grid_suffix()), &huvw_ds, huvw_bands)?;
        create_vector_csv( &forecast.get_wn_path( huvw_vector_suffix()), &huvw_ds, huvw_bands, forecast.mesh_res)?;
        create_contour_json( &forecast.get_wn_path( huvw_contour_suffix()), &huvw_ds, s_band)?;

        // compute the HRRR based data products (directly from HRRR forecasts)
        let wx_wgs84_path = forecast.get_wn_path( wx_wgs84_suffix());
        let wx_ds = wx_wgs84_raster( forecast.wx_path.as_ref(), &huvw_ds, &wx_wgs84_path)?; // this creates a {u10,v10, u80,v80, s10, s80, h} raster

        // Ok to rely on explicit wx_ds band numbers as this is a Dataset we create (re-sampled to WindNinja
        // resolution and with regular lon,lat grid)

        let wx_10_bands: &[usize] = &[7, 1, 2];
        create_grid_csv( &forecast.get_wn_path( wx_10_grid_suffix()), &wx_ds, wx_10_bands);
        create_vector_csv( &forecast.get_wn_path( wx_10_vector_suffix()), &wx_ds, wx_10_bands, forecast.mesh_res)?;
        create_contour_json( &forecast.get_wn_path( wx_10_contour_suffix()), &wx_ds, 5)?;

        let wx_80_bands: &[usize] = &[7, 3, 4];
        create_grid_csv( &forecast.get_wn_path( wx_80_grid_suffix()), &wx_ds, wx_80_bands);
        create_vector_csv( &forecast.get_wn_path( wx_80_vector_suffix()), &wx_ds, wx_80_bands, forecast.mesh_res)?;
        create_contour_json( &forecast.get_wn_path( wx_80_contour_suffix()), &wx_ds, 6)?;

        //remove_file( &huvw_wgs84_path)?;
        //remove_file( &wx_wgs84_path)?;

        self.finish_forecast(forecast).await
    }

    async fn finish_forecast (&mut self, forecast: Forecast)->Result<()> {
        if let Some(fcr) = self.forecast_store.get_mut( &forecast.region) {
            if let Some(fc) = fcr.add_forecast(forecast) {
                info!("execute update action for {:?}", fc);
                self.update_action.execute( fc).await.map_err(|e| OdinWindError::ActionFailure(e.to_string()))?;
            }
        }
        Ok(())
    }

    async fn terminate (&mut self) {
        if let Some(wn_task) = &self.wn_task {
            println!("terminating wn_task...");
            wn_task.tx.close();
            wn_task.join_handle.abort();
            println!("wn_task terminated.");
        }
    }

    /// remove old Forecast entries. Note that we do not clean up our cache dir - this is done by odin_scrub
    fn cleanup (&mut self) {
        let cut_off = utc_now() - hours(1); // remove forecasts for dates more than an hour ago
        purge_old_forecasts( &mut self.forecast_store, cut_off);
    }
}


async fn wn_loop (hself: ActorHandle<WindActorMsg>, windninja_cmd: EnvPathBuf, cache_dir: Arc<PathBuf>, rx: MpscReceiver<WnJob>) {
    loop {
        match recv(&rx).await {
            Ok(wn_job) => {
                info!("processing WnJob {} at {}", wn_job.region, short_utc_datetime_string( &wn_job.date));

                if wn_job.dem_path.is_file() && wn_job.wx_path.is_file() { // make sure our input files still exist
                    match run_wn( &windninja_cmd, cache_dir.as_ref(), &wn_job).await {
                        Ok(()) => {
                            info!("Wind forecast step available: {:?}", wn_job);
                            hself.send_msg( Forecast::from(wn_job)).await;
                        }
                        Err(e) => {
                            error!("failed to process region {} at {}: {e}", wn_job.region, wn_job.date)
                        }
                    }
                } else {
                    error!("failed to process region {} at {}: because of missing input files", wn_job.region, wn_job.date)
                }
            }
            Err(_) => { break } // request queue closed, no use to go on
        }
    }
}

const SEA_LEVEL_M: f64 = 0.0; // elevation [m] we use for DEM nodata values

/// the DEM filename for a region (see [ODIN filename convention](https://odin-fire.org/book/conventions.html))
fn wn_dem_filename (region: &str, utm_rect: &UtmRect)->PathBuf {
    PathBuf::from( FilenameBuilder::new().push_str( region).finish( "tif"))
}

//--- the public output files generated from the Wind huvw UTM grid file


/* #region Wind actor messages ****************************************************************/

define_actor_msg_set!{ pub WindActorMsg = AddWindClient | ExecSnapshotAction | RemoveWindClient | WxFileAvailable | Forecast }

/* #endregion Wind actor messages */

/* #region Wind actor impl ********************************************************************/

impl_actor! { match msg for Actor<WindActor<S,U>,WindActorMsg>
    where S: DataAction<SubscribeResponse> + Sync, U: DataRefAction<Forecast> + Sync as

    _Start_ => cont! {
        if let Ok(timer) = self.start_repeat_timer( 1, hours(1), true) {
            self.timer = Some(timer);
        } else { error!("failed to start forecast purge timer") }

        let hself = self.hself.clone();
        self.start( hself);
    }

    _Timer_ => cont! {
        self.cleanup();
    }

    // received from a client to start forecasts for the given area
    AddWindClient => cont! {
        let hself = self.hself.clone();
        check_err( self.add_client( hself, msg).await, "failed to add windninja client")
    }

    // received from client to process snapshot of current data
    ExecSnapshotAction => cont! {
        msg.0.execute( &self.forecast_store).await;
    }

    // received from HrrrActor when new HRRR dataset for a monitored region is available. This kicks off Wind execution
    WxFileAvailable => cont! {
        check_err( self.schedule_wn_job( msg).await, "failed to queue forecast");
    }

    Forecast => cont! {
        check_err(self.process_forecast( msg).await, "failed to process forecast");
    }

    // received from client to stop forecasts for given area (if there are no other clients left)
    RemoveWindClient => cont! {
        let hself = self.hself.clone();
        check_err( self.remove_client( hself, msg).await, "failed to remove windninja client")
    }

    _Terminate_ => stop! {
        self.terminate().await;
    }
}

/* #endregion Wind actor impl */

/// standard subscribe action that sends/broadcasts add/rejectForecastRegion websocket messages through a SpaServer
pub fn server_subscribe_action (hserver: ActorHandle<SpaServerMsg>) -> impl DataAction<SubscribeResponse> {
    data_action!( let hserver: ActorHandle<SpaServerMsg> = hserver.clone() => |response: SubscribeResponse| {
        match response {
            SubscribeResponse::Add(response) => {
                if let Some(cause) = &response.rejection {
                    // tell only the requester why it was rejected
                    if let Some(remote_addr) = response.remote_addr {
                        let json =  serde_json::to_string( &response)?;
                        let ws_msg = ws_msg_from_json( service::MOD_PATH, "rejectForecastRegion", &json);
                        hserver.send_msg( SendWsMsg{ remote_addr, ws_msg}).await;
                    }

                } else {
                    let json = serde_json::to_string( &response.wn_region)?;
                    let ws_msg = ws_msg_from_json( service::MOD_PATH, "startForecastRegion", &json);
                    if response.is_new {
                        hserver.send_msg( BroadcastWsMsg{ws_msg}).await; // tell everybody there is a new region
                    } else {
                        if let Some(remote_addr) = response.remote_addr {
                            hserver.send_msg( SendWsMsg{ remote_addr, ws_msg}).await; // let only the requester know it is subscribed
                        }
                    }
                }
            }
            SubscribeResponse::Remove(response) => {
                let json = serde_json::to_string( &response)?;
                let ws_msg = ws_msg_from_json( service::MOD_PATH, "stopForecastRegion", &json);
                hserver.send_msg( BroadcastWsMsg{ws_msg}).await;
            }
        }
        Ok(())
    })
}

/// standard update action that broadcasts `forecast` websocket messages through a SpaServer
pub fn server_update_action (hserver: ActorHandle<SpaServerMsg>) -> impl DataRefAction<Forecast> {
    dataref_action!( let hserver: ActorHandle<SpaServerMsg> = hserver.clone() => |forecast: &Forecast| {  // update action
        let json = forecast.to_json();
        let ws_msg = ws_msg_from_json( service::MOD_PATH, "forecast", &json);
        hserver.send_msg( BroadcastWsMsg{ws_msg}).await;
        Ok(())
    })
}
