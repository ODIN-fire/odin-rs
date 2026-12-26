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

use axum::{Router, extract::DefaultBodyLimit, routing::put};

use crate::ArcMxSrvOpts;
use crate::handlers;

/// max size of GPS JSON records we accept
const MAX_BODY_BYTES: usize = 512;

/// `PUT /gps` with a JSON `Gps` record as body
pub fn gps_route (server_opts: ArcMxSrvOpts) -> Router {
  Router::new()
    .route( "/gps", put( handlers::handle_gps))
    .layer( DefaultBodyLimit::max( MAX_BODY_BYTES))
    .with_state( server_opts)
}
