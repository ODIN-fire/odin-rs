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


use std::fs;
use axum::{Router, extract::Request, http::Uri, middleware::{self, Next}, response::{Html, Response}, routing::get};
use tower_http::services::ServeDir;
use odin_common::define_cli;

define_cli!{ OPT [about="simple web server to serve target/doc contents"] =
    port: u16 [help="port to serve on (default 8080)", long, default_value="8080"],
    verbose: bool [help="verbose output", short, long],
    root: String [help="root directory (default target/doc)", long, default_value="target/doc"]
}

/// simple web server to serve target/doc contents on port 8080
/// start from repository root dir
///
/// browse documentation/slides with this instead of opening files if you want to use webrun from the displayed
/// content (otherwise it depends on the browser if it rejects cross origin requests from files)

#[tokio::main]
async fn main() {
    // files (and directories with an index.html) are served by ServeDir, other directories get a generated listing
    let mut app = Router::new().fallback_service( ServeDir::new( OPT.root.as_str()).fallback( get( list_dir)));
    if OPT.verbose { app = app.layer( middleware::from_fn( log_request)) }

    println!("serving {} on http://localhost:{}", OPT.root, OPT.port);
    println!("(terminate with ctrl-C)");

    match tokio::net::TcpListener::bind( ("127.0.0.1", OPT.port)).await {
        Ok(listener) => if let Err(e) = axum::serve( listener, app).await { eprintln!("server failed: {e}") }
        Err(e) => eprintln!("cannot bind to port {}: {e}", OPT.port)
    }
}

async fn log_request (req: Request, next: Next)->Response {
    let (method, path) = (req.method().clone(), req.uri().path().to_string());
    let res = next.run( req).await;
    println!("{} {} -> {}", method, path, res.status());
    res
}

async fn list_dir (uri: Uri)->Html<String> {
    let fps = uri.path();
    let p = format!("{}{}", OPT.root, fps);

    if let Ok(metadata) = fs::metadata(p.as_str()) {
        if metadata.is_dir() {
            let mut response = init_response(&fps);
            if let Ok(entries) = fs::read_dir(p.as_str()) {
                for entry in entries.flatten() {
                    let path_buf = entry.path();
                    let path = path_buf.as_path();

                    if let (Ok(metadata), Some(fname)) = (entry.metadata(), path.file_name().and_then(|f| f.to_str())) {
                        if metadata.is_file() {
                            if path.extension().is_some_and( |ext| ext == "html") {
                                add_link(&mut response, "📄️ ", &fps, &fname);
                            }
                        } else if metadata.is_dir() {
                            add_link(&mut response, "📁️ ", &fps, &fname);  // \u{1f4c1}
                        }
                    }
                }
            }
            finish_response(&mut response);
            Html(response)

        } else {
            Html( format!("can't access {}", p.as_str()))
        }
    } else {
        Html( format!("don't know about {}", p.as_str()))
    }
}

fn init_response (path: &str) -> String {
    let mut s = String::new();
    s.push_str("<html>\n");
    s.push_str("<body>\n");
    s.push_str("<h2>contents of directory: ");
    s.push_str(path);
    s.push_str("</h2>\n");
    s.push_str("<ul style=\"font-family:monospace;list-style-type:none;\">\n");
    s
}

fn add_link (response: &mut String, item_symbol: &str, path: &str, fname: &str) {
    response.push_str("<li>");
    response.push_str(item_symbol);
    response.push_str("<a href=\"");
    response.push_str(path);
    response.push('/');
    response.push_str(fname);
    response.push_str("\">");
    response.push_str(fname);
    response.push_str("</a></li>\n");
}

fn finish_response (response: &mut String) {
    response.push_str("</ul>\n");
    response.push_str("</body>\n");
    response.push_str("</html>");
}