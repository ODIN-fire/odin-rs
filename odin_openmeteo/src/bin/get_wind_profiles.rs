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

use std::str::FromStr;
use anyhow::Result;
use chrono::Utc;

use odin_common::{define_cli, datetime::hours, geo::GeoRect};
use odin_wx::profile::WindProfiles;
use odin_openmeteo::{OpenMeteoConfig, ids::ModelId, load_config, profile::{WindProfileQuery, get_wind_profiles}};

define_cli! { ARGS [about="retrieve vertical wind profiles for a bounding box from Open-Meteo and print area mean profiles"] =
    config: String [help="filename of OpenMeteo config file", long, default_value="openmeteo.ron"],
    model: String [help="wx model to use", long, default_value="ncep_hrrr_conus"],
    hours: u64 [help="number of hours to retrieve (starting with the current hour)", long, default_value="2"],
    json: Option<String> [help="optional path to store WindProfiles as JSON", long],
    west: f64 [help="west longitude in degrees", allow_hyphen_values = true],
    south: f64 [help="south latitude in degrees", allow_hyphen_values = true],
    east: f64 [help="east longitude in degrees", allow_hyphen_values = true],
    north: f64 [help="north latitude in degrees", allow_hyphen_values = true]
}

#[tokio::main]
async fn main() -> Result<()> {
    odin_build::set_bin_context!();

    let config: OpenMeteoConfig = load_config(&ARGS.config)?;
    let model = ModelId::from_str(&ARGS.model)?;
    let bbox = GeoRect::from_wsen_degrees(ARGS.west, ARGS.south, ARGS.east, ARGS.north);
    let start = Utc::now();
    let end = start + hours(ARGS.hours);

    let query = WindProfileQuery::new(model, bbox, start, end);
    let wp = get_wind_profiles(&config, &query).await?;

    println!("{} points, {} levels, {} time steps", wp.n_points(), wp.n_levels(), wp.n_times());
    print_mean_profiles(&wp);

    if let Some(path) = &ARGS.json {
        std::fs::write(path, serde_json::to_string(&wp)?)?;
        println!("profiles saved to {path}");
    }
    Ok(())
}

fn print_mean_profiles(wp: &WindProfiles) {
    for (ti, t) in wp.times.iter().enumerate() {
        println!("\n{t}:");
        println!("  {:>8}  {:>7}  {:>6}  {:>5}  {:>6}  {:>4}", "level", "z[m]", "v[m/s]", "dir", "t[°C]", "rh");
        for (level, s) in wp.levels.iter().zip(wp.mean_profile(ti).iter()) {
            println!("  {:>8}  {:7.0}  {:6.1}  {:5.0}  {:6.1}  {:4.2}", level.to_string(), s.z, s.speed(), s.direction(), s.t, s.rh);
        }
    }
}
