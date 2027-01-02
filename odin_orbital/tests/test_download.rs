/*
 * Copyright 2026 Peter Mehlitz
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *    http://apache.org
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

//! tests for the retrying HTTP download helpers (with a local stand-in server)

use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};
use odin_build::TestDir;
use odin_orbital::{download_with_retry, MAX_ATTEMPTS};

const BODY: &[u8] = b"0123456789abcdef";

/// serve requests on a local port: the first `n_drop` connections are closed without response, the next `n_503`
/// get a 503, the remaining ones get a 200 (or 404 if `not_found`). Returns the base URL and the request counter
async fn start_server (n_drop: usize, n_503: usize, not_found: bool)->(String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind( "127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/TCI.jp2", listener.local_addr().unwrap());
    let count = Arc::new( AtomicUsize::new(0));
    let counter = count.clone();

    tokio::spawn( async move {
        loop {
            let Ok((mut sock,_)) = listener.accept().await else { break };
            let i = counter.fetch_add( 1, Ordering::SeqCst);
            let mut buf = [0u8; 2048];
            let _ = sock.read( &mut buf).await;
            if i < n_drop { drop( sock); continue }
            let resp: Vec<u8> = if i < n_drop + n_503 {
                b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_vec()
            } else if not_found {
                b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_vec()
            } else {
                let mut r = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", BODY.len()).into_bytes();
                r.extend_from_slice( BODY);
                r
            };
            let _ = sock.write_all( &resp).await;
            let _ = sock.shutdown().await;
        }
    });
    (url, count)
}

#[tokio::test]
async fn test_download_retry_after_errors () {
    let dir = TestDir::new( "test_download_retry");
    let path = dir.path().join( "tile_retry.src.tif");
    let (url, count) = start_server( 1, 1, false).await; // connection error, 503, then success

    let client = reqwest::Client::new();
    let len = download_with_retry( &client, &url, &path).await.unwrap();
    assert_eq!( len, BODY.len() as u64);
    assert_eq!( std::fs::read( &path).unwrap(), BODY);
    assert_eq!( count.load( Ordering::SeqCst), 3);
}

#[tokio::test]
async fn test_download_gives_up () {
    let dir = TestDir::new( "test_download_gives_up");
    let path = dir.path().join( "tile_fail.src.tif");
    let (url, count) = start_server( MAX_ATTEMPTS, 0, false).await; // only connection errors

    let client = reqwest::Client::new();
    assert!( download_with_retry( &client, &url, &path).await.is_err());
    assert_eq!( count.load( Ordering::SeqCst), MAX_ATTEMPTS);
    assert!( !path.exists());
}

#[tokio::test]
async fn test_download_no_retry_on_not_found () {
    let dir = TestDir::new( "test_download_not_found");
    let path = dir.path().join( "tile_404.src.tif");
    let (url, count) = start_server( 0, 0, true).await;

    let client = reqwest::Client::new();
    assert!( download_with_retry( &client, &url, &path).await.is_err());
    assert_eq!( count.load( Ordering::SeqCst), 1);
    assert!( !path.exists());
}
