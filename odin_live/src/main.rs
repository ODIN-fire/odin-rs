/*
 * Copyright © 2024, United States Government, as represented by the Administrator of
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

use std::sync::Arc;

use odin_build;
use odin_common::{arc,json_writer::JsonWriter, vec_boxed};
use odin_scrub;
use odin_actor::prelude::*;
use odin_server::prelude::*;
use odin_goesr::{GoesrService, actor::spawn_goesr_hotspot_actors, goesr_service::{spawn_goesr_geoclr_actor, spawn_goesr_glm_actor}};
use odin_orbital::{hotspot_actor::spawn_orbital_actors,firms::FirmsConfig};
use odin_share::prelude::*;
use odin_geolayer::GeoLayerService;
use odin_sentinel::{PollConnector, SentinelActor, sentinel_service::SentinelService};
use odin_hrrr::{self,HrrrActor,HrrrService};
use odin_openmeteo::{self,OpenMeteoActor,wx_service::OpenMeteoService};
use odin_wx::{WxServiceList,WxFileAvailable};
use odin_wind::{self, WindActor,WindActorMsg, server_subscribe_action, server_update_action, WindService};
use odin_adsb::{actor::AdsbActor,adsb_service::AdsbService, sbs::SbsConnector};
use odin_n5::{self, n5_service::N5Service, actor::N5Actor, live_connector::LiveN5Connector};
use odin_lookout::{self, actor::LookoutActor, lookout_service::LookoutService};
use odin_fires::{fire_service::FireService};
use odin_fems::{self, FemsStore, FemsStation, actor::FemsActor,service::FemsService};
use odin_landfire::{service::LandfireService,LandfireConfig};
use odin_elmfire::{self,ElmfireRun, ElmfireService, actor::{ElmfireActor,ElmfireActorMsg}};
use odin_nfdrs::{self, NfdrsActor, NfdrsService};
use odin_nexrad::{self, NexradConfig, actor::NexradActor, service::{NexradService, NexradWms}};
use odin_openmeteo::ids::ModelId;
use odin_common::{auth::{AuthConfig, AuthMethod}, report_config_error};
use odin_server::ServerConfig;


// note that odin_sentinel, odin_n5 and odin_adsb all require non-public data sources and hence are feature gated

run_actor_system!( actor_system => {
    odin_scrub::start_scrubber( odin_scrub::load_config("scrub.ron")?)?; // run cache cleanup background thread

    let pre_server = PreActorHandle::with_bounds( &actor_system, "server", server_channel_bounds());
    let pre_hrrr = PreActorHandle::new( &actor_system, "hrrr");

    let svc_list = SpaServiceList::new();

    //--- open the shared item store (SQLite db in the odin_share data dir)
    let shared_store = SharedStore::open( &odin_share::load_config( "shared_store.ron")?).await?;
    let svc_list = svc_list.add( build_service!( let shared_store = shared_store.clone() => ShareService::new( shared_store)));

    //--- add the geolayer service
    let svc_list = svc_list.add( build_service!( => GeoLayerService::new( &odin_geolayer::default_data_dir())));

    //--- add the historical fires service
    let svc_list = svc_list.add( build_service!(let svc = FireService::new(odin_fires::load_config("fires.ron")?)? => svc));

    //--- add the landfire service
    let svc_list = svc_list.add( build_service!( let svc = LandfireService::new(odin_landfire::load_config("landfire.ron")?) => svc));

    //--- spawn the NFDRS actor (fuel moisture and fire danger index grids)
    let hnfdrs = spawn_actor!( actor_system, "nfdrs",
        NfdrsActor::new(
            odin_nfdrs::load_config("nfdrs.ron")?,
            odin_openmeteo::load_config("openmeteo.ron")?,
            ModelId::ncep_hrrr_conus,                          // determines NFDRS grid resolution
            odin_landfire::load_config("lf_2025_conus.ron")?,  // GeoDs for slope class and fuel model of grid points
            odin_nfdrs::actor::server_update_action( pre_server.to_actor_handle()),
            odin_nfdrs::actor::server_remove_action( pre_server.to_actor_handle())
        )
    )?;
    let svc_list = svc_list.add( build_service!( let svc = NfdrsService::new( hnfdrs) => svc));

    //--- spawn FemsActor
    let fems_id = "fems";
    let hfems = spawn_actor!( actor_system, fems_id,
        FemsActor::new(
            odin_fems::load_config("fems.ron")?,
            odin_fems::actor::server_init_action( pre_server.to_actor_handle(), fems_id),
            odin_fems::actor::server_update_action( pre_server.to_actor_handle())
        )
    )?;
    let svc_list = svc_list.add( build_service!( => FemsService::new(  hfems)));

    //--- spawn the micro grid wind simulator
    let wxs: WxServiceList = vec_boxed![ HrrrService::new_basic( pre_hrrr.to_actor_handle()) ];
    let hwind = spawn_actor!( actor_system, "wind", WindActor::new(
        odin_wind::load_config("wind.ron")?,
        wxs,
        odin_wind::actor::server_subscribe_action( pre_server.to_actor_handle()),
        odin_wind::actor::server_update_action( pre_server.to_actor_handle())
    ))?;
    let svc_list = svc_list.add( build_service!( let hwind = hwind.clone() => WindService::new( hwind) ));

    //--- spawn the elmfire actor
    let hfire = spawn_actor!( actor_system, "elmfire",
        ElmfireActor::new(
            odin_elmfire::load_config("elmfire.ron")?,
            odin_elmfire::actor::server_update_action( pre_server.to_actor_handle()),
            odin_elmfire::actor::server_remove_action( pre_server.to_actor_handle())
        )
    )?;
    let svc_list = svc_list.add( build_service!( let svc = ElmfireService::new( hfire) => svc));

    //--- spawn the HRRR weather forecast importer
    let _hrrr = spawn_pre_actor!( actor_system, pre_hrrr, HrrrActor::with_statistic_schedules(
        odin_hrrr::load_config( "hrrr_conus-8.ron")?,
        data_action!( let hwind: ActorHandle<WindActorMsg> = hwind.clone() => |data: WxFileAvailable| {
            Ok( hwind.try_send_msg( data)? )
        })
    ).await? )?;

    //--- spawn the NEXRAD weather radar importer (subscribed station WMS layers and region mosaics)
    let nexrad_id = "nexrad";
    let nexrad_config: NexradConfig = odin_nexrad::load_config( "norcal_nexrad.ron")?;
    let nexrad_wms = NexradWms::new( &nexrad_config); // shared between the actor actions and the service
    let hnexrad = spawn_actor!( actor_system, nexrad_id, NexradActor::new(
        nexrad_config,
        odin_nexrad::actor::server_init_action( pre_server.to_actor_handle(), nexrad_id, nexrad_wms.clone()),
        odin_nexrad::actor::server_update_action( nexrad_wms.clone()),
        odin_nexrad::actor::server_send_action( pre_server.to_actor_handle())
    ))?;
    let svc_list = svc_list.add( build_service!( let hnexrad = hnexrad.clone(), let wms = nexrad_wms.clone() => NexradService::new( hnexrad, wms)));

    //--- spawn the GOES-R actors
    let goesr_sat_configs = vec![ "goes_18.ron", "goes_19.ron" ];
    let goesr_sats = spawn_goesr_hotspot_actors( &mut actor_system, pre_server.to_actor_handle(), &goesr_sat_configs, "fdcc")?;
    let goesr_geoclr = spawn_goesr_geoclr_actor( &mut actor_system, pre_server.to_actor_handle(), "geoclr", odin_goesr::load_config( "goesr_geoclr.ron")?)?;
    let goesr_glm = spawn_goesr_glm_actor( &mut actor_system, pre_server.to_actor_handle(), "glm", odin_goesr::load_config( "goesr_glm.ron")?)?;
    let svc_list = svc_list.add( build_service!( => GoesrService::new( goesr_sats).with_geoclr( goesr_geoclr).with_glm( goesr_glm)));

    //--- spawn the orbital satellite actors
    let region = odin_orbital::load_region_config( "conus.ron")?;
    let data = odin_orbital::load_config( "firms.ron")?;
    let orbital_sat_configs = vec![
        "noaa-21_viirs.ron", "noaa-20_viirs.ron",
        "landsat-8_oli.ron", "landsat-9_oli.ron",
        "sentinel-2a_msi.ron", "sentinel-2b_msi.ron", "sentinel-2c_msi.ron",
        "sentinel-3a_slstr.ron", "sentinel-3b_slstr.ron",
        //"otc-1.ron", "otc-2.ron", "otc-3.ron", "otc-4.ron", "otc-5.ron", "otc-6.ron", "otc-7.ron", "otc-8.ron",
    ];
    let mosaic_configs = vec![ // true color mosaics for Sentinel-2, Sentinel-3 (OLCI) and JPSS (VIIRS) overpasses
        odin_orbital::load_config( "sentinel-2_mosaic.ron")?,
        odin_orbital::load_config( "sentinel-3_mosaic.ron")?,
        odin_orbital::load_config( "jpss_mosaic.ron")?,
    ];
    let orbital_actors = spawn_orbital_actors( &mut actor_system, pre_server.to_actor_handle(), region, data, mosaic_configs, &orbital_sat_configs)?;
    let svc_list = orbital_actors.add_services( svc_list);

    //--- spawn LookoutActor (web cameras)
    let lookout_config: odin_lookout::LookoutConfig = odin_lookout::load_config("lookout.ron")?;
    if let Some(dem) = &lookout_config.dem && let Err(e) = dem.check() {
        report_config_error( format!("DEM {dem:?} of lookout.ron not usable (no viewsheds or server side view tracking): {e}"));
    }
    let lookout_dem = lookout_config.dem.clone(); // for server side viewpoint tracking and viewsheds
    let lookout_connectors = odin_lookout::create_connectors( &lookout_config);
    let hlookout = spawn_actor!( actor_system, "lookout", LookoutActor::new(
        lookout_config,
        lookout_connectors,
        odin_lookout::actor::server_send_action( pre_server.to_actor_handle())
    ))?;
    let svc_list = svc_list.add( build_service!( let dem = lookout_dem.clone() => LookoutService::new( hlookout, dem)));

    //--- spawn the sentinel actor
    #[cfg(feature="sentinel")]
    let svc_list = {
        let sentinel_id = "sentinel";
        let hsentinel = spawn_actor!( actor_system, sentinel_id, SentinelActor::new(
            PollConnector::new( odin_sentinel::load_config( "sentinel.ron")?)?,
            odin_sentinel::actor::server_init_action( pre_server.to_actor_handle(), sentinel_id),
            odin_sentinel::actor::server_update_action( pre_server.to_actor_handle())
        ))?;
        svc_list.add( build_service!( => SentinelService::new( hsentinel)))
    };

    //--- spawn N5Actor
    #[cfg(feature="n5")]
    let svc_list = {
        let n5_id = "n5";
        let hn5 = spawn_actor!( actor_system, n5_id, N5Actor::new(
            LiveN5Connector::new( odin_n5::load_config("n5.ron")?),
            odin_n5::actor::server_init_action( pre_server.to_actor_handle(), n5_id),
            odin_n5::actor::server_update_action( pre_server.to_actor_handle())
        ))?;
        svc_list.add( build_service!( => N5Service::new( hn5)))
    };

    //--- spawn the AdsbActor
    #[cfg(feature="adsb")]
    let svc_list = {
        let hadsb = spawn_actor!( actor_system, "adsb", AdsbActor::<SbsConnector,_>::new(
            odin_adsb::load_config("adsb.ron")?,
            odin_adsb::actor::server_update_action( pre_server.to_actor_handle())
        ))?;
        svc_list.add( build_service!( => AdsbService::new( vec![ hadsb])))
    };

    //--- finally spawn the server actor
    let _hserver = spawn_pre_actor!( actor_system, pre_server, SpaServer::new(
        configure_auth( odin_server::load_config("spa_server.ron")?),
        "live",
        svc_list
    ))?;

    Ok(())
});

/// default roles if spa_server.ron does not have an `auth` section
const DEFAULT_ROLES: &[&str] = &["viewer", "editor", "admin"];

/// user authentication is controlled by the `auth-passkey`, `auth-totp` and `auth-pw` features (default is none, i.e.
/// public access). The selected methods override the `methods` of the `auth` config section, all other auth settings
/// (roles, rp_id, session_ttl etc.) are taken from it. If there is no `auth` section we use defaults with DEFAULT_ROLES.
/// Without any auth feature an `auth` section in spa_server.ron is ignored
fn configure_auth (mut config: ServerConfig)->ServerConfig {
    let mut methods: Vec<AuthMethod> = Vec::new();
    #[cfg(feature="auth-passkey")] methods.push( AuthMethod::Passkey);
    #[cfg(feature="auth-totp")] methods.push( AuthMethod::Totp);
    #[cfg(feature="auth-pw")] methods.push( AuthMethod::Password);

    if methods.is_empty() {
        if config.auth.is_some() { println!("ignoring 'auth' section of spa_server.ron (built without auth-.. feature)"); }
        config.auth = None;
    } else {
        let mut auth = config.auth.take().unwrap_or_else( || AuthConfig::with_roles( DEFAULT_ROLES));
        auth.methods = methods;
        config.auth = Some(auth);
    }
    config
}
