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

use std::process::Command;
use axum::{Router, body::Bytes, http::{HeaderValue, Method, StatusCode, header::CONTENT_TYPE}, routing::post};
use tower_http::cors::CorsLayer;
use odin_common::define_cli;


/// webrun - a simple http server that responds to http://localhost:303x/run POST requests with a body that
/// contains a OS command to run from a console. Start in a console with
///       `> webrun <console-no> [--base <port>]`
/// Terminate with ctrl-C
///
/// Used by slide presentations that run demos by including
///       <kbd>console x: prog arg...</kbd>
/// elements. Double clicking on those will send the respective POST to a already running webrun server.
///
/// This is native since we don't want to spawn another JVM for something that might not involve Java

const CLEAR_SCREEN: &str = "\u{001b}[2J\u{001b}[0;0H";
const RESET_STYLES: &str = "\u{001b}[0m";
const REVERSED: &str = "\u{001b}[7m";
//const RED: &str = "\u{001b}[31m";

define_cli!{ OPT [about="run command line programs received from POST requests"] =
    base_port: u16 [help="base port (default 4000", long, default_value_t=4000],
    console: u16 [help="console start number (default 1)", short, long, default_value_t=1],
    verbose: bool [help="verbose output", short, long]
}

static HOST: &str = "localhost";
static ORIGIN: &str = "http://localhost:8080";  // NOTE - this means we have to load the page through servedoc
static PATH: &str = "run";

#[tokio::main]
async fn main() {
  let port = OPT.base_port + OPT.console;

  let cors = CorsLayer::new()
    //.allow_origin( tower_http::cors::Any) // this would allow us to run slides from the file system but leaves webrun wide open
    .allow_origin( HeaderValue::from_static( ORIGIN))  // note this means we have to run slides through servedoc
    .allow_headers( [CONTENT_TYPE])
    .allow_methods( [Method::POST]);

  print_prompt();

  // POST /run {body: "<prog> <arg>.."}
  let app = Router::new().route( &format!("/{PATH}"), post( run_command)).layer( cors);

  match tokio::net::TcpListener::bind( ("127.0.0.1", port)).await {
    Ok(listener) => if let Err(e) = axum::serve( listener, app).await { eprintln!("server failed: {e}") }
    Err(e) => eprintln!("cannot bind to port {port}: {e}")
  }
}

async fn run_command (bytes: Bytes)->(StatusCode, &'static str) {
  let Ok(content) = std::str::from_utf8( &bytes[..]).map( |s| s.to_string()) else {
    return (StatusCode::BAD_REQUEST, "command is not valid utf-8")
  };
  println!("> {}", content);

  // the command runs in the console of this webrun instance, i.e. we wait for it to terminate before we respond
  let res = tokio::task::spawn_blocking( move || {
    let mut parts = content.split(" ");
    let prog = parts.next().unwrap_or_default();
    let args: Vec<&str> = parts.collect();
    Command::new(prog).args(args).status()
  }).await;

  print_prompt();
  match res {
    Ok(Ok(_status)) => (StatusCode::OK, "done"), // what we return to the client
    Ok(Err(e)) => { eprintln!("command failed to start: {e}"); (StatusCode::INTERNAL_SERVER_ERROR, "command failed to start") }
    Err(e) => { eprintln!("command task failed: {e}"); (StatusCode::INTERNAL_SERVER_ERROR, "command failed") }
  }
}

fn print_prompt () {
  print!("{}", CLEAR_SCREEN);
  if OPT.verbose {
    println!("{}{}console {} - waiting for POST command from {} on http://{}:{}/{} (terminate with ctrl-C)..{}", 
              RESET_STYLES,REVERSED, OPT.console, ORIGIN, HOST, OPT.base_port + OPT.console, PATH, RESET_STYLES);
    
  } else {
    println!("{}{}console {} - waiting for command..{}", RESET_STYLES,REVERSED, OPT.console, RESET_STYLES);
  }
}