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

//! client for the [Copernicus Data Space Ecosystem](https://dataspace.copernicus.eu) (CDSE).
//!
//! Catalog queries (OData `Products` endpoint) are anonymous, product downloads require an access token that is
//! obtained from the CDSE identity server with user credentials (free account), configured in `cdse.ron`:
//! ```text
//! CdseConfig(
//!     credentials: CdseCredentials( identity: "<user email>", password: "<password>" ),
//! )
//! ```
//! Access tokens are short lived (30min) and are automatically renewed with the refresh token (60min), or by logging
//! in again. Downloads use OData `Nodes` so that we only retrieve the files of a product we need (e.g. a few kB of a
//! Sentinel-3 FRP granule, or a few band files of an OLCI granule) instead of the whole (zipped) product.
//!
//! Note that credentials and tokens are never included in error messages or debug output.

use std::{fmt, time::Duration};
use chrono::{DateTime, Utc};
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;
use tokio::{sync::Mutex, time::{sleep, Instant}};
use crate::errors::{Result, OdinOrbitalError, op_failed};

/// public CDSE OData catalog (no credentials required)
pub const CDSE_ODATA_URL: &str = "https://catalogue.dataspace.copernicus.eu/odata/v1/Products";

/// CDSE OData download endpoint (requires access token)
pub const CDSE_DOWNLOAD_URL: &str = "https://download.dataspace.copernicus.eu/odata/v1/Products";

/// CDSE identity server (Keycloak) token endpoint
pub const CDSE_TOKEN_URL: &str = "https://identity.dataspace.copernicus.eu/auth/realms/CDSE/protocol/openid-connect/token";

/// the public client id for user credential (password grant) logins
pub const CDSE_CLIENT_ID: &str = "cdse-public";

/// how long before their expiration we renew tokens
const TOKEN_MARGIN: Duration = Duration::from_secs(60);

/// max number of catalog result pages we follow
const MAX_PAGES: usize = 100;

/// CDSE user credentials (free account)
#[derive(Clone,Deserialize)]
pub struct CdseCredentials {
    identity: String,
    password: String,
}

impl fmt::Debug for CdseCredentials {
    fn fmt (&self, f: &mut fmt::Formatter<'_>)->fmt::Result { write!( f, "CdseCredentials{{..}}") } // never show credentials
}

/// configuration of CDSE access (`cdse.ron`). Only `credentials` is required
#[derive(Debug,Clone,Deserialize)]
pub struct CdseConfig {
    pub credentials: CdseCredentials,

    /// OData catalog (product search) URL
    #[serde(default="default_catalog_url")]
    pub catalog_url: String,

    /// OData download URL
    #[serde(default="default_download_url")]
    pub download_url: String,

    /// identity server token URL
    #[serde(default="default_token_url")]
    pub token_url: String,

    /// client id for password grant logins
    #[serde(default="default_client_id")]
    pub client_id: String,

    /// max number of attempts for requests that fail with transient errors (network, 429 or 5xx status)
    #[serde(default="default_max_attempts")]
    pub max_attempts: usize,
}

fn default_catalog_url()->String { CDSE_ODATA_URL.to_string() }
fn default_download_url()->String { CDSE_DOWNLOAD_URL.to_string() }
fn default_token_url()->String { CDSE_TOKEN_URL.to_string() }
fn default_client_id()->String { CDSE_CLIENT_ID.to_string() }
fn default_max_attempts()->usize { 3 }

/// a product (e.g. a Sentinel-3 granule) of the CDSE catalog
#[derive(Debug,Clone,Deserialize)]
#[serde(rename_all="PascalCase")]
pub struct CdseProduct {
    pub id: String,
    pub name: String,
    pub content_date: CdseContentDate,
    #[serde(default)]
    pub publication_date: Option<DateTime<Utc>>,
}

impl CdseProduct {
    pub fn start (&self)->DateTime<Utc> { self.content_date.start }
    pub fn end (&self)->DateTime<Utc> { self.content_date.end }
}

/// sensing time interval of a product
#[derive(Debug,Clone,Deserialize)]
#[serde(rename_all="PascalCase")]
pub struct CdseContentDate {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

#[derive(Debug,Deserialize)]
struct ProductResponse {
    value: Vec<CdseProduct>,
    #[serde(rename="@odata.nextLink")] next_link: Option<String>,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
    refresh_token: Option<String>,
    refresh_expires_in: Option<u64>,
}

struct Token {
    access: String,
    access_expires: Instant,
    refresh: Option<String>,
    refresh_expires: Instant,
}

impl Token {
    fn from_response (resp: TokenResponse, now: Instant)->Self {
        Token {
            access: resp.access_token,
            access_expires: now + Duration::from_secs( resp.expires_in),
            refresh: resp.refresh_token,
            refresh_expires: now + Duration::from_secs( resp.refresh_expires_in.unwrap_or(0)),
        }
    }
}

/// a OData geography polygon for a lon/lat bbox \[west,south,east,north\]
pub fn odata_polygon (b: &[f64;4])->String {
    format!("geography'SRID=4326;POLYGON(({w} {s},{e} {s},{e} {n},{w} {n},{w} {s}))'", w=b[0], s=b[1], e=b[2], n=b[3])
}

/// a OData datetime literal
pub fn odata_datetime (d: &DateTime<Utc>)->String {
    d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// CDSE catalog and download client. This is meant to be shared (e.g. as `Arc<CdseClient>`) between all users of the
/// same CDSE account so that we only keep one session
pub struct CdseClient {
    config: CdseConfig,
    client: Client,
    token: Mutex<Option<Token>>,
}

impl CdseClient {
    /// create a new client. Note this does not log in yet (which happens with the first download), it only checks
    /// if the config has credentials
    pub fn new (config: CdseConfig)->Result<Self> {
        if config.credentials.identity.is_empty() || config.credentials.password.is_empty() {
            return Err( op_failed!("CDSE config has no credentials"))
        }
        Ok( CdseClient { config, client: Client::new(), token: Mutex::new(None) })
    }

    pub fn config (&self)->&CdseConfig { &self.config }

    //--- catalog

    /// get all catalog products matching the OData `filter`, ordered by sensing start time
    pub async fn query_products (&self, filter: &str)->Result<Vec<CdseProduct>> {
        let mut products = Vec::new();
        let req = self.client.get( &self.config.catalog_url).query( &[
            ("$filter", filter), ("$top", "1000"), ("$orderby", "ContentDate/Start asc"),
            ("$select", "Id,Name,ContentDate,PublicationDate")
        ]);
        let mut resp = self.get_catalog_page( req).await?;
        for _ in 0..MAX_PAGES {
            products.append( &mut resp.value);
            match resp.next_link.take() {
                Some(url) => resp = self.get_catalog_page( self.client.get( url)).await?,
                None => return Ok(products)
            }
        }
        Err( op_failed!("too many CDSE catalog result pages"))
    }

    async fn get_catalog_page (&self, req: reqwest::RequestBuilder)->Result<ProductResponse> {
        let resp = req.send().await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let msg = resp.text().await.unwrap_or_default();
            return Err( op_failed!("CDSE catalog query failed: {status} {}", msg.chars().take(200).collect::<String>()))
        }
        Ok( resp.json::<ProductResponse>().await? )
    }

    //--- downloads

    /// get the contents of a single file within a product (e.g. "FRP_MWIR1km_standard.nc"). Returns `None` if the
    /// product does not contain such a file
    pub async fn get_product_file (&self, product: &CdseProduct, file: &str)->Result<Option<Vec<u8>>> {
        self.get_node_file( &self.product_node_url( product), file).await
    }

    /// the URL of the root node (the SAFE directory) of a product, which can be used as a (string) product reference
    /// for [`get_node_file`](Self::get_node_file)
    pub fn product_node_url (&self, product: &CdseProduct)->String {
        format!("{}({})/Nodes({})", self.config.download_url, product.id, product.name)
    }

    /// get the contents of a file within a product node (see [`product_node_url`](Self::product_node_url)). Returns
    /// `None` if there is no such file
    pub async fn get_node_file (&self, node_url: &str, file: &str)->Result<Option<Vec<u8>>> {
        self.get_authorized( &format!("{node_url}/Nodes({file})/$value")).await
    }

    /// get the whole (zipped) product
    pub async fn get_product (&self, product: &CdseProduct)->Result<Option<Vec<u8>>> {
        let url = format!("{}({})/$value", self.config.download_url, product.id);
        self.get_authorized( &url).await
    }

    /// GET request with access token. We retry once with a new token if we get a 401 and retry transient failures
    /// (network errors, 429 and 5xx) up to `max_attempts` times. Returns `None` if the resource does not exist
    async fn get_authorized (&self, url: &str)->Result<Option<Vec<u8>>> {
        let max_attempts = self.config.max_attempts.max(1);
        let mut renewed = false;
        let mut attempt = 0;

        loop {
            attempt += 1;
            let token = self.access_token().await?;
            let err = match self.client.get( url).bearer_auth( &token).send().await {
                Ok(resp) => {
                    let status = resp.status();
                    if status.is_success() { return Ok( Some( resp.bytes().await?.to_vec())) }
                    if status == StatusCode::NOT_FOUND { return Ok(None) }
                    if status == StatusCode::UNAUTHORIZED && !renewed { // token might have been revoked - get a new one
                        renewed = true;
                        self.invalidate_token().await;
                        attempt -= 1;
                        continue
                    }
                    let msg = resp.text().await.unwrap_or_default();
                    let err = op_failed!("CDSE download of {url} failed: {status} {}", msg.chars().take(200).collect::<String>());
                    if !(status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error()) { return Err(err) }
                    err
                }
                Err(e) => op_failed!("CDSE download of {url} failed: {e}")
            };
            if attempt >= max_attempts { return Err(err) }
            sleep( Duration::from_secs( 1 << attempt)).await;
        }
    }

    //--- tokens

    async fn invalidate_token (&self) {
        if let Some(t) = self.token.lock().await.as_mut() { t.access_expires = Instant::now() }
    }

    /// get a valid access token, renewing it with the refresh token or by logging in if required
    async fn access_token (&self)->Result<String> {
        let mut guard = self.token.lock().await;
        let now = Instant::now();

        if let Some(t) = guard.as_ref() {
            if now + TOKEN_MARGIN < t.access_expires { return Ok( t.access.clone()) }

            if let Some(refresh) = &t.refresh {
                if now + TOKEN_MARGIN < t.refresh_expires {
                    match self.request_token( &[("grant_type","refresh_token"), ("refresh_token", refresh.as_str())]).await {
                        Ok(resp) => {
                            let t = Token::from_response( resp, now);
                            let access = t.access.clone();
                            *guard = Some(t);
                            return Ok(access)
                        }
                        Err(e) => eprintln!("CDSE token refresh failed ({e}), logging in again")
                    }
                }
            }
        }

        let creds = &self.config.credentials;
        let resp = self.request_token( &[("grant_type","password"), ("username", creds.identity.as_str()), ("password", creds.password.as_str())]).await?;
        let t = Token::from_response( resp, now);
        let access = t.access.clone();
        *guard = Some(t);
        Ok(access)
    }

    /// POST a token request. Note that error messages must not include the request body (credentials)
    async fn request_token (&self, params: &[(&str,&str)])->Result<TokenResponse> {
        // reqwest is built without the 'form' feature so we encode the body ourselves
        let mut url = Url::parse("http://localhost/").map_err( |e| op_failed!("{e}"))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair( "client_id", &self.config.client_id);
            for (k,v) in params { pairs.append_pair( k, v); }
        }
        let body = url.query().unwrap_or_default().to_string();

        let resp = self.client.post( &self.config.token_url)
            .header( reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body( body)
            .send().await
            .map_err( |e| op_failed!("CDSE token request failed: {}", e.without_url()))?;

        let status = resp.status();
        if !status.is_success() {
            // Keycloak error responses only contain an error code and description (e.g. "Invalid user credentials")
            let msg = resp.text().await.unwrap_or_default();
            return Err( op_failed!("CDSE token request failed: {status} {}", msg.chars().take(200).collect::<String>()))
        }
        Ok( resp.json::<TokenResponse>().await.map_err( |e| op_failed!("invalid CDSE token response: {}", e.without_url()))? )
    }
}
