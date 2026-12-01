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

//! general actor system settings. Since this config does not contain credentials it is loaded automatically
//! (on first use) from the fixed resource name [`ACTOR_CONFIG_FILE`], i.e. applications do not have to load it.
//! If there is no such config file the built-in defaults are used

use std::{sync::LazyLock, time::Duration};
use serde::{Deserialize, Serialize};
use odin_common::datetime::{deserialize_duration, serialize_duration};
use crate::load_config;

/// the fixed config resource name of the [`ActorConfig`]
pub const ACTOR_CONFIG_FILE: &str = "actor.ron";

#[derive(Debug,Clone,Serialize,Deserialize)]
#[serde(default)]
pub struct ActorConfig {
    /// default bounds of actor channels (used by `spawn_actor!(..)` and `PreActorHandle::new(..)` if no explicit
    /// bounds are given)
    pub channel_bounds: usize,

    /// default bounds of server actor channels (e.g. `SpaServer`), which receive messages from many actors and
    /// websocket connections
    pub server_channel_bounds: usize,

    /// max time to wait for actors to terminate after sending `_Terminate_` messages. Actors that are still running
    /// after this are aborted
    #[serde(serialize_with = "serialize_duration", deserialize_with = "deserialize_duration")]
    pub terminate_timeout: Duration,

    /// max time to wait for remaining (blocking) tasks when shutting down the runtime after the actor system has
    /// terminated. Blocking tasks (e.g. GDAL or file operations) cannot be aborted - after this timeout the
    /// process exits regardless
    #[serde(serialize_with = "serialize_duration", deserialize_with = "deserialize_duration")]
    pub shutdown_timeout: Duration,
}

impl Default for ActorConfig {
    fn default()->Self {
        ActorConfig {
            channel_bounds: 16,
            server_channel_bounds: 64,
            terminate_timeout: Duration::from_secs(5),
            shutdown_timeout: Duration::from_secs(5),
        }
    }
}

static ACTOR_CONFIG: LazyLock<ActorConfig> = LazyLock::new( || {
    match load_config::<ActorConfig>( ACTOR_CONFIG_FILE) {
        Ok(config) => config,
        Err(odin_build::OdinBuildError::ResourceNotFoundError(_)) => ActorConfig::default(), // optional config
        Err(e) => {
            let config = ActorConfig::default();
            odin_common::report_config_error( format!("invalid {ACTOR_CONFIG_FILE} ({e}), using defaults: {config:?}"));
            config
        }
    }
});

/// the (lazily loaded) actor config. Note this should only be called after the bin context is set
/// (`odin_build::set_bin_context!()`) since it determines where to look for the config file
pub fn actor_config ()->&'static ActorConfig { &ACTOR_CONFIG }

/// default channel bounds for actors from the [`ActorConfig`]
#[inline] pub fn default_channel_bounds ()->usize { actor_config().channel_bounds }

/// default channel bounds for server actors from the [`ActorConfig`]
#[inline] pub fn server_channel_bounds ()->usize { actor_config().server_channel_bounds }
