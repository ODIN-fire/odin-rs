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

//! minimal client for [STAC](https://stacspec.org) API item searches (`POST <api>/search`), which we use to find the
//! data products (tiles) of satellite overpasses, e.g. from the Element84 Earth Search API that catalogs the
//! Sentinel-2 and Landsat data on AWS.
//!
//! We only support what we need: search by collections, bbox, datetime interval and (STAC API query extension)
//! property values, with automatic paging through `next` links

use std::collections::HashMap;
use chrono::{DateTime, SecondsFormat, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use odin_common::net::post_json_query;
use crate::errors::{Result, OdinOrbitalError, op_failed};

/// the maximum number of pages we retrieve for a single search (to avoid endless paging through server bugs)
const MAX_PAGES: usize = 100;

/// parameters of a STAC item search
#[derive(Debug, Clone, Serialize)]
pub struct StacSearch {
    pub collections: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbox: Option<[f64;4]>, // west, south, east, north in degrees
    pub datetime: String, // RFC 3339 interval "<start>/<end>"
    pub limit: usize, // page size
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<Value>, // STAC API query extension, e.g. {"platform": {"eq": "sentinel-2b"}}
}

impl StacSearch {
    pub fn new (collection: &str, bbox: Option<[f64;4]>, start: DateTime<Utc>, end: DateTime<Utc>)->Self {
        let datetime = format!("{}/{}", start.to_rfc3339_opts( SecondsFormat::Secs, true), end.to_rfc3339_opts( SecondsFormat::Secs, true));
        StacSearch { collections: vec![collection.to_string()], bbox, datetime, limit: 250, query: None }
    }

    /// add a "property == value" query constraint
    pub fn with_property_eq (mut self, property: &str, value: impl Into<Value>)->Self {
        let mut q = match self.query.take() { Some(Value::Object(m)) => m, _ => Map::new() };
        q.insert( property.to_string(), json!({ "eq": value.into() }));
        self.query = Some( Value::Object(q));
        self
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct StacAsset {
    pub href: String,
    #[serde(rename = "type")]
    pub media_type: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StacItem {
    pub id: String,
    pub collection: Option<String>,
    pub bbox: Option<[f64;4]>,
    pub properties: Map<String,Value>,
    #[serde(default)]
    pub assets: HashMap<String,StacAsset>,
}

impl StacItem {
    /// the (nominal) acquisition time of the item
    pub fn datetime (&self)->Option<DateTime<Utc>> {
        self.properties.get("datetime").and_then( |v| v.as_str())
            .and_then( |s| DateTime::parse_from_rfc3339( s).ok()).map( |d| d.with_timezone( &Utc))
    }

    pub fn property_str (&self, key: &str)->Option<&str> {
        self.properties.get( key).and_then( |v| v.as_str())
    }

    pub fn property_f64 (&self, key: &str)->Option<f64> {
        self.properties.get( key).and_then( |v| v.as_f64())
    }

    pub fn asset_href (&self, key: &str)->Option<&str> {
        self.assets.get( key).map( |a| a.href.as_str())
    }
}

#[derive(Debug, Deserialize)]
struct StacLink {
    rel: String,
    href: String,
    method: Option<String>,
    body: Option<Value>,
    #[serde(default)]
    merge: bool,
}

#[derive(Debug, Deserialize)]
struct StacItemCollection {
    features: Vec<StacItem>,
    #[serde(default)]
    links: Vec<StacLink>,
}

/// search the STAC API at `api_url` (e.g. "https://earth-search.aws.element84.com/v1") and return all matching items
pub async fn search_items (client: &Client, api_url: &str, search: &StacSearch)->Result<Vec<StacItem>> {
    let mut url = format!("{}/search", api_url.trim_end_matches('/'));
    let mut body: Value = serde_json::to_value( search).map_err( |e| op_failed!("invalid STAC search: {e}"))?;
    let mut items: Vec<StacItem> = Vec::new();

    for _ in 0..MAX_PAGES {
        let page: StacItemCollection = post_json_query( client, &url, &body).await?;
        items.extend( page.features);

        match page.links.into_iter().find( |l| l.rel == "next") {
            Some(next) => {
                if let Some(m) = &next.method {
                    if !m.eq_ignore_ascii_case("POST") { return Err( op_failed!("unsupported STAC next link method {m}")) }
                }
                url = next.href;
                if let Some(next_body) = next.body {
                    if next.merge { // merge the next body into our current one
                        if let (Value::Object(b), Value::Object(nb)) = (&mut body, next_body) { b.extend( nb) }
                    } else {
                        body = next_body;
                    }
                }
            }
            None => return Ok(items)
        }
    }

    Err( op_failed!("too many STAC result pages for {url}"))
}
