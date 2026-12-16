/*
 * Copyright 2026 Peter Mehlitz
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *     http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

//! an interactive fire simulation environment without the data import overhead of a full `odin_live`. It only provides
//! LANDFIRE fuel and vegetation data, NFDRS fire danger rating, ELMFIRE fire spread simulations and
//! ALERTWest web cameras

use odin_build;
use odin_scrub;
use odin_actor::prelude::*;
use odin_server::prelude::*;
use odin_share::prelude::*;
use odin_landfire::service::LandfireService;
use odin_nfdrs::{self, NfdrsActor, NfdrsService};
use odin_elmfire::{self, ElmfireService, actor::ElmfireActor};
use odin_lookout::{self, actor::LookoutActor, lookout_service::LookoutService};
use odin_openmeteo::{self, ids::ModelId};
use odin_common::{auth::{AuthConfig, AuthMethod}, report_config_error};
use odin_server::ServerConfig;

run_actor_system!( actor_system => {
    odin_scrub::start_scrubber( odin_scrub::load_config("scrub.ron")?)?; // run cache cleanup background thread

    let pre_server = PreActorHandle::with_bounds( &actor_system, "server", server_channel_bounds());

    let svc_list = SpaServiceList::new();

    //--- spawn the shared item store actor (shared data and messaging between users)
    let hstore = spawn_server_share_actor(&mut actor_system, "share", pre_server.to_actor_handle(), default_shared_items(), false)?;
    let svc_list = svc_list.add( build_service!( let hstore = hstore.clone() => ShareService::new( "odin_share_schema.js", hstore)));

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

    //--- spawn the elmfire actor
    let hfire = spawn_actor!( actor_system, "elmfire",
        ElmfireActor::new(
            odin_elmfire::load_config("elmfire.ron")?,
            odin_elmfire::actor::server_update_action( pre_server.to_actor_handle()),
            odin_elmfire::actor::server_remove_action( pre_server.to_actor_handle())
        )
    )?;
    let svc_list = svc_list.add( build_service!( let svc = ElmfireService::new( hfire) => svc));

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

    //--- finally spawn the server actor
    let _hserver = spawn_pre_actor!( actor_system, pre_server, SpaServer::new(
        configure_auth( odin_server::load_config("spa_server.ron")?),
        "live_fire",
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
    #[allow(unused_mut)] // only mutated if built with auth features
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
