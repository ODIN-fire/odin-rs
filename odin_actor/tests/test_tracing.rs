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

//! tests for ODIN_TRACE based tracing initialization. Since the global subscriber can only be set once per process
//! this file contains only one test that changes the environment

use odin_actor::{init_tracing, parse_trace_spec, TRACE_ENV};

#[test]
fn test_parse_trace_spec() {
    assert_eq!( parse_trace_spec( "log"), (true, false));
    assert_eq!( parse_trace_spec( "console"), (false, true));
    assert_eq!( parse_trace_spec( "log, console"), (true, true));
    assert_eq!( parse_trace_spec( "console,log"), (true, true));
    assert_eq!( parse_trace_spec( "1"), (true, false)); // old ODIN_TRACE usage
    assert_eq!( parse_trace_spec( ""), (true, false));
}

#[test]
fn test_init_tracing() {
    // without ODIN_TRACE no subscriber is installed. Note init_tracing() only acts on its first call
    unsafe { std::env::remove_var( TRACE_ENV) }
    assert!( !tracing::dispatcher::has_been_set());

    unsafe { std::env::set_var( TRACE_ENV, "log") }
    init_tracing();
    assert!( tracing::dispatcher::has_been_set());
    tracing::info!("tracing initialized"); // has to show up with --nocapture

    init_tracing(); // idempotent - no "already set" error
}
