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

//! tests for ActorConfig and bounded actor system termination

use std::time::{Duration, Instant};
use odin_actor::prelude::*;

#[test]
fn test_actor_config_file() {
    let path = concat!( env!("CARGO_MANIFEST_DIR"), "/configs/actor.ron");
    let config: ActorConfig = ron::de::from_bytes( &std::fs::read( path).unwrap()).unwrap();
    let defaults = ActorConfig::default();

    assert_eq!( config.channel_bounds, defaults.channel_bounds);
    assert_eq!( config.server_channel_bounds, defaults.server_channel_bounds);
    assert_eq!( config.terminate_timeout, Duration::from_secs(5));
    assert_eq!( config.shutdown_timeout, Duration::from_secs(5));
}

#[test]
fn test_partial_actor_config() {
    // missing fields use defaults
    let config: ActorConfig = ron::de::from_str( r#"ActorConfig( terminate_timeout: "2s")"#).unwrap();
    assert_eq!( config.terminate_timeout, Duration::from_secs(2));
    assert_eq!( config.channel_bounds, ActorConfig::default().channel_bounds);
}

//--- an actor that does not terminate since it blocks in its _Terminate_ handler

#[derive(Debug)] struct Hang;
define_actor_msg_set! { HangMsg = Hang }
struct HangActor;

impl_actor! { match msg for Actor<HangActor,HangMsg> as
    Hang => cont! {}
    _Terminate_ => stop! { sleep( Duration::from_secs(3600)).await; }
}

#[tokio::test]
async fn test_bounded_termination() {
    let mut actor_system = ActorSystem::new("test");
    let _h = spawn_actor!( actor_system, "hang", HangActor).unwrap();
    actor_system.start_all().await.unwrap();

    let t0 = Instant::now();
    let res = actor_system.terminate_and_wait( Duration::from_millis(200)).await;
    assert!( res.is_err()); // the actor did not terminate in time and was aborted
    assert!( t0.elapsed() < Duration::from_secs(2));
}
