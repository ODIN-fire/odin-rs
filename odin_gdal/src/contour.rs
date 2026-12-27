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
use std::ffi::{CString,CStr};
use std::path::{Path, PathBuf};
use std::fs;
use std::ptr::{null, null_mut};
use gdal::Dataset;
use gdal::cpl::CslStringList;
use gdal::spatial_ref::SpatialRef;
use gdal_sys::{GDALProgressFunc, GDALTermProgress};
use gdal_sys::OGRFieldType::OFTInteger;
use gdal_sys::{GDALDatasetH, OGRDataSourceH, GDALContourGenerateEx, CSLConstList, GDALGetRasterBand, OGR_DS_CreateLayer, OGRLayerH, OGRwkbGeometryType, OGR_L_GetLayerDefn};
use libc::{c_double, c_int, c_uint};
use crate::get_driver_name_for_filename;
use crate::errors::{Result, last_gdal_error, misc_error, OdinGdalError, reset_last_gdal_error};

pub struct ContourBuilder <'a> {
    src_ds: &'a Dataset,
    tgt_filename: CString,
    band_no: Option<c_int>,
    src_band: Option<gdal_sys::GDALRasterBandH>,
    tgt_layer_name: CString,
    field_id_index: Option<c_int>,
    interval: Option<c_double>,
    fixed_levels: Option<Vec<c_double>>,
    attr_min_name: Option<CString>,
    attr_min_id: Option<c_int>,
    attr_max_name: Option<CString>,
    attr_max_id: Option<c_int>,
    attr_name: Option<CString>,
    attr_id: Option<c_int>,
    polygonize: bool,
    three_d: bool,
    quiet: bool,
}

impl <'a> ContourBuilder<'a> {
    pub fn new <P: AsRef<Path>>(src_ds: &'a Dataset, tgt: P) -> Result<ContourBuilder<'a>> {
        let path = tgt.as_ref();
        let tgt_str = path.to_str().ok_or(OdinGdalError::InvalidFileName(path.display().to_string()))?;
        let tgt_filename = CString::new(tgt_str)?;
        let tgt_layer_name = CString::new("contour")?;

        Ok(ContourBuilder {
            src_ds: src_ds,
            tgt_filename: tgt_filename,
            band_no: None,
            src_band: None,
            tgt_layer_name : tgt_layer_name,
            field_id_index: None,
            interval: None,
            fixed_levels: None,
            attr_min_name: None,
            attr_min_id: None,
            attr_max_name: None,
            attr_max_id: None,
            attr_name: None,
            attr_id: None,
            polygonize: false,
            three_d: false,
            quiet: false
        })
    }

    pub fn set_band (&mut self, band: i32) -> &mut ContourBuilder<'a> {
        unsafe {
            self.band_no = Some(band);
            self.src_band = Some(GDALGetRasterBand(self.src_ds.c_dataset(), band));
            self
        }
    }

    pub fn set_interval (&mut self, interval: f64) -> &mut ContourBuilder<'a>  {
        self.interval = Some(interval as c_double);
        self
    }

    // this will override any set_interval() call
    pub fn set_fixed_levels (&mut self, levels: &[f64]) -> &mut ContourBuilder<'a> {
        let vs: Vec<c_double> = levels.iter().map( |v| *v as c_double ).collect();
        self.fixed_levels = Some(vs);
        self
    }

    pub fn set_poly (&mut self) -> &mut ContourBuilder<'a> {
        self.polygonize = true;
        self
    }

    pub fn set_quiet (&mut self) -> &mut ContourBuilder<'a> {
        self.quiet = true;
        self
    }

    pub fn set_tgt_layer_name(&mut self, name: &str) -> Result<&mut ContourBuilder<'a>>  {
        self.tgt_layer_name = CString::new(name)?;
        Ok(self)
    }

    pub fn set_3_d(&mut self) -> &mut ContourBuilder<'a>  {
        self.three_d = true;
        self
    }

    pub fn set_attr_name (&mut self, name: &str) -> Result<&mut ContourBuilder<'a>>  {
        self.attr_name = Some(CString::new(name)?);
        Ok(self)
    }

    pub fn set_attr_min_name(&mut self, name: &str) -> Result<&mut ContourBuilder<'a>>  {
        self.attr_min_name = Some(CString::new(name)?);
        Ok(self)
    }


    pub fn set_attr_max_name (&mut self, name: &str) -> Result<&mut ContourBuilder<'a>>  {
        self.attr_max_name = Some(CString::new(name)?);
        Ok(self)
    }

    fn create_tgt_ds (& self) -> Result<OGRDataSourceH> { // split into create tgt_dataset and create tgt_layer - can close dataset after?
        unsafe{
            // create target dataset
            // 1. get driver from file
            let tgt_format: &str = if let Some(driver_name) = get_driver_name_for_filename(self.tgt_filename.as_c_str().to_str().unwrap()) { // self.tgt_filename checked during new
                driver_name
            } else {
                "GeoJSON" // our last fallback
            };
            let c_tgt_format = CString::new(tgt_format)?;
            let c_driver = gdal_sys::GDALGetDriverByName(c_tgt_format.as_ptr());
            if c_driver == null_mut() {
                return Err(misc_error(format!("unknown output format {:?}", c_tgt_format)))
            }
            // 2. create data source (input driver, filename) - OGR_Dr_CreateDataSource
            let tgt_ds = gdal_sys::OGR_Dr_CreateDataSource(c_driver, self.tgt_filename.as_ptr(), null_mut());
            Ok(tgt_ds)
        }

    }

    fn create_tgt_layer(&mut self, tgt_ds: OGRDataSourceH) -> Result<OGRLayerH> {
        unsafe{
            // create target layer
            // 1. create destination layer (hlayer) - add elevation attributes if needed - OGR_DS_CreateLayer
            let srs = gdal_sys::GDALGetSpatialRef(self.src_ds.c_dataset()); // get srs from src
            let poly_type = if self.polygonize { // get polygon type
                if self.three_d {
                    OGRwkbGeometryType::wkbMultiPolygon25D
                } else {
                    OGRwkbGeometryType::wkbMultiPolygon
                }
            } else {
                if self.three_d {
                    OGRwkbGeometryType::wkbLineString25D
                } else {
                    OGRwkbGeometryType::wkbLineString
                }
            };

            let tgt_layer = OGR_DS_CreateLayer(tgt_ds, self.tgt_layer_name.as_ptr(), srs, poly_type, null_mut());

            // 2. create elevation attribute - check for conflicts with polygonize
            if self.polygonize {
                if self.attr_name.is_some(){
                    self.attr_name = None;
                    return Err(OdinGdalError::MiscError("-a is ignored in polygonal contouring mode. use -amin/-amax instead.".to_string()))
                }
            } else {
                if self.attr_max_name.is_some() || self.attr_min_name.is_some() {
                    self.attr_max_name = None;
                    self.attr_min_name = None;
                    return Err(OdinGdalError::MiscError("-amin/-amax is ignored in line contouring mode. use -a instead.".to_string()))
                }
            }
            if let Some(name) = &self.attr_name {
                self.create_elev_attr(name.clone(), tgt_layer);
                self.attr_id = Some(gdal_sys::OGR_FD_GetFieldIndex(OGR_L_GetLayerDefn(tgt_layer), name.clone().as_ptr()));
            }
            if let Some(min_name) = &self.attr_min_name {
                self.create_elev_attr(min_name.clone(), tgt_layer);
                self.attr_min_id = Some(gdal_sys::OGR_FD_GetFieldIndex(OGR_L_GetLayerDefn(tgt_layer), min_name.clone().as_ptr()));
            }
            if let Some(max_name) = &self.attr_max_name {
                self.create_elev_attr(max_name.clone(), tgt_layer);
                self.attr_max_id = Some(gdal_sys::OGR_FD_GetFieldIndex(OGR_L_GetLayerDefn(tgt_layer), max_name.clone().as_ptr()));
            }

            // 3. add id field - needs to be after elevation to work? original cpp has it before
            let id = CString::new("ID")?;
            let h_fld = gdal_sys::OGR_Fld_Create(id.as_ptr(), OFTInteger);
            gdal_sys::OGR_Fld_SetWidth(h_fld, 8);
            gdal_sys::OGR_L_CreateField(tgt_layer, h_fld, 0);
            gdal_sys::OGR_Fld_Destroy(h_fld);
            self.field_id_index =  Some(gdal_sys::OGR_FD_GetFieldIndex(OGR_L_GetLayerDefn(tgt_layer), id.as_ptr()));

            Ok(tgt_layer)
        }
    }

    fn create_elev_attr(&self, attr:  CString, tgt_layer: OGRLayerH) -> Result<()>{
        unsafe{
            let new_fld = gdal_sys::OGR_Fld_Create(attr.as_ptr(), gdal_sys::OGRFieldType::OFTReal);
            let field_err = gdal_sys::OGR_L_CreateField(tgt_layer, new_fld, 0);
            gdal_sys::OGR_Fld_Destroy(new_fld);
            if (field_err == gdal_sys::OGRErr::OGRERR_FAILURE){
                return Err(OdinGdalError::MiscError("error creating elevation field in target".to_string()));
            }
        }
        Ok(())
    }

    pub fn exec(&mut self)-> Result<()> {
        let tgt_ds = self.create_tgt_ds()?;
        let tgt_layer = self.create_tgt_layer(tgt_ds)?;
        let options = self.build_options()?;
        self.contour(tgt_layer, tgt_ds, options)
    }

    fn contour(&self, tgt_layer: OGRLayerH, tgt_ds: OGRDataSourceH, options: CslStringList) -> Result<()> {
        unsafe {
            reset_last_gdal_error();
            // invoke
            let band = if let Some(src_band) = self.src_band {
                src_band
            } else {
                return Err(OdinGdalError::MiscError("error: no source band set for contour operations".to_string()))
            };

            let progress_fn: GDALProgressFunc = if self.quiet { None } else { Some(GDALTermProgress) };

            let c_contour_op = gdal_sys::GDALContourGenerateEx(band, tgt_layer, options.as_ptr(), progress_fn, null_mut());
            // destroy
            if c_contour_op == gdal_sys::CPLErr::CE_None {
                gdal_sys::GDALFlushCache(tgt_ds); // close target
                gdal_sys::GDALFlushCache(self.src_ds.c_dataset()); // close source
                Ok(())
            } else {
                Err(last_gdal_error())
            }
        }
    }

    fn build_options(&self) -> Result<CslStringList> {
        unsafe {
            let mut options = CslStringList::new();
            if let Some(attr_id) = self.attr_id {
                options.add_string(&format!("ELEV_FIELD={:?}", attr_id).to_string());
            }
            if let Some(attr_max_id) = self.attr_max_id{
                options.add_string(&format!("ELEV_FIELD_MAX={:?}", attr_max_id).to_string());
            }
            if let Some(attr_min_id) = self.attr_min_id{
                options.add_string(&format!("ELEV_FIELD_MIN={:?}", attr_min_id).to_string());
            }
            if self.polygonize {
                options.add_string("POLYGONIZE=YES");
            }
            options.add_string(&format!("ID_FIELD={:?}", self.field_id_index.unwrap()).to_string());

            if let Some(fixed_levels) = &self.fixed_levels {
                let list = fixed_levels.iter().map(|v| v.to_string()).collect::<Vec<String>>().join(",");
                options.add_string( &format!("FIXED_LEVELS={}", list));
            } else {
                if let Some(interval) = self.interval{
                    options.add_string(&format!("LEVEL_INTERVAL={}", interval).to_string());
                } else {
                    return Err(OdinGdalError::MiscError("no fixed levels or interval set for contour generation".to_string()))
                }
            };
            Ok(options)
        }
    }
}

pub fn to_interval_geo_json<P: AsRef<Path>> (ds: &Dataset, band: usize, interval: f64, path: P) -> Result<()> {
    let mut contourer = ContourBuilder::new( ds, path)?;

    contourer
        .set_band( band as i32)
        .set_interval( interval)
        .set_poly()  // use polylines since polygon outlines cannot be clamped to ground and accumulative alpha channel fill looks distorted
        .set_quiet();

    contourer.exec()?;

    Ok(())
}

pub fn to_fixed_level_geo_json<P: AsRef<Path>> (ds: &Dataset, band: usize, levels: &[f64], path: P) -> Result<()> {
    let mut contourer = ContourBuilder::new( ds, path)?;

    contourer
        .set_band( band as i32)
        //.set_attr_max_name( "level")?
        .set_attr_name("level")?
        .set_fixed_levels( levels)
        //.set_poly()
        .set_quiet();

    contourer.exec()?;

    Ok(())
}

/* #region contour polygons (value based) *************************************************************************/

/// a polygon as a list of closed rings (the first one is the outer ring, the others are holes) of `[x,y]` points
pub type Polygon = Vec<Vec<[f64;2]>>;

/// the polygons of a contour band `lo <= v < hi` (`hi` is `None` for the band above the highest level)
#[derive(Debug,Clone)]
pub struct ContourPolygons {
    pub lo: f64,
    pub hi: Option<f64>,
    pub polygons: Vec<Polygon>,
}

/// contour the row-major `values` of `grid` into polygons for the bands between the (ascending) `levels`, i.e. for
/// `levels[i] <= v < levels[i+1]` and `v >= levels[last]`. The area below `levels[0]` is not returned. NaN values are
/// treated as missing data. Polygons are simplified with `simplify_tolerance` (in CRS units, 0 for no simplification)
/// and rings (outer rings or holes) with an area smaller than `min_ring_area` (in CRS units²) are dropped.
/// Coordinates of the result are in the `Crs` of the grid. Bands without polygons are not included
pub fn contour_polygons (values: &[f32], grid: &crate::GeoGrid, levels: &[f64], simplify_tolerance: f64, min_ring_area: f64)->Result<Vec<ContourPolygons>> {
    use gdal::{DriverManager, raster::Buffer, vector::{LayerAccess, LayerOptions, OGRFieldType, geometry_type_flatten}};

    if values.len() != grid.len() { return Err( misc_error( format!("contour value count {} does not match grid size {}", values.len(), grid.len()))) }
    if levels.is_empty() { return Ok( Vec::new()) }

    let ds = grid.create_mem_ds::<f32>( 1)?;
    let mut band = ds.rasterband(1)?;
    band.write( (0,0), (grid.width, grid.height), &mut Buffer::new( (grid.width, grid.height), values.to_vec()))?;

    let srs = grid.crs.as_ref().map( |crs| crs.to_spatial_ref()).transpose()?;
    let mut vds = DriverManager::get_driver_by_name("MEM")?.create_vector_only( "")?;
    let mut layer = vds.create_layer( LayerOptions { name: "contour", srs: srs.as_ref(), ty: OGRwkbGeometryType::wkbMultiPolygon, options: None })?;
    layer.create_defn_fields( &[ ("lo", OGRFieldType::OFTReal), ("hi", OGRFieldType::OFTReal) ])?;

    // GDAL does not create the polygons above the highest level, hence we add one above the max value
    let highest = *levels.last().unwrap();
    let top = (values.iter().cloned().filter( |v| !v.is_nan()).fold( f32::MIN, f32::max) as f64).max( highest) + 1.0;
    let level_list: Vec<String> = levels.iter().chain( std::iter::once( &top)).map( |l| l.to_string()).collect();
    let mut opts = CslStringList::new();
    opts.add_string( &format!("FIXED_LEVELS={}", level_list.join(",")))?;
    opts.add_string( "POLYGONIZE=YES")?;
    opts.add_string( "ELEV_FIELD_MIN=0")?;
    opts.add_string( "ELEV_FIELD_MAX=1")?;

    reset_last_gdal_error();
    let err = unsafe { GDALContourGenerateEx( band.c_rasterband(), layer.c_layer() as *mut _, opts.as_ptr(), None, null_mut()) };
    if err != gdal_sys::CPLErr::CE_None { return Err( last_gdal_error()) }

    let eps = 1e-6 * (1.0 + highest.abs());
    let mut bands = Vec::new();
    for f in layer.features() {
        let lo = f.field_as_double(0)?.unwrap_or( f64::MIN);
        if lo < levels[0] - eps { continue } // the area below the lowest level
        let hi = f.field_as_double(1)?.filter( |v| *v <= highest + eps && *v > lo); // top band has no upper limit
        let Some(geom) = f.geometry() else { continue };

        let geom = if simplify_tolerance > 0.0 { geom.simplify_preserve_topology( simplify_tolerance)? } else { geom.clone() };
        let mut polygons = Vec::new();
        collect_polygons( &geom, min_ring_area, &mut polygons);
        if !polygons.is_empty() { bands.push( ContourPolygons { lo, hi, polygons }) }
    }
    bands.sort_by( |a,b| a.lo.total_cmp( &b.lo));
    return Ok(bands);

    fn collect_polygons (geom: &gdal::vector::Geometry, min_ring_area: f64, polygons: &mut Vec<Polygon>) {
        match geometry_type_flatten( geom.geometry_type()) {
            OGRwkbGeometryType::wkbPolygon => {
                let mut rings = Vec::new();
                for i in 0..geom.geometry_count() {
                    let mut pts = Vec::new();
                    geom.get_geometry(i).get_points( &mut pts);
                    let ring: Vec<[f64;2]> = pts.iter().map( |p| [p.0, p.1]).collect();
                    if ring.len() < 4 || ring_area( &ring) < min_ring_area {
                        if i == 0 { return } else { continue } // drop small polygon (outer ring) or hole
                    }
                    rings.push( ring);
                }
                if !rings.is_empty() { polygons.push( rings) }
            }
            OGRwkbGeometryType::wkbMultiPolygon | OGRwkbGeometryType::wkbGeometryCollection => {
                for i in 0..geom.geometry_count() { collect_polygons( &geom.get_geometry(i), min_ring_area, polygons) }
            }
            _ => {}
        }
    }

    /// area of a closed ring (shoelace)
    fn ring_area (ring: &[[f64;2]])->f64 {
        let mut a = 0.0;
        for w in ring.windows(2) { a += w[0][0] * w[1][1] - w[1][0] * w[0][1] }
        (a / 2.0).abs()
    }
}

/* #endregion contour polygons */

/* #region contour polygon files ****************************************************************************************/

/// write contour polygons of band number `band` (1-based) of `raster` for value ranges of `interval` width to a vector
/// file (format by file extension, e.g. GeoJSON for "*.json"). Each feature is a (Multi)Polygon for a `[min,max]` value
/// range with `attr_min`/`attr_max` attributes. Adjacent ranges share edges, i.e. there are no gaps or overlaps
pub fn write_contour_polygons<T: crate::Pixel> (raster: &crate::Raster<T>, band: usize, interval: f64,
                                               attr_min: &str, attr_max: &str, path: impl AsRef<Path>)->Result<()> {
    let ds = raster.to_mem_ds()?;
    let mut contourer = ContourBuilder::new( &ds, path)?;
    contourer
        .set_band( band as i32)
        .set_interval( interval)
        .set_poly()
        .set_attr_min_name( attr_min)?
        .set_attr_max_name( attr_max)?
        .set_quiet()
        .exec()
}

/// write contour lines of band number `band` (1-based) of `raster` for the given (ascending) `levels` to a vector file
/// (format by file extension, e.g. GeoJSON). Each feature is a LineString with the level as `attr` attribute
pub fn write_fixed_level_contour_lines<T: crate::Pixel> (raster: &crate::Raster<T>, band: usize, levels: &[f64], attr: &str,
                                                        path: impl AsRef<Path>)->Result<()> {
    let ds = raster.to_mem_ds()?;
    let mut contourer = ContourBuilder::new( &ds, path)?;
    contourer
        .set_band( band as i32)
        .set_attr_name( attr)?
        .set_fixed_levels( levels)
        .set_quiet()
        .exec()
}

/// write contour polygons of band number `band` (1-based) of `raster` for the value ranges between the given (ascending)
/// `levels` to a vector file. Each feature is a (Multi)Polygon with `attr_min`/`attr_max` attributes for its range
pub fn write_fixed_level_contour_polygons<T: crate::Pixel> (raster: &crate::Raster<T>, band: usize, levels: &[f64],
                                                           attr_min: &str, attr_max: &str, path: impl AsRef<Path>)->Result<()> {
    let ds = raster.to_mem_ds()?;
    let mut contourer = ContourBuilder::new( &ds, path)?;
    contourer
        .set_band( band as i32)
        .set_attr_min_name( attr_min)?
        .set_attr_max_name( attr_max)?
        .set_fixed_levels( levels)
        .set_poly()
        .set_quiet()
        .exec()
}

/* #endregion contour polygon files */
