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

mod models;
mod routes;
mod handlers;

use std::net::{SocketAddr, IpAddr, Ipv4Addr, Ipv6Addr};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use std::fs::File;
use std::cell::Cell;
use std::sync::Arc;
use tokio::sync::Mutex;
use axum::{extract::Request, middleware::{self, Next}, response::Response};
use odin_common::define_cli;


define_cli!{ ARGS [about="GPS location server"] =
    in_host: String [help="hostname", short, long],
    in_port: u16 [help="port", long, default_value="20002"],
    mc_ip: Option<String> [help="multicast IP address (e.g. 224.0.0.222 for LAN)", short, long],
    mc_port: u16 [help="multicast IP port", long, default_value="20022"],
    verbose: bool [help="run verbose", short, long],
    log_file: Option<String> [help="optional log file name", short, long]
}

/// what we pass into handlers to determine what to do with valid GPS packets received
pub struct SrvOpts {
    //--- multicast data
    pub mc_addr: Option<SockAddr>,
    pub mc_sock: Option<Socket>,
    
    pub verbose: bool,
  
    //--- log file
    pub log_file: Option<Cell<File>>,
}
  
pub type ArcMxSrvOpts = Arc<Mutex<SrvOpts>>;

#[tokio::main]
async fn main() {
    let srv = create_server_opts();

    if let Some(socket_addr) = get_gps_addr() {
        println!("listening on {:?}/gps", socket_addr);
        if srv.mc_addr.is_some() { println!("multicasting to {}:{}", ARGS.mc_ip.as_ref().unwrap(), ARGS.mc_port) }
        if let Some(ref log_file) = ARGS.log_file { println!("writing to log file: {}", log_file) }
        println!("terminate with Ctrl-C ..");

        let aso = Arc::new(Mutex::new(srv));
        let mut app = routes::gps_route(aso);
        if ARGS.verbose {
            println!("verbose logging enabled");
            app = app.layer( middleware::from_fn( log_request));
        }

        match tokio::net::TcpListener::bind( socket_addr).await {
            Ok(listener) => if let Err(e) = axum::serve( listener, app).await { eprintln!("server failed: {e}") }
            Err(e) => eprintln!("cannot bind to {socket_addr}: {e}")
        }
    }
}

async fn log_request (req: Request, next: Next)->Response {
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    let res = next.run( req).await;
    println!("{} {} -> {}", method, path, res.status());
    res
}

fn create_server_opts() -> SrvOpts {
    let sock_addr = get_mc_addr();

    let mc_addr = sock_addr.map( |addr| SockAddr::from(addr));
    let mc_sock = sock_addr.and_then( |ref addr| get_mc_socket(addr));

    let log_file = ARGS.log_file.as_ref().and_then( |ref path| get_log_file(path));

    SrvOpts {
        mc_addr: mc_addr,
        mc_sock: mc_sock,
        verbose: ARGS.verbose,
        log_file: log_file,
    }
}

fn get_mc_addr() -> Option<SocketAddr> {
    let ip_addr: Option<IpAddr> = ARGS.mc_ip.as_ref().and_then( |ref ip_spec| match ip_spec.parse::<IpAddr>() {
        Ok(addr) => {
          if addr.is_multicast() {
             Some(addr)
          } else {
             eprintln!("not a multicast address: {}", ip_spec);
             None
          }
        },
        Err(e) => {
            eprintln!("invalid multicast address: {}", e); 
            None 
        }
    });


    let port: u16 = ARGS.mc_port;

    ip_addr.map( |addr| SocketAddr::new(addr,port))
}

fn get_mc_socket(socket_addr: &SocketAddr) -> Option<Socket> {
    let domain = if socket_addr.is_ipv4() { Domain::IPV4 } else { Domain::IPV6 };
    let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP)).ok()?;
  
    //socket.set_read_timeout(Some(Duration::from_millis(100)))?;
    socket.set_reuse_port(true).ok()?;
  
    if socket_addr.is_ipv4() {
        socket.bind(&SockAddr::from(SocketAddr::new( Ipv4Addr::new(0, 0, 0, 0).into(), 0,))).ok()?;
    } else {
        socket.bind(&SockAddr::from(SocketAddr::new( Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0, 0).into(), 0,))).ok()?;
    }
  
    Some(socket)
}
  
fn get_log_file (path: &String) -> Option<Cell<File>> {
    match File::create(path) {
        Ok(file) => Some(Cell::new(file)),
        Err(e) => {
            eprintln!("failed to open log file: {}", e);
            None
        }
    }
}

fn get_gps_addr ()-> Option<SocketAddr> {
    let in_addr = format!("{}:{}", &ARGS.in_host, ARGS.in_port);
    match in_addr.parse::<SocketAddr>() {
        Ok(socket_addr) => Some(socket_addr),
        Err(e) => { eprintln!("invalid server address: {}", e); None }
    }
}