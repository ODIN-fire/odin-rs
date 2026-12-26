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

//! conversion of HRRR `wind_profile` dataset files into [`odin_wx::profile::WindProfiles`].
//!
//! The NOMADS `filter_hrrr_2d.pl` (wrfsfc) product only contains a few isobaric levels: UGRD/VGRD at 1000, 925, 850,
//! 700, 500, 300 and 250mb, TMP/DPT at 1000-500mb and HGT at 1000, 850, 700 and 500mb. Missing geopotential heights
//! are estimated with the hypsometric equation (using the standard atmosphere lapse rate above 500mb where there is
//! no temperature). Missing temperatures are not estimated (NaN). For higher vertical resolution use Open-Meteo
//! (`odin_openmeteo::profile`), which provides the full 25hPa HRRR pressure level data.
//!
//! HRRR winds are grid relative (Lambert conformal), i.e. we have to rotate them into earth relative components.
//! The rotation angle is computed numerically from the grid geometry (no projection parameters required).

use std::path::Path;
use chrono::{DateTime, Utc};
use gdal::{Dataset, Metadata, spatial_ref::{AxisMappingStrategy, CoordTransform, SpatialRef}};

use odin_wx::profile::{
    ProfileLevel, ProfilePoint, WindProfiles, WindSample, hypsometric_thickness, isa_temperature_at, rh_from_dew_point
};
use crate::{errors::{Result, op_failed}, grid_rotation_angle, rotate_to_earth_relative};

/// GRIB level of a band
#[derive(Debug, Clone, Copy, PartialEq)]
enum GribLevel {
    Surface,
    AboveGround(f32), // m
    Isobaric(f32),    // hPa
}

fn parse_grib_level(short_name: &str) -> Option<GribLevel> {
    let (v, kind) = short_name.split_once('-')?;
    let v: f32 = v.parse().ok()?;
    match kind {
        "SFC" => Some(GribLevel::Surface),
        "HTGL" => Some(GribLevel::AboveGround(v)),
        "ISBL" => Some(GribLevel::Isobaric(v / 100.0)), // Pa -> hPa
        _ => None
    }
}

struct Band {
    element: String,
    level: GribLevel,
    data: Vec<f32>,
}

/// read a HRRR GRIB2 file that contains the `wind_profile` dataset fields into a single time step WindProfiles object.
/// The sample points are the native grid cell centers
pub fn read_wind_profile_file<P: AsRef<Path>>(path: P) -> Result<WindProfiles> {
    let path = path.as_ref();
    let ds = Dataset::open(path).map_err(|e| op_failed(format!("failed to open {path:?}: {e}")))?;
    let (nx, ny) = ds.raster_size();
    let np = nx * ny;

    //--- read all bands we know
    let mut bands: Vec<Band> = Vec::with_capacity(ds.raster_count());
    let mut valid_time: Option<i64> = None;

    for bi in 1..=ds.raster_count() {
        let band = ds.rasterband(bi).map_err(|e| op_failed(e))?;
        let element = band.metadata_item("GRIB_ELEMENT", "").unwrap_or_default();
        let Some(level) = band.metadata_item("GRIB_SHORT_NAME", "").and_then(|s| parse_grib_level(&s)) else { continue };
        if !matches!(element.as_str(), "UGRD" | "VGRD" | "HGT" | "TMP" | "DPT") { continue }

        if let Some(t) = band.metadata_item("GRIB_VALID_TIME", "").and_then(|s| s.trim().parse::<i64>().ok()) {
            if *valid_time.get_or_insert(t) != t { return Err(op_failed(format!("multiple valid times in {path:?}"))) }
        }

        let nodata = band.no_data_value();
        let mut data: Vec<f32> = band.read_band_as::<f32>().map_err(|e| op_failed(e))?.into_shape_and_vec().1;
        if let Some(nd) = nodata {
            data.iter_mut().for_each(|x| if *x as f64 == nd { *x = f32::NAN });
        }
        if data.len() != np { return Err(op_failed(format!("unexpected band size in {path:?}"))) }

        bands.push(Band { element, level, data });
    }

    let valid_time = valid_time.ok_or_else(|| op_failed(format!("no valid time in {path:?}")))?;
    let time = DateTime::<Utc>::from_timestamp(valid_time, 0).ok_or_else(|| op_failed("invalid valid time"))?;

    let find = |element: &str, level: GribLevel| bands.iter().find(|b| b.element == element && b.level == level).map(|b| &b.data);

    //--- the levels we have winds for (AGL ascending, isobaric descending pressure)
    let mut levels: Vec<GribLevel> = Vec::new();
    for b in &bands {
        if b.element == "UGRD" && matches!(b.level, GribLevel::AboveGround(_) | GribLevel::Isobaric(_))
           && find("VGRD", b.level).is_some() && !levels.contains(&b.level) {
            levels.push(b.level);
        }
    }
    levels.sort_by(|a, b| level_order(a).total_cmp(&level_order(b)));
    if levels.is_empty() { return Err(op_failed(format!("no wind levels in {path:?}"))) }

    //--- grid geometry: cell center lon/lat and grid-to-earth rotation angles
    let (points, angles) = grid_geometry(&ds, nx, ny)?;
    let sfc_hgt = find("HGT", GribLevel::Surface);
    let points: Vec<ProfilePoint> = points.into_iter().enumerate()
        .map(|(i, (lon, lat))| ProfilePoint::new(lon, lat, sfc_hgt.map(|h| h[i]).unwrap_or(f32::NAN)))
        .collect();

    //--- assemble samples
    let nl = levels.len();
    let mut data = vec![WindSample::MISSING; np * nl];

    for (li, level) in levels.iter().enumerate() {
        let ugrd = find("UGRD", *level).unwrap();
        let vgrd = find("VGRD", *level).unwrap();
        let tmp = find("TMP", *level);
        let dpt = find("DPT", *level);
        let hgt = find("HGT", *level);

        for pi in 0..np {
            let (sin_a, cos_a) = angles[pi];
            let (ug, vg) = (ugrd[pi], vgrd[pi]);
            let (u, v) = rotate_to_earth_relative( ug, vg, sin_a, cos_a);

            let t = tmp.map(|t| t[pi]).unwrap_or(f32::NAN);
            let rh = match dpt {
                Some(td) if t.is_finite() && td[pi].is_finite() => rh_from_dew_point(t as f64, td[pi] as f64) as f32,
                _ => f32::NAN
            };
            let z = match level {
                GribLevel::AboveGround(h) => points[pi].elev + h,
                _ => hgt.map(|z| z[pi]).unwrap_or(f32::NAN)
            };
            data[pi * nl + li] = WindSample { z, u, v, t, rh };
        }
    }

    //--- estimate missing isobaric heights from neighbors
    let isobaric: Vec<(usize, f32)> = levels.iter().enumerate()
        .filter_map(|(li, l)| if let GribLevel::Isobaric(p) = l { Some((li, *p)) } else { None })
        .collect();
    for pi in 0..np {
        fill_isobaric_heights(&mut data[pi * nl..(pi + 1) * nl], &isobaric);
    }

    let levels: Vec<ProfileLevel> = levels.iter().map(|l| match l {
        GribLevel::AboveGround(h) => ProfileLevel::AboveGround(*h),
        GribLevel::Isobaric(p) => ProfileLevel::Isobaric(*p),
        GribLevel::Surface => unreachable!()
    }).collect();

    Ok(WindProfiles::new("hrrr", "hrrr", levels, vec![time], points, data).map_err(|e| op_failed(e))?)
}

/// read and merge a set of single time step HRRR wind profile files (e.g. the forecast steps of one region)
pub fn read_wind_profile_files<P: AsRef<Path>>(paths: &[P]) -> Result<WindProfiles> {
    let steps = paths.iter().map(|p| read_wind_profile_file(p)).collect::<Result<Vec<_>>>()?;
    WindProfiles::from_time_steps(steps).map_err(|e| op_failed(e))
}

fn level_order(l: &GribLevel) -> f32 {
    match l {
        GribLevel::Surface => -1.0,
        GribLevel::AboveGround(h) => *h,
        GribLevel::Isobaric(p) => 1e5 - *p, // after all AGL levels, descending pressure
    }
}

/// fill missing isobaric heights of a single point profile using the hypsometric equation from the next lower
/// level with known height. If temperatures are missing they are extrapolated along the standard atmosphere lapse rate
/// (only used for the height estimate, sample temperatures stay NaN)
fn fill_isobaric_heights(prof: &mut [WindSample], isobaric: &[(usize, f32)]) {
    // isobaric is in descending pressure (ascending height) order
    for k in 1..isobaric.len() {
        let (li, p) = isobaric[k];
        if prof[li].z.is_finite() { continue }

        // the closest lower level with known height
        let Some(&(lb, pb)) = isobaric[..k].iter().rev().find(|(l, _)| prof[*l].z.is_finite()) else { continue };
        // the closest lower level with known temperature (for lapse rate extrapolation)
        let Some(&(lt, pt)) = isobaric[..=k].iter().rev().find(|(l, _)| prof[*l].t.is_finite()) else { continue };

        let t_ref = prof[lt].t as f64;
        let temp = |l: usize, q: f32| {
            if prof[l].t.is_finite() { prof[l].t as f64 } else { isa_temperature_at(t_ref, pt as f64, q as f64) }
        };
        let t_mean = (temp(lb, pb) + temp(li, p)) / 2.0;

        prof[li].z = prof[lb].z + hypsometric_thickness(t_mean, pb as f64, p as f64) as f32;
    }
}

/// compute cell center lon/lat and (sin,cos) of the angle between grid x-axis and true east for each grid cell
fn grid_geometry(ds: &Dataset, nx: usize, ny: usize) -> Result<(Vec<(f64, f64)>, Vec<(f32, f32)>)> {
    let gt = ds.geo_transform().map_err(|e| op_failed(e))?;
    let mut src_srs = ds.spatial_ref().map_err(|e| op_failed(e))?;
    src_srs.set_axis_mapping_strategy(AxisMappingStrategy::TraditionalGisOrder);
    let mut tgt_srs = SpatialRef::from_epsg(4326).map_err(|e| op_failed(e))?;
    tgt_srs.set_axis_mapping_strategy(AxisMappingStrategy::TraditionalGisOrder);
    let ct = CoordTransform::new(&src_srs, &tgt_srs).map_err(|e| op_failed(e))?;

    let np = nx * ny;
    let dx = gt[1] * 0.1; // small step along grid x-axis to determine local orientation
    let mut xs = Vec::with_capacity(2 * np);
    let mut ys = Vec::with_capacity(2 * np);
    for row in 0..ny {
        for col in 0..nx {
            let x = gt[0] + (col as f64 + 0.5) * gt[1] + (row as f64 + 0.5) * gt[2];
            let y = gt[3] + (col as f64 + 0.5) * gt[4] + (row as f64 + 0.5) * gt[5];
            xs.push(x); ys.push(y);
            xs.push(x + dx); ys.push(y);
        }
    }
    ct.transform_coords(&mut xs, &mut ys, &mut []).map_err(|e| op_failed(e))?;

    let mut points = Vec::with_capacity(np);
    let mut angles = Vec::with_capacity(np);
    for i in 0..np {
        let (lon0, lat0) = (xs[2 * i], ys[2 * i]);
        let (lon1, lat1) = (xs[2 * i + 1], ys[2 * i + 1]);
        points.push((lon0, lat0));
        angles.push( grid_rotation_angle( lon0, lat0, lon1, lat1)); // counter-clockwise angle of grid x-axis from true east
    }
    Ok((points, angles))
}
