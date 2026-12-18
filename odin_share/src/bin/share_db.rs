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

//! command line tool to inspect and maintain shared item databases

use std::path::PathBuf;
use clap::{Parser, Subcommand};
use odin_share::{store::{SharedStore, SharedStoreConfig, Query, RawItem}, value::GeoBounds};

#[derive(Parser)]
#[command(about = "inspect and maintain ODIN shared item databases")]
struct Args {
    /// database file (default is the db of the `odin_share` shared_store.ron config)
    #[arg(long, short)]
    db: Option<PathBuf>,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// list keys and types of items matching optional key pattern
    List { pattern: Option<String> },
    /// print items matching query
    Query {
        pattern: Option<String>,
        /// type names
        #[arg(long, short)]
        types: Vec<String>,
        /// bounding box as "west,south,east,north" degrees
        #[arg(long, short)]
        bbox: Option<String>,
        #[arg(long, short)]
        limit: Option<usize>,
    },
    /// list child nodes of a key prefix
    Children { prefix: Option<String> },
    /// print item with given key
    Get { key: String },
    /// export items matching optional pattern into JSON file
    Export { file: PathBuf, pattern: Option<String> },
    /// import items from JSON file
    Import { file: PathBuf },
    /// remove items matching key pattern
    Remove { pattern: String },
}

fn query_for (pattern: &Option<String>)->Query {
    pattern.as_ref().map( |p| Query::key(p)).unwrap_or_default()
}

fn print_item (item: &RawItem) {
    println!("{}", serde_json::to_string_pretty( item).unwrap_or_default());
}

fn parse_bbox (s: &str)->anyhow::Result<GeoBounds> {
    let v: Vec<f64> = s.split(',').map( |e| e.trim().parse::<f64>()).collect::<Result<_,_>>()?;
    if v.len() != 4 { anyhow::bail!("bbox needs 4 values (west,south,east,north)") }
    Ok( GeoBounds::new( v[0], v[1], v[2], v[3]))
}

#[tokio::main]
async fn main ()->anyhow::Result<()> {
    let args = Args::parse();
    let config = match &args.db {
        Some(db) => SharedStoreConfig::with_db( db.clone()),
        None => match odin_share::load_config::<SharedStoreConfig>( "shared_store.ron") {
            Ok(config) => config,
            Err(e) => {
                odin_common::report_config_error( format!("failed to load odin_share/shared_store.ron: {e}, using defaults"));
                SharedStoreConfig::default()
            }
        }
    };
    let store = SharedStore::open( &config).await?;

    match &args.cmd {
        Cmd::List { pattern } => {
            for item in store.query_raw( &query_for( pattern)).await? {
                println!("{:<50} {}", item.key, item.item_type);
            }
        }
        Cmd::Query { pattern, types, bbox, limit } => {
            let mut query = query_for( pattern);
            query.types = types.clone();
            if let Some(bbox) = bbox { query.bbox = Some( parse_bbox( bbox)?) }
            query.limit = *limit;
            for item in store.query_raw( &query).await? { print_item( &item) }
        }
        Cmd::Children { prefix } => {
            for node in store.children( prefix.as_deref().unwrap_or("")).await? {
                let t = node.item_type.as_deref().unwrap_or("");
                println!("{:<50} {:>6}  {}", node.path, node.n_items, t);
            }
        }
        Cmd::Get { key } => {
            match store.get_raw( key).await? {
                Some(item) => print_item( &item),
                None => println!("no item '{key}'")
            }
        }
        Cmd::Export { file, pattern } => {
            let n = store.export_json( file, &query_for( pattern)).await?;
            println!("exported {n} items to {file:?}");
        }
        Cmd::Import { file } => {
            let n = store.import_json( file).await?;
            println!("imported {n} items from {file:?}");
        }
        Cmd::Remove { pattern } => {
            let n = store.remove_matching( &Query::key( pattern)).await?;
            println!("removed {n} items");
        }
    }
    Ok(())
}
