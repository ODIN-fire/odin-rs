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
//! odin_share provides a persistent (SQLite based) store for shared items (key/value pairs with optional comment and
//! owner) that can be accessed from Rust code and - through the [`share_service::ShareService`] - from browser clients.
//! The service also manages user roles that can publish messages and (sync) commands to subscribed users.
//!
//! - [`key`] - path keys and (glob) key patterns
//! - [`value`] - the supported value types and their geographic bounds
//! - [`store`] - the [`store::SharedStore`] itself
//! - [`share_service`] - the [`share_service::ShareService`] micro service

use odin_build::prelude::*;

pub mod prelude;
pub mod errors;
pub mod key;
pub mod value;
pub mod store;
pub mod share_service;

pub use tokio_rusqlite;
pub use rusqlite;

define_load_config!{}
define_load_asset!{}
