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

/// example application to show WindNinja computed micro grid wind (running WindNinja locally
/// on the same machine)

use odin_actor::prelude::*;
use odin_server::prelude::*;
use odin_share::prelude::*;
use odin_common::vec_boxed;
use odin_wx::{WxServiceList,WxFileAvailable};
use odin_openmeteo::{actor::OpenMeteoActor,OpenMeteoConfig,wx_service::OpenMeteoService};
use odin_hrrr::{self, HrrrActor, HrrrConfig, HrrrService, schedule::{HrrrSchedules,get_hrrr_schedules}};
use odin_wind::{
    actor::{WindActor,WindActorMsg, server_subscribe_action, server_update_action},
    ForecastStore, Forecast,
    service::WindService
};

run_actor_system!( actor_system => {
    let pre_server = PreActorHandle::with_bounds( &actor_system, "server", server_channel_bounds());
    let pre_wx = PreActorHandle::new( &actor_system, "wx");

    // open the shared item store - the JS module only allows forecast region requests for shared GeoRects
    let shared_store = SharedStore::open( &odin_share::load_config( "shared_store.ron")?).await?;

    let wxs: WxServiceList = vec_boxed![ HrrrService::new_basic( pre_wx.to_actor_handle()) ];
    //let wxs: WxServiceList = vec_boxed![ OpenMeteoService::new_basic_ifs( pre_wx.to_actor_handle()) ];

    let hwind = spawn_actor!( actor_system, "wind", WindActor::new(
        odin_wind::load_config("wind.ron")?,
        wxs,
        server_subscribe_action( pre_server.to_actor_handle()),
        server_update_action( pre_server.to_actor_handle())
    ))?;

    /*
    let hwx = spawn_pre_actor!( actor_system, pre_wx, OpenMeteoActor::new(
        odin_openmeteo::load_config( "openmeteo.ron")?,
        data_action!( let hwind: ActorHandle<WindActorMsg> = hwind.clone() => |data: WxFileAvailable| {
            Ok( hwind.try_send_msg( data)? )
        })
    ))?;
    */

    let hwx = spawn_pre_actor!( actor_system, pre_wx, HrrrActor::with_statistic_schedules(
        odin_hrrr::load_config( "hrrr_conus-8.ron")?,
        data_action!( let hwind: ActorHandle<WindActorMsg> = hwind.clone() => |data: WxFileAvailable| {
            Ok( hwind.try_send_msg( data)? )
        })
    ).await? )?;

    let hserver = spawn_pre_actor!( actor_system, pre_server, SpaServer::new(
        odin_server::load_config("spa_server.ron")?,
        "wind",
        SpaServiceList::new()
            .add( build_service!( let shared_store = shared_store.clone() => ShareService::new( shared_store)) )
            .add( build_service!( => WindService::new( hwind) ))
    ))?;

    Ok(())
});
