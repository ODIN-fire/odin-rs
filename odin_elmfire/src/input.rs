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

use std::{path::{Path,PathBuf},collections::HashMap, time::Duration, str::FromStr, sync::Arc};
use tokio::time::sleep;
use uom::si::f64::{Angle, Length, Ratio, ThermodynamicTemperature};
use uom::si::{ratio::{ratio,percent}, length::{meter,kilometer,inch,foot}, angle::{degree}, velocity::{meter_per_second,mile_per_hour}, thermodynamic_temperature::{degree_celsius,degree_fahrenheit}};
use chrono::{DateTime, Timelike, Utc};
use interp::{interp_slice, InterpMode};
use reqwest::Client;
use ndarray::Array2;

use odin_common::{
    BoundingBox, arc,
    collections::Grid,
    datetime::{as_minutes, days, hours, is_between_inclusive, secs, short_utc_datetime_string},
    fs::{create_symlink, ensure_writable_dir, path_as_str, path_to_lossy_string, replace_env_var_path},
    fname::FilenameBuilder,
    geo::{GeoPoint,GeoRect},
    uom::{LengthF32, ToF64Quantity,VelocityF32},
    utm::{UtmPoint,UtmRect,geo_to_utm, try_get_xy_vecs}
};
use odin_fems::{self, FemsConfig, FemsStore, FemsStation, FemsStationKdTree};
use odin_nfdrs::{self, NfdrsConfig, NfdrsLocationClassification, NfdrsRecord, compute_nfdrs_recs, create_nfdrs_inputs, output_path, parse_nfdrs_records, run_nfdrs};
use odin_landfire::LANDFIRE_PIXEL_RESOLUTION;
use odin_gdal::{
    Crs, GeoGrid, Raster, WarpTarget, WriteOptions, read_raster, read_raster_info, replace_nodata_in_file, warp_file, write_raster,
    geods::{GeoDs, GeoDsImgType, GeoDsSrs},
    warp::ResampleAlg,
};
use odin_wind::{WindConfig, WnJob, get_wn_out_basename, run_wn, wn_output_path};
use odin_openmeteo::{
    HourlyLocationData, MAX_POINTS, OpenMeteoConfig,
    convert::{set_hrrr_metadata, wn_utm_grid_to_hrrr},
    dataset::{Fw21Data, MinimalSfcData}, get_forecast_url, get_time_step_range,
    grid::{GridAlgorithm, UtmGrid}, ids::ModelId, queries::{get_annual_precip, get_fw21_grid}
};
use crate::{CACHE_DIR, ElmfireConfig, ElmFire, Barrier, BarrierValue, fixed::FixedInput, WX_DT, errors::{OdinElmfireError,Result,op_failed}, get_utm_rect_around_point};


fn check_cache<F,T,E> (path: PathBuf, f:F) -> Result<()>
    where F: FnOnce(PathBuf)->std::result::Result<T,E>, OdinElmfireError: From<E>
{
    if path.is_file() {
        //println!("reusing {}", path_as_str(&path)?);
        Ok(())
    } else {
        //println!("creating {}", path_as_str(&path)?);
        f(path)?;
        Ok(())
    }
}

async fn check_cache_async<F,T,E> (path: PathBuf, f:F) -> Result<()>
    where F: AsyncFnOnce(PathBuf)->std::result::Result<T,E>, OdinElmfireError: From<E>
{
    if path.is_file() {
        //println!("reusing {}", path_as_str(&path)?);
        Ok(())
    } else {
        //println!("creating {}", path_as_str(&path)?);
        f(path).await?;
        Ok(())
    }
}

/* #region landfire grid ******************************************************************************************************/

/// the raster size (columns,rows) of the landfire grid for this simulation, which is the reference grid for all Elmfire inputs
fn lf_grid_size (ef: &ElmFire, config: &ElmfireConfig)->(usize,usize) {
    let bbox = &ef.utm_rect.bbox;
    let dpix = config.lf_res_m as f64;
    (((bbox.east - bbox.west) / dpix).round() as usize, ((bbox.north - bbox.south) / dpix).round() as usize)
}

/// the Elmfire inputs that are computed with their own resolution (wx_res_m for fixed and NFDRS based inputs,
/// wind_res_m for WindNinja output). Note that wind direction cannot be interpolated (0/360 discontinuity)
const COMPUTED_INPUTS: &[(&str,ResampleAlg)] = &[
    ("m1.tif", ResampleAlg::Cubic),
    ("m10.tif", ResampleAlg::Cubic),
    ("m100.tif", ResampleAlg::Cubic),
    ("lh.tif", ResampleAlg::Cubic),
    ("lw.tif", ResampleAlg::Cubic),
    ("ws.tif", ResampleAlg::Cubic),
    ("wd.tif", ResampleAlg::NearestNeighbour),
];

/// if config.uniform_res is set, resample all computed inputs (fuel moisture and wind) to the landfire grid since
/// current Elmfire builds do not handle different raster resolutions. This has to be called after all inputs are created
pub fn resample_computed_inputs (ef: &ElmFire, config: &ElmfireConfig)->Result<()> {
    if config.uniform_res {
        let dir = ef.dir.join("inputs");
        for (fname, alg) in COMPUTED_INPUTS {
            let path = dir.join(fname);
            if path.is_file() {
                resample_to_lf_grid( ef, config, &path, *alg)?;
            }
        }
    }
    Ok(())
}

/// resample the dataset at path (in place) to the landfire grid (UTM bbox and lf_res_m) of this simulation.
/// This is a no-op if the dataset already has the landfire grid size (e.g. if it was cached from a previous run).
/// Since this considerably increases file sizes we use (float predictor) compression
pub(crate) fn resample_to_lf_grid (ef: &ElmFire, config: &ElmfireConfig, path: &Path, alg: ResampleAlg)->Result<()> {
    let (xsize, ysize) = lf_grid_size( ef, config);
    let bbox = &ef.utm_rect.bbox;

    let grid = read_raster_info( path)?.grid;
    if (grid.width, grid.height) == (xsize, ysize) { return Ok(()) }

    let tgt = WarpTarget::new( Crs::Epsg( ef.utm_rect.epsg()))
        .with_bounds( bbox.west, bbox.south, bbox.east, bbox.north)
        .with_size( xsize, ysize)
        .with_resampling( alg.into())
        .with_copy_metadata(); // keep band metadata (e.g. time steps)
    let opts = WriteOptions::gtiff().with_predictor_value(3).with_tiles(256);
    warp_file( path, path, &tgt, &opts)?; // written to a temporary file that replaces path

    Ok(())
}

/* #endregion landfire grid */

/* #region internal ***********************************************************************************************************/

pub fn create_internal_input (ef: &ElmFire, config: &ElmfireConfig) -> Result<()> {
    let dir = ef.dir.join("inputs");
    let bbox = &ef.utm_rect.bbox;
    let (xsize, ysize) = lf_grid_size( ef, config);

    let adj0 = 1.0; // no initial adjustment
    let phi0 = 1.0; // no initial adjustment

    //--- set surface spread rate adjustment factors
    let path = dir.join("adj.tif");
    if !path.is_file() {
        write_const_grid( &path, ef.utm_rect.epsg(), bbox, xsize, ysize, &[ adj0 ])?;
    }

    //--- set initial phi - this is only for new ignitions, otherwise we have to compute its pixel values
    // (for ongoing fires: -1.0 for current fire front but burned area has to be used to modify fbfm40 (e.g. bare land) )
    let path = dir.join("phi.tif");
    if !path.is_file() {
        write_const_grid( &path, ef.utm_rect.epsg(), bbox, xsize, ysize, &[ phi0 ])?;
    }

    Ok(())
}

/// write a Float32 GeoTIFF (nodata -9999) for the UTM bbox with constant band values
fn write_const_grid<P: AsRef<Path>> (path: P, epsg: u32, bbox: &BoundingBox<f64>, xsize: usize, ysize: usize, band_vals: &[f64])->Result<()> {
    let grid = GeoGrid::north_up( bbox.west, bbox.north, (bbox.east - bbox.west) / xsize as f64, (bbox.north - bbox.south) / ysize as f64,
                                  xsize, ysize, Crs::Epsg(epsg));
    let bands: Vec<Vec<f32>> = band_vals.iter().map( |v| vec![*v as f32; xsize*ysize]).collect();
    write_raster( path, &Raster::from_bands( grid, bands, Some(-9999.0))?, &WriteOptions::gtiff().with_predictor())?;
    Ok(())
}

/* #endregion internal */

/* #region fixed input ****************************************************************************************************/

pub async fn create_fixed_input (ef: &ElmFire, config: &ElmfireConfig, fixed: &FixedInput) -> Result<()> {
    fixed.check()?;

    let dir = ef.dir.join("inputs");

    create_fixed_wind_input( ef, config, fixed, &dir).await?;
    create_fixed_fuel_moisture_input( ef, config, fixed, &dir)?;

    Ok(())
}

/// create the ws, wd tifs either directly from the fixed input values or from WindNinja output
async fn create_fixed_wind_input (ef: &ElmFire, config: &ElmfireConfig, fixed: &FixedInput, dir: &PathBuf) -> Result<()> {
    if ef.compute_wind { // use fixed input values to create WindNinja input and use WindNinja output as Elmfire input
        let wind_dir = dir.join("wn");
        ensure_writable_dir( &wind_dir)?;

        let wx_paths = create_fixed_wn_input_steps( ef, config, fixed, &wind_dir)?;
        run_wn_steps( ef, config, &wx_paths, &wind_dir, dir).await?

    } else {
        let bbox = &ef.utm_rect.bbox;
        let x_width = bbox.east - bbox.west;
        let y_height = bbox.north - bbox.south;
        let epsg = ef.utm_rect.epsg();
        let n_steps = (ef.n_hours+1) as usize;

        let dpix = config.wx_res_m as f64;
        let xsize = (x_width / dpix).round() as usize;
        let ysize = (y_height / dpix).round() as usize;

        let band_vals = FixedInput::hourly_values( &fixed.ws, n_steps, |v| v.get::<mile_per_hour>());
        write_const_grid( &dir.join("ws.tif"), epsg, bbox, xsize, ysize, &band_vals)?;

        let band_vals = FixedInput::hourly_values( &fixed.wd, n_steps, |v| v.degrees());
        write_const_grid( &dir.join("wd.tif"), epsg, bbox, xsize, ysize, &band_vals)?;
    }

    Ok(())
}

/// create the m1, m10, m100, lh, lw tifs from the fixed input values
fn create_fixed_fuel_moisture_input (ef: &ElmFire, config: &ElmfireConfig, fixed: &FixedInput, dir: &PathBuf) -> Result<()> {
    let bbox = &ef.utm_rect.bbox;
    let x_width = bbox.east - bbox.west;
    let y_height = bbox.north - bbox.south;
    let epsg = ef.utm_rect.epsg();
    let n_steps = (ef.n_hours+1) as usize;

    let dpix = config.wx_res_m as f64;
    let xsize = (x_width / dpix).round() as usize;
    let ysize = (y_height / dpix).round() as usize;

    let band_vals = FixedInput::hourly_values( &fixed.m1, n_steps, |v| v.get::<percent>());
    write_const_grid( &dir.join("m1.tif"), epsg, bbox, xsize, ysize, &band_vals)?;

    let band_vals = FixedInput::hourly_values( &fixed.m10, n_steps, |v| v.get::<percent>());
    write_const_grid( &dir.join("m10.tif"), epsg, bbox, xsize, ysize, &band_vals)?;

    let band_vals = FixedInput::hourly_values( &fixed.m100, n_steps, |v| v.get::<percent>());
    write_const_grid( &dir.join("m100.tif"), epsg, bbox, xsize, ysize, &band_vals)?;

    let band_vals = FixedInput::hourly_values( &fixed.lh, n_steps, |v| v.get::<percent>());
    write_const_grid( &dir.join("lh.tif"), epsg, bbox, xsize, ysize, &band_vals)?;

    let band_vals = FixedInput::hourly_values( &fixed.lw, n_steps, |v| v.get::<percent>());
    write_const_grid( &dir.join("lw.tif"), epsg, bbox, xsize, ysize, &band_vals)?;

    Ok(())
}

/// create HRRR conform WindNinja wx input tifs (one per hour) with const band values from the fixed input values
fn create_fixed_wn_input_steps (ef: &ElmFire, config: &ElmfireConfig, fixed: &FixedInput, wind_dir: &PathBuf)->Result<Vec<PathBuf>> {
    let n_steps = (ef.n_hours+1) as usize;

    let epsg = ef.utm_rect.epsg();

    // pad the bbox by one wx grid cell since WindNinja rejects wx input that does not fully cover the DEM
    let dpix = config.wx_res_m as f64;
    let bbox = &ef.utm_rect.bbox;
    let (w,s,e,n) = (bbox.west - dpix, bbox.south - dpix, bbox.east + dpix, bbox.north + dpix);
    let xsize = ((e - w) / dpix).round() as usize;
    let ysize = ((n - s) / dpix).round() as usize;

    let mut paths: Vec<PathBuf> = Vec::with_capacity(n_steps);
    for i in 0..n_steps {
        let date = ef.base_date + hours(i as u64);

        // last value is used if there are less values than hours. ws and wd are mandatory (see FixedInput::check()),
        // tcc and t2 are optional (0% and 0°F as before)
        let ws = FixedInput::value_at( &fixed.ws, i).ok_or( op_failed!("no fixed ws values"))?;
        let wd = FixedInput::value_at( &fixed.wd, i).ok_or( op_failed!("no fixed wd values"))?;
        let tcc = FixedInput::value_at( &fixed.tcc, i).unwrap_or( Ratio::new::<percent>(0.0));
        let t2 = FixedInput::value_at( &fixed.t2, i).unwrap_or( ThermodynamicTemperature::new::<degree_fahrenheit>(0.0));
        let path = wind_dir.join( FilenameBuilder::new().push_str( &ef.name).push_hmz_dtg( &date).push_str( &config.wx_model).finish( "tif"));

        // HRRR band order and units: TMP [C], TCDC [%], UGRD [m/s], VGRD [m/s]
        // wd is the meteorological direction the wind is coming from
        let spd = ws.get::<meter_per_second>();
        let u = -spd * wd.sin();
        let v = -spd * wd.cos();
        let band_vals = [ t2.get::<degree_celsius>(), tcc.get::<percent>(), u, v ];

        let grid = GeoGrid::north_up( w, n, (e - w) / xsize as f64, (n - s) / ysize as f64, xsize, ysize, Crs::Epsg(epsg));
        let bands: Vec<Vec<f32>> = band_vals.iter().map( |v| vec![*v as f32; xsize*ysize]).collect();
        let mut raster = Raster::from_bands( grid, bands, Some(-9999.0))?;
        set_hrrr_metadata( &mut raster, &date.timestamp().to_string())?;
        write_raster( &path, &raster, &WriteOptions::gtiff().with_predictor())?;

        paths.push( path);
    }

    Ok(paths)
}


/* #endregion  fixed input */

/* #region actual weather inputs (combined NFDRS and wind inputs) *********************************************************/

pub async fn create_wx_based_input (ef: &ElmFire, config: &ElmfireConfig)->Result<()> {
    let wx_config: OpenMeteoConfig = odin_openmeteo::load_config( &config.wx_config_name)?;
    let lf_src: GeoDs = odin_landfire::load_config( &config.lf_src_name)?;
    let nfdrs_config: NfdrsConfig = odin_nfdrs::load_config( &config.nfdrs_config_name)?;
    let nodata: f64 = -9999.0;

    let dir = ef.dir.join("inputs");
    let past_days = config.nfdrs_past_days; // we need some to predict 10/100 h DFM based on last weeks' weather
    let wx_model = ModelId::from_str( &config.wx_model)?;
    let wx_res = config.wx_res_m as f64;

    let start_date = ef.base_date - days( past_days as u64);
    let end_date = ef.base_date + hours( ef.n_hours as u64);
    let n_time_steps = ef.n_hours as usize + 1; // this is forecast-only (number of rasterbands for Elmfire input)

    let n2 = ((ef.utm_rect.width() / wx_res).ceil() as usize) / 2;  // number of grid points in each direction from center
    if (2*n2 + 1).pow(2) >= MAX_POINTS {
        return Err( op_failed!("too many grid points"))
    }

    // the cached weather data acquisition
    let fw21_grid = get_fw21_grid( &wx_config, wx_model, &dir, &ef.geo_center, Length::new::<meter>(wx_res), n2, n2, &start_date, &end_date).await?;
    let precip_grid = get_annual_precip( &wx_config, &dir, &fw21_grid, &ef.geo_center, &ef.base_date).await?;

    let (ny,nx) = fw21_grid.dim();
    let n_grid_points = nx * ny;
    let nodata: f32 = -9999.0;

    // the band data vecs we need for respective tif data sets (forecast only)
    let mut m1:   Vec<Array2<f32>> = vec![ Array2::from_elem( (ny,nx), nodata); n_time_steps];
    let mut m10:  Vec<Array2<f32>> = vec![ Array2::from_elem( (ny,nx), nodata); n_time_steps];
    let mut m100: Vec<Array2<f32>> = vec![ Array2::from_elem( (ny,nx), nodata); n_time_steps];
    let mut lh:   Vec<Array2<f32>> = vec![ Array2::from_elem( (ny,nx), nodata); n_time_steps];
    let mut lw:   Vec<Array2<f32>> = vec![ Array2::from_elem( (ny,nx), nodata); n_time_steps];
    let mut ws:   Vec<Array2<f32>> = vec![ Array2::from_elem( (ny,nx), nodata); n_time_steps];
    let mut wd:   Vec<Array2<f32>> = vec![ Array2::from_elem( (ny,nx), nodata); n_time_steps];

    for j in 0..ny {
        for i in 0..nx {
            let grid_point = (j,i); // ndarray uses row major = (row,col)
            let pos = fw21_grid.geo_pos_at( i, j)?; // we use (col,row)

            let loc_cls = NfdrsLocationClassification::for_location( &lf_src, &pos).await?;
            let annual_precip = precip_grid.at( i, j); // note this is (col,row)

            if let Some(fw21) = fw21_grid.at( i, j)? {  // note this is (col,row)
                let nfdrs_recs = compute_nfdrs_recs( &nfdrs_config, &pos, fw21, annual_precip, &loc_cls, wx_model, &ef.base_date).await?;

                for (k,rec) in nfdrs_recs.iter().enumerate() {
                    m1[k][grid_point] = rec.dfm_1h.get::<percent>() as f32;
                    m10[k][grid_point] = rec.dfm_10h.get::<percent>() as f32;
                    m100[k][grid_point] = rec.dfm_100h.get::<percent>() as f32;
                    lh[k][grid_point] = rec.lfm_herb.get::<percent>() as f32;
                    lw[k][grid_point] = rec.lfm_woody.get::<percent>() as f32;

                    ws[k][grid_point] = rec.wind_speed.get::<mile_per_hour>() as f32;
                    wd[k][grid_point] = rec.wind_azimuth.get::<degree>() as f32;
                }
            }
        }
    }

    // if we compute wind the wx-based ws/wd are only kept for reference - ws.tif and wd.tif are created from WindNinja output
    let (ws_fname, wd_fname) = if ef.compute_wind { ("ws_wx.tif", "wd_wx.tif") } else { ("ws.tif", "wd.tif") };

    {
        let bbox = &fw21_grid.utm_rect;
        let grid = GeoGrid::north_up( bbox.west, bbox.north, wx_res, wx_res, nx, ny, Crs::Epsg( fw21_grid.utm_rect.epsg()));
        let write = |path: PathBuf, bands: Vec<Array2<f32>>| -> Result<()> {
            let bands: Vec<Vec<f32>> = bands.into_iter().map( |a| a.into_raw_vec_and_offset().0).collect();
            Ok( write_raster( path, &Raster::from_bands( grid.clone(), bands, None)?, &WriteOptions::gtiff().with_predictor())? )
        };

        check_cache( dir.join("m1.tif"),   |path| write( path, m1))?;
        check_cache( dir.join("m10.tif"),  |path| write( path, m10))?;
        check_cache( dir.join("m100.tif"), |path| write( path, m100))?;
        check_cache( dir.join("lh.tif"),   |path| write( path, lh))?;
        check_cache( dir.join("lw.tif"),   |path| write( path, lw))?;
        check_cache( dir.join(ws_fname),   |path| write( path, ws))?;
        check_cache( dir.join(wd_fname),   |path| write( path, wd))?;
    }

    if ef.compute_wind {
        compute_wind( ef, config, &fw21_grid, &dir).await?;
    }

    Ok(())
}

/// use forecast data from fw21_grid plus already retrieved dir/dem.tif to compute micro grid wind with WindNinja
async fn compute_wind( ef: &ElmFire, config: &ElmfireConfig, fw21_grid: &UtmGrid<Fw21Data>, dir: &PathBuf) ->Result<()> {
    let wind_dir = dir.join("wn");
    ensure_writable_dir( &wind_dir)?;
    let n_steps = ef.n_hours as usize + 1;

    // extract HRRR conform DS for each hour from fw21_grid (note we don't need unique tif names since we place this into its own wind_dir)
    let wx_paths = wn_utm_grid_to_hrrr( &ef.name, &config.wx_model, &fw21_grid, &ef.base_date, n_steps, &wind_dir)?;

    run_wn_steps( ef, config, &wx_paths, &wind_dir, dir).await
}

/* #endregion actual weather inputs */

/* #region windninja support functions ****************************************************************************/

/// run WindNinja on the given (hourly) wx input paths and collect the huvw output into the ws.tif, wd.tif Elmfire inputs.
/// This does not care how the wx input paths were generated
async fn run_wn_steps (ef: &ElmFire, config: &ElmfireConfig, wx_paths: &[PathBuf], wind_dir: &PathBuf, dir: &PathBuf)->Result<()> {
    let wind_config: WindConfig = odin_wind::load_config( &config.wind_config_name)?;
    let n_steps = wx_paths.len();

    let dem_path = Arc::new( wind_dir.join( FilenameBuilder::new().push_str( &ef.name).finish( "tif")));
    create_symlink( Path::new("../dem.tif"), &dem_path.as_ref())?; // no need to copy

    let region = Arc::new(ef.name.clone());
    let wx_src = Arc::new( config.wx_model.clone());
    let mesh_res = config.wind_res_m as f64;

    // WindNinja uses the DEM tif to set the huvw output bbox so we should get it from there (wx input is a superset of this bbox)
    // the huvw size is not the same as the DEM though (which likely is of higher resolution) - we have to compute it
    let (west, south, east, north) = read_raster_info( dem_path.as_ref())?.grid.bounds();
    let bbox = BoundingBox::<f64>::new( west, south, east, north);

    let wn_out_basename = Arc::new( get_wn_out_basename( &ef.name, ef.base_date.clone(), &bbox, mesh_res, &config.wx_model));

    // the ws.tif, wd.tif rasters into which we collect the WindNinja huvw output (grid of the first huvw output)
    let mut ws_ds: Option<Raster<f32>> = None;
    let mut wd_ds: Option<Raster<f32>> = None;

    for (n, p) in wx_paths.iter().enumerate() {
        let date = ef.base_date + hours(n as u64);
        let huvw_path = wn_output_path( wind_dir, region.as_ref(), &date, mesh_res, wx_src.as_ref());

        let wn_job = WnJob {
            region: region.clone(),
            date: date,
            step: 0, // irrelevant in this context
            mesh_res: mesh_res, // should be multiple of lf_res_m
            wind_height: 10.0,
            wx_src: wx_src.clone(),
            wx_path: Arc::new(p.clone()),
            dem_path: dem_path.clone(),
            wn_out_basename: wn_out_basename.clone()
        };

        // this might take a moment but since this is not recurring and grids are rather small we await it here
        // TODO - we could refactor this into its own task to make sure we only execute one WindNinja child proc at a time
        run_wn( &wind_config.windninja_cmd, wind_dir, &wn_job).await?;

        process_wn_output( &huvw_path, n_steps, &mut ws_ds, &mut wd_ds)?;
    }

    let (ws_ds, wd_ds) = ws_ds.zip( wd_ds).ok_or( op_failed!("no WindNinja output"))?;
    write_raster( dir.join("ws.tif"), &ws_ds, &WriteOptions::gtiff().with_predictor())?;
    write_raster( dir.join("wd.tif"), &wd_ds, &WriteOptions::gtiff().with_predictor())?;
    Ok(())
}

/// add the speed and direction of the huvw output as new bands to ws_ds and wd_ds (which are created with the grid of the
/// first huvw output and a capacity of n_steps bands)
fn process_wn_output<P: AsRef<Path>> (huvw_path: P, n_steps: usize, ws_ds: &mut Option<Raster<f32>>, wd_ds: &mut Option<Raster<f32>>)->Result<()> {
    // NOTE - WindNinja huvw has a speed band but it is only horizontal. For fire spread we probably want to use the
    // 3D windspeed, i.e. we have to read u,v,w components and compute the speed ourselves
    let huvw_ds: Raster<f32> = read_raster( huvw_path, &[])?;
    let band = |name: &str| -> Result<&Vec<f32>> {
        let bi = (0..huvw_ds.n_bands()).find( |bi| huvw_ds.band_metadata_item( *bi, "name") == Some(name)).ok_or( op_failed!("no {name} band"))?;
        Ok( &huvw_ds.bands[bi] )
    };
    let (wn_u, wn_v, wn_w, wn_d) = (band("U")?, band("V")?, band("W")?, band("Direction")?);

    let len = wn_u.len();
    let mut ws: Vec<f32> = Vec::with_capacity(len);
    let mut wd: Vec<f32> = Vec::with_capacity(len);

    for i in 0..len {
        let spd = VelocityF32::new::<meter_per_second>( (wn_u[i].powi(2) + wn_v[i].powi(2) + wn_w[i].powi(2)).sqrt());
        ws.push(  spd.get::<mile_per_hour>());
        wd.push( wn_d[i])
    }

    // we use geo_transform and SRS from the WindNinja output
    let new_raster = || Raster { grid: huvw_ds.grid.clone(), bands: Vec::with_capacity( n_steps), band_info: Vec::new(), metadata: Vec::new() };
    ws_ds.get_or_insert_with( new_raster).push_band( ws, odin_gdal::BandInfo::new( None))?;
    wd_ds.get_or_insert_with( new_raster).push_band( wd, odin_gdal::BandInfo::new( None))?;

    Ok(())
}

/* #endregion windninja support functions */

/* #region landfire ***********************************************************************************************************/

pub async fn create_landfire_input (ef: &ElmFire, config: &ElmfireConfig)->Result<()> {
    let lf_src: GeoDs = odin_landfire::load_config( &config.lf_src_name)?;
    let lf_pixel_res = Length::new::<meter>( config.lf_res_m as f64);

    let dir = ef.dir.join("inputs");
    create_landfire_grids( &lf_src, &ef.utm_rect, lf_pixel_res, &dir).await?;

    Ok(())
}

pub async fn create_landfire_grids (lf_src: &GeoDs, utm_rect: &UtmRect, pixel_res: Length, dir: &PathBuf) -> Result<()> {
    let srs = GeoDsSrs::from_epsg( utm_rect.epsg()).ok_or( op_failed!("invalid UTM bbox coordinates") )?;
    let img_type = odin_gdal::geods::GeoDsImgType::TIF;
    let res = pixel_res.get::<meter>();

    // NOTE - these are i16 grids - Elmfire chokes if nodata is not a rounded value

    check_cache_async( dir.join("fbfm40.tif"), async |path|
        lf_src.get_res_file( "FBFM40", &utm_rect.bbox, srs, res, res, Some(NO_DATA), img_type, &path).await
    ).await?;

    check_cache_async( dir.join("cbd.tif"), async |path|
        lf_src.get_res_file( "CBD", &utm_rect.bbox, srs, res, res, Some(NO_DATA), img_type, &path).await
    ).await?;

    check_cache_async( dir.join("cbh.tif"), async |path|
        lf_src.get_res_file( "CBH", &utm_rect.bbox, srs, res, res, Some(NO_DATA), img_type, &path).await
    ).await?;

    check_cache_async( dir.join("cc.tif"), async |path|
        lf_src.get_res_file( "CC", &utm_rect.bbox, srs, res, res, Some(NO_DATA), img_type, &path).await
    ).await?;

    check_cache_async( dir.join("ch.tif"), async |path|
        lf_src.get_res_file( "CH", &utm_rect.bbox, srs, res, res, Some(NO_DATA), img_type, &path).await
    ).await?;

    // the topographic sources use nodata for open sea (and 0.0 for coastal waters). Since Elmfire and WindNinja get thrown
    // off by nodata values we replace them with physically meaningful values (sea level, flat surface) after retrieval

    check_cache_async( dir.join("dem.tif"), async |path| {
        lf_src.get_res_file( "Elev", &utm_rect.bbox, srs, res, res, Some(NO_DATA), img_type, &path).await?;
        replace_nodata_in_file( &path, 1, SEA_LEVEL_M)
    }).await?;

    check_cache_async( dir.join("slp.tif"), async |path| {
        lf_src.get_res_file( "SlpD", &utm_rect.bbox, srs, res, res, Some(NO_DATA), img_type, &path).await?;
        replace_nodata_in_file( &path, 1, FLAT_SLOPE)
    }).await?;

    check_cache_async( dir.join("asp.tif"), async |path| {
        lf_src.get_res_file( "Asp", &utm_rect.bbox, srs, res, res, Some(NO_DATA), img_type, &path).await?;
        replace_nodata_in_file( &path, 1, FLAT_ASPECT)
    }).await?;

    Ok(())
}

const NO_DATA: f64 = -9999.0;
const SEA_LEVEL_M: f64 = 0.0; // elevation [m]
const FLAT_SLOPE: f64 = 0.0;  // slope [deg]
const FLAT_ASPECT: f64 = -1.0; // Landfire aspect value for flat surfaces

/* #endregion landfire */

