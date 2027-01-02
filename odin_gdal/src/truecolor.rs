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

//! sensor independent functions to render true color images from top of atmosphere (TOA) reflectances of passive
//! optical satellite instruments, shared by geostationary (e.g. GOES-R ABI GeoColor) and polar orbiting sensors
//! (e.g. Sentinel-3 OLCI, JPSS VIIRS):
//!
//!  - illumination and viewing geometry ([`SunPosition`], [`sat_enu`], [`enu_from_zenith_azimuth`])
//!  - [Rayleigh correction](rayleigh_correct) of TOA reflectances (removes the blue haze of molecular scattering) and
//!    [ozone absorption](ozone_optical_depth) correction
//!  - [log scaling](log_scale) of reflectances to display values (Miller et al. 2020, as used by GeoColor), which
//!    gives consistent colors for all sensors
//!  - resampling of swath (sensor geometry) images with per pixel geolocation onto map grids ([`resample_swath`])
//!  - writing of large RGBA GeoTIFFs with overviews in strips ([`write_rgba_strips`])

use std::{path::Path, thread, time::Instant};
use chrono::{DateTime, Datelike, Timelike, Utc};
use serde::{Deserialize, Serialize};
use crate::{ColorInterp, Compression, Crs, GeoGrid, RasterWriter, Resampling, WriteOptions, errors::{Result, misc_error}};

/// WGS84 ellipsoid radii \[m\]
pub const EQ_RADIUS: f64 = 6378137.0;
pub const POL_RADIUS: f64 = 6356752.31414;

/* #region geometry **************************************************************************************************/

/// solar declination and equation of time for a given time (NOAA general solar position, Spencer 1971 series),
/// accurate to about 0.01°, which is more than enough for illumination purposes
#[derive(Debug,Clone,Copy)]
pub struct SunPosition {
    sin_decl: f64,
    cos_decl: f64,
    utc_minutes: f64, // UTC time of day plus equation of time [min]
}

impl SunPosition {
    pub fn new (dt: DateTime<Utc>)->Self {
        let hour = dt.hour() as f64 + dt.minute() as f64 / 60.0 + dt.second() as f64 / 3600.0;
        let g = 2.0 * std::f64::consts::PI / 365.0 * (dt.ordinal() as f64 - 1.0 + (hour - 12.0) / 24.0);
        let eqtime = 229.18 * (0.000075 + 0.001868*g.cos() - 0.032077*g.sin() - 0.014615*(2.0*g).cos() - 0.040849*(2.0*g).sin());
        let decl = 0.006918 - 0.399912*g.cos() + 0.070257*g.sin() - 0.006758*(2.0*g).cos() + 0.000907*(2.0*g).sin()
                   - 0.002697*(3.0*g).cos() + 0.00148*(3.0*g).sin();
        SunPosition { sin_decl: decl.sin(), cos_decl: decl.cos(), utc_minutes: hour * 60.0 + eqtime }
    }

    /// unit vector towards the sun in local (east, north, up) coordinates of a geodetic position \[deg\]
    pub fn enu (&self, lat_deg: f64, lon_deg: f64)->[f64;3] {
        let ha = ((self.utc_minutes + 4.0 * lon_deg) / 4.0 - 180.0).to_radians(); // hour angle
        let (sin_lat, cos_lat) = lat_deg.to_radians().sin_cos();
        let (sin_ha, cos_ha) = ha.sin_cos();
        [ -self.cos_decl * sin_ha,
          cos_lat * self.sin_decl - sin_lat * self.cos_decl * cos_ha,
          sin_lat * self.sin_decl + cos_lat * self.cos_decl * cos_ha ]
    }
}

/// unit vector towards the satellite in local (east, north, up) coordinates of a geodetic position \[deg\] on the
/// ellipsoid surface. `sat_ecef` is the satellite position in ECEF coordinates \[m\]
pub fn sat_enu (sat_ecef: &[f64;3], lat_deg: f64, lon_deg: f64)->[f64;3] {
    let e2 = 1.0 - (POL_RADIUS*POL_RADIUS)/(EQ_RADIUS*EQ_RADIUS);
    let (sin_lat, cos_lat) = lat_deg.to_radians().sin_cos();
    let (sin_lon, cos_lon) = lon_deg.to_radians().sin_cos();
    let n = EQ_RADIUS / (1.0 - e2 * sin_lat*sin_lat).sqrt();
    let p = [ n * cos_lat * cos_lon, n * cos_lat * sin_lon, n * (1.0 - e2) * sin_lat ];

    let d = [ sat_ecef[0] - p[0], sat_ecef[1] - p[1], sat_ecef[2] - p[2] ];
    let len = (d[0]*d[0] + d[1]*d[1] + d[2]*d[2]).sqrt();
    let d = [ d[0]/len, d[1]/len, d[2]/len ];

    let east = [ -sin_lon, cos_lon, 0.0 ];
    let north = [ -sin_lat * cos_lon, -sin_lat * sin_lon, cos_lat ];
    let up = [ cos_lat * cos_lon, cos_lat * sin_lon, sin_lat ];
    [ dot( &d, &east), dot( &d, &north), dot( &d, &up) ]
}

/// unit vector in local (east, north, up) coordinates for a zenith angle and an azimuth (clockwise from north) \[deg\],
/// e.g. the sun or sensor direction of a pixel as given by the angles of a swath product
pub fn enu_from_zenith_azimuth (zenith_deg: f64, azimuth_deg: f64)->[f64;3] {
    let (sin_z, cos_z) = zenith_deg.to_radians().sin_cos();
    let (sin_a, cos_a) = azimuth_deg.to_radians().sin_cos();
    [ sin_z * sin_a, sin_z * cos_a, cos_z ]
}

/// cosine of the scattering angle between the incoming sun light and the light reflected towards the sensor, for
/// (ENU) unit vectors towards the sun and towards the sensor
#[inline] pub fn cos_scatter (sun: &[f64;3], view: &[f64;3])->f64 { -dot( sun, view) }

#[inline] fn dot (a: &[f64;3], b: &[f64;3])->f64 { a[0]*b[0] + a[1]*b[1] + a[2]*b[2] }

/* #endregion geometry */

/* #region reflectance and color ***********************************************************************************/

/// Rayleigh optical depth at sea level for a wavelength \[µm\] (Hansen & Travis 1974)
pub fn rayleigh_optical_depth (lambda_um: f64)->f64 {
    let l2 = 1.0 / (lambda_um * lambda_um);
    0.008569 * l2 * l2 * (1.0 + 0.0113 * l2 + 0.00013 * l2 * l2)
}

/// Rayleigh corrected surface (or cloud top) reflectance from a TOA reflectance (already divided by mu_s). `f` scales
/// the Rayleigh path reflectance (1.0 for a clear line of sight to the surface)
pub fn rayleigh_correct (rho_toa: f64, tau: f64, mu_s: f64, mu_v: f64, cos_scatter: f64, f: f64)->f64 {
    let phase = 0.75 * (1.0 + cos_scatter * cos_scatter);
    let rho_r = phase / (4.0 * (mu_s + mu_v)) * (1.0 - (-tau * (1.0/mu_s + 1.0/mu_v)).exp()); // single scattering
    let trans = |mu: f64| ((2.0/3.0 + mu) + (2.0/3.0 - mu) * (-tau/mu).exp()) / (4.0/3.0 + tau);  // two-stream total transmittance
    let s_alb = tau / (4.0/3.0 + tau);                                                           // two-stream spherical albedo

    let x = (rho_toa - f * rho_r) / (trans( mu_s) * trans( mu_v));
    x / (1.0 + s_alb * x)
}

/// approximate ozone absorption cross sections in the Chappuis band [nm, 1e-21 cm²/molecule] (room temperature)
const OZONE_CROSS_SECTIONS: [(f64,f64);13] = [
    (400.0, 0.02), (450.0, 0.30), (500.0, 1.4), (550.0, 3.3), (575.0, 4.8), (600.0, 5.0), (625.0, 4.3),
    (650.0, 2.6), (675.0, 1.6), (700.0, 0.9), (750.0, 0.45), (800.0, 0.2), (900.0, 0.05)
];

/// ozone optical depth for a wavelength \[µm\] and total column ozone \[Dobson units\] (linear interpolation of
/// tabulated cross sections, 0 outside of 400-900nm). This mostly affects green and red channels at low sun
pub fn ozone_optical_depth (lambda_um: f64, ozone_du: f64)->f64 {
    let nm = lambda_um * 1000.0;
    let t = &OZONE_CROSS_SECTIONS;
    if nm <= t[0].0 || nm >= t[t.len()-1].0 { return 0.0 }
    let k = t.iter().position( |(l,_)| *l >= nm).unwrap_or( t.len()-1).max(1);
    let ((l0, s0), (l1, s1)) = (t[k-1], t[k]);
    let xs = s0 + (nm - l0) / (l1 - l0) * (s1 - s0);
    xs * 1e-21 * ozone_du * 2.6867e16 // 1 DU = 2.6867e16 molecules/cm²
}

/// linear normalization of `v` over \[lo,hi\], clamped to \[0,1\]
#[inline] pub fn norm (v: f32, lo: f32, hi: f32)->f32 { ((v - lo) / (hi - lo)).clamp( 0.0, 1.0) }

/// log scaling of a reflectance to a display value in \[0,1\] (Miller et al. 2020, GeoColor): truncated to
/// \[0.025, 1.2\], log10, normalized over \[-1.6, 0.176\]
#[inline] pub fn log_scale (rho: f32)->f32 { norm( rho.clamp( 0.025, 1.2).log10(), -1.6, 0.176) }

/// display value in \[0,1\] to u8
#[inline] pub fn to_u8 (v: f32)->u8 { (v * 255.0).round().clamp( 0.0, 255.0) as u8 }

/// render parameters for true color images of sensors with red, green and blue channels (e.g. OLCI, VIIRS)
#[derive(Debug,Clone,Serialize,Deserialize)]
#[serde(default)]
pub struct TrueColorConfig {
    /// apply Rayleigh correction
    pub rayleigh: bool,

    /// max sun zenith angle \[deg\] of rendered pixels (reflectances get unreliable close to the terminator)
    pub max_sza_deg: f64,

    /// total column ozone \[Dobson units\] for the ozone absorption correction (0: no correction). Without it
    /// green channels are too dark at low sun (magenta cast)
    pub ozone_du: f64,
}

impl Default for TrueColorConfig {
    fn default()->Self { TrueColorConfig { rayleigh: true, max_sza_deg: 85.0, ozone_du: 300.0 } }
}

/// the corrected reflectance of a channel with TOA reflectance `rho_toa` (already divided by mu_s), Rayleigh optical
/// depth `tau` and ozone optical depth `tau_oz`, with ozone correction and optional Rayleigh correction. This is the
/// value to use for operations that combine channels before display scaling (e.g. ratio sharpening)
#[inline]
pub fn corrected_reflectance (rho_toa: f64, tau: f64, tau_oz: f64, mu_s: f64, mu_v: f64, cos_scatter: f64, rayleigh: bool)->f64 {
    let (mu_s, mu_v) = (mu_s.max( 0.02), mu_v.max( 0.02));
    let rho_toa = if tau_oz > 0.0 { rho_toa * (tau_oz * (1.0/mu_s + 1.0/mu_v)).exp() } else { rho_toa };
    if rayleigh { rayleigh_correct( rho_toa, tau, mu_s, mu_v, cos_scatter, 1.0) } else { rho_toa }
}

/// the display value in \[0,1\] of a channel, i.e. the log scaled [`corrected_reflectance`]
#[inline]
pub fn true_color_value (rho_toa: f64, tau: f64, tau_oz: f64, mu_s: f64, mu_v: f64, cos_scatter: f64, rayleigh: bool)->f32 {
    log_scale( corrected_reflectance( rho_toa, tau, tau_oz, mu_s, mu_v, cos_scatter, rayleigh) as f32)
}

/// ratio sharpening factor for low resolution channels: the ratio of a high resolution channel and a low resolution
/// channel of (about) the same wavelength that covers the high resolution pixel (e.g. VIIRS I1 375m / M5 750m),
/// clamped to \[0.5, 2\]. Low resolution channels multiplied with this factor get the spatial detail of the high
/// resolution channel while their mean over the low resolution pixel is (about) preserved. Returns 1 if the low
/// resolution value is too small
#[inline]
pub fn sharpen_ratio (rho_hi: f64, rho_lo: f64)->f64 {
    if rho_lo > 0.005 && rho_hi.is_finite() { (rho_hi / rho_lo).clamp( 0.5, 2.0) } else { 1.0 }
}

/* #endregion reflectance and color */

/* #region swath resampling ****************************************************************************************/

/// geolocation of a swath (sensor geometry) image with `width` x `height` pixels. `lat` and `lon` are the (row major)
/// pixel center coordinates in degrees (NaN if unknown). `rows_per_scan` is set for whisk broom scanners such as
/// VIIRS or MODIS whose detector arrays acquire several rows per scan - consecutive scans overlap towards the swath
/// edges ("bow tie" effect), i.e. we must not interpolate between rows of different scans
pub struct Swath {
    pub width: usize,
    pub height: usize,
    pub lat: Vec<f32>,
    pub lon: Vec<f32>,
    pub rows_per_scan: Option<usize>,
}

impl Swath {
    /// the (west,south,east,north) bounds of all pixels for which `valid(idx)` holds
    pub fn bounds (&self, valid: impl Fn(usize)->bool)->Option<(f64,f64,f64,f64)> {
        let (mut w, mut s, mut e, mut n) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for i in 0..self.lat.len() {
            let (lat, lon) = (self.lat[i], self.lon[i]);
            if lat.is_nan() || lon.is_nan() || !valid(i) { continue }
            w = w.min( lon); e = e.max( lon); s = s.min( lat); n = n.max( lat);
        }
        (w <= e && s <= n).then_some( (w as f64, s as f64, e as f64, n as f64))
    }

    /// if the swath crosses the antimeridian we only keep the pixels of the hemisphere that has most of them (map
    /// grids are in \[-180,180\]). Returns the number of pixels that were removed (their lat/lon is set to NaN)
    pub fn clip_antimeridian (&mut self)->usize {
        let (mut n_east, mut n_west, mut n_far_east, mut n_far_west) = (0usize, 0usize, 0usize, 0usize);
        for &lon in &self.lon {
            if lon.is_nan() { continue }
            if lon >= 0.0 { n_east += 1; if lon > 90.0 { n_far_east += 1 } } else { n_west += 1; if lon < -90.0 { n_far_west += 1 } }
        }
        if n_far_east == 0 || n_far_west == 0 { return 0 } // does not cross (or crosses the prime meridian)

        let keep_east = n_east >= n_west;
        let mut n_removed = 0;
        for i in 0..self.lon.len() {
            let lon = self.lon[i];
            if !lon.is_nan() && (lon >= 0.0) != keep_east {
                self.lon[i] = f32::NAN; self.lat[i] = f32::NAN; n_removed += 1;
            }
        }
        n_removed
    }
}

/// size and georeference of a RGBA output image
#[derive(Debug,Clone)]
pub struct RgbaTarget {
    pub width: usize,
    pub height: usize,
    pub geo_transform: [f64;6],
    pub crs: Crs,
}

impl RgbaTarget {
    /// a north-up EPSG:4326 target with cell size `res` (dx,dy) \[deg\] that covers `bounds` (west,south,east,north).
    /// Cell edges are aligned to multiples of the cell size so that images of the same resolution can be combined
    /// (e.g. as tiles of a GDAL raster tile index) without resampling
    pub fn aligned_lat_lon (bounds: (f64,f64,f64,f64), res: (f64,f64))->Self {
        let (dx, dy) = res;
        let (w, s, e, n) = bounds;
        let x0 = (w / dx).floor() * dx;
        let x1 = (e / dx).ceil() * dx;
        let y0 = (s / dy).floor() * dy;
        let y1 = (n / dy).ceil() * dy;
        let width = (((x1 - x0) / dx).round() as usize).max(1);
        let height = (((y1 - y0) / dy).round() as usize).max(1);
        RgbaTarget { width, height, geo_transform: [x0, dx, 0.0, y1, 0.0, -dy], crs: Crs::WGS84 }
    }

    pub fn grid (&self)->GeoGrid { GeoGrid::new( self.width, self.height, self.geo_transform, Some( self.crs.clone())) }
}

/// triangles that span more target pixels than this in x or y are not rendered (degenerate geolocation)
const MAX_TRIANGLE_PX: f64 = 64.0;

/// resample a swath RGBA image (`rgba` has 4 bytes per swath pixel, alpha 0 for invalid pixels) onto a north-up
/// `target` grid in the CRS of the swath geolocation (degrees). The swath is triangulated (two triangles per quad of
/// valid neighbor pixels, not crossing scan boundaries) and each triangle is rasterized with barycentric interpolation
/// of its vertex colors, i.e. this works for any ratio of swath and target pixel sizes. Returns the target RGBA buffer
/// (alpha 255 for covered pixels). Where scans overlap the later one wins
pub fn resample_swath (swath: &Swath, rgba: &[u8], target: &RgbaTarget)->Result<Vec<u8>> {
    let (w, h) = (swath.width, swath.height);
    if swath.lat.len() != w*h || swath.lon.len() != w*h || rgba.len() != w*h*4 {
        return Err( misc_error( format!("inconsistent swath dimensions ({w}x{h})")))
    }
    let gt = &target.geo_transform;
    if gt[2] != 0.0 || gt[4] != 0.0 { return Err( misc_error( "resample target is not north-up".into())) }

    let mut out = vec![ 0u8; target.width * target.height * 4];
    let px = |i: usize| -> Option<(f64,f64)> {
        let (lat, lon) = (swath.lat[i], swath.lon[i]);
        if lat.is_nan() || lon.is_nan() || rgba[i*4+3] == 0 { return None }
        Some( ((lon as f64 - gt[0]) / gt[1], (lat as f64 - gt[3]) / gt[5]))
    };

    // extend the first and last row of each scan by 3/4 of a row outwards so that there are no gaps between scans that
    // do not overlap (e.g. near nadir - half a row is not enough since scan spacing varies). This is done first so that
    // the scan interiors win where scans overlap
    if let Some(rps) = swath.rows_per_scan && rps > 1 {
        let ext = |j: usize, j_in: usize, i: usize| -> Option<(f64,f64)> { // 3/4 row from j away from j_in
            let (p, q) = (px( j*w + i)?, px( j_in*w + i)?);
            Some( (p.0 + 0.75 * (p.0 - q.0), p.1 + 0.75 * (p.1 - q.1)))
        };
        for j0 in (0..h).step_by( rps) {
            let j1 = (j0 + rps).min( h) - 1;
            if j1 == j0 { continue }
            for (j, j_in) in [(j0, j0+1), (j1, j1-1)] {
                for i in 0..w.saturating_sub(1) {
                    let (ia, ib) = (j*w + i, j*w + i+1);
                    let (Some(a), Some(b), Some(c), Some(d)) = (px(ia), px(ib), ext( j, j_in, i), ext( j, j_in, i+1)) else { continue };
                    let (ca, cb) = (&rgba[ia*4..ia*4+3], &rgba[ib*4..ib*4+3]);
                    rasterize_triangle( &mut out, target, [a, b, d], [ca, cb, cb]);
                    rasterize_triangle( &mut out, target, [a, d, c], [ca, cb, ca]);
                }
            }
        }
    }

    for j in 0..h.saturating_sub(1) {
        if let Some(rps) = swath.rows_per_scan && rps > 0 && (j+1) % rps == 0 { continue } // next row is in the next scan
        for i in 0..w.saturating_sub(1) {
            let (ia, ib, ic, id) = (j*w + i, j*w + i+1, (j+1)*w + i, (j+1)*w + i+1);
            let (Some(a), Some(b), Some(c), Some(d)) = (px(ia), px(ib), px(ic), px(id)) else { continue };
            rasterize_triangle( &mut out, target, [a, b, d], [&rgba[ia*4..ia*4+3], &rgba[ib*4..ib*4+3], &rgba[id*4..id*4+3]]);
            rasterize_triangle( &mut out, target, [a, d, c], [&rgba[ia*4..ia*4+3], &rgba[id*4..id*4+3], &rgba[ic*4..ic*4+3]]);
        }
    }
    Ok(out)
}

/// set all target pixels whose centers are inside of the triangle `p` (target pixel coordinates) to the barycentric
/// interpolation of the vertex colors `c`
fn rasterize_triangle (out: &mut [u8], target: &RgbaTarget, p: [(f64,f64);3], c: [&[u8];3]) {
    let (x_min, x_max) = (p[0].0.min( p[1].0).min( p[2].0), p[0].0.max( p[1].0).max( p[2].0));
    let (y_min, y_max) = (p[0].1.min( p[1].1).min( p[2].1), p[0].1.max( p[1].1).max( p[2].1));
    if x_max - x_min > MAX_TRIANGLE_PX || y_max - y_min > MAX_TRIANGLE_PX { return }

    // pixel centers are at (i+0.5, j+0.5)
    let i0 = (x_min - 0.5).ceil().max( 0.0) as i64;
    let i1 = ((x_max - 0.5).floor() as i64).min( target.width as i64 - 1);
    let j0 = (y_min - 0.5).ceil().max( 0.0) as i64;
    let j1 = ((y_max - 0.5).floor() as i64).min( target.height as i64 - 1);
    if i0 > i1 || j0 > j1 { return }

    let area = (p[1].0 - p[0].0) * (p[2].1 - p[0].1) - (p[2].0 - p[0].0) * (p[1].1 - p[0].1);
    if area.abs() < 1e-12 { return }
    let eps = -1e-9;

    for j in j0..=j1 {
        let y = j as f64 + 0.5;
        for i in i0..=i1 {
            let x = i as f64 + 0.5;
            let w0 = ((p[1].0 - x) * (p[2].1 - y) - (p[2].0 - x) * (p[1].1 - y)) / area;
            let w1 = ((p[2].0 - x) * (p[0].1 - y) - (p[0].0 - x) * (p[2].1 - y)) / area;
            let w2 = 1.0 - w0 - w1;
            if w0 < eps || w1 < eps || w2 < eps { continue }

            let k = (j as usize * target.width + i as usize) * 4;
            for ch in 0..3 {
                let v = w0 * c[0][ch] as f64 + w1 * c[1][ch] as f64 + w2 * c[2][ch] as f64;
                out[k + ch] = v.round().clamp( 0.0, 255.0) as u8;
            }
            out[k + 3] = 255;
        }
    }
}

/* #endregion swath resampling */

/* #region RGBA output ***********************************************************************************************/

/// time spent in rendering (pixel computation) and writing (compression, overviews) of an image
#[derive(Debug,Default,Clone,Copy)]
pub struct RenderTiming {
    pub render_secs: f64,
    pub write_secs: f64,
}

/// number of rows we render and write at a time. This is the GeoTIFF block height, i.e. each strip completes a row of
/// tiles (which is required for lossy compression, see [`write_rgba_strips`]) and memory for the image is bounded by
/// width * STRIP_ROWS * 4 bytes
pub const STRIP_ROWS: usize = 512;

/// render the rows of a RGBA buffer in parallel (`f` gets the image row index and the RGBA row slice). `y0` is the
/// image row index of the first buffer row
pub fn render_rows<F> (rgba: &mut [u8], width: usize, y0: usize, f: &F) where F: Fn(usize, &mut [u8]) + Sync {
    rgba.fill(0);
    let height = rgba.len() / (width * 4);
    let n_threads = thread::available_parallelism().map( |n| n.get()).unwrap_or(4);
    let rows_per_chunk = height.div_ceil( n_threads * 4).max(1);
    let chunks: Vec<(usize, &mut [u8])> = rgba.chunks_mut( rows_per_chunk * width * 4).enumerate().collect();
    let chunks = std::sync::Mutex::new( chunks.into_iter());
    thread::scope( |s| {
        for _ in 0..n_threads {
            s.spawn( || {
                loop {
                    let item = chunks.lock().unwrap().next();
                    let Some((ci, chunk)) = item else { break };
                    for (k, row) in chunk.chunks_mut( width * 4).enumerate() { f( y0 + ci * rows_per_chunk + k, row) }
                }
            });
        }
    });
}

/// compression and overviews of RGBA GeoTIFFs written by [`write_rgba_strips`]
#[derive(Debug,Clone)]
pub struct RgbaWriteOptions {
    pub compression: Compression,
    pub quality: u8,                // for lossy compression (WEBP_LEVEL)
    pub overview_levels: Vec<usize>,
}

impl RgbaWriteOptions {
    /// overviews up to factor 64 (zoomed out WMS requests use the coarse levels)
    pub fn new (compression: Compression, quality: u8)->Self {
        RgbaWriteOptions { compression, quality, overview_levels: vec![2, 4, 8, 16, 32, 64] }
    }

    /// `compress` is a case insensitive GDAL compression name (e.g. "WEBP" or "DEFLATE")
    pub fn from_name (compress: &str, quality: u8)->Result<Self> {
        let compression = Compression::from_name( compress).ok_or_else( || misc_error( format!("unknown compression {compress}")))?;
        Ok( Self::new( compression, quality))
    }

    pub fn with_overview_levels (mut self, levels: &[usize])->Self { self.overview_levels = levels.to_vec(); self }
}

/// render and write a tiled RGBA GeoTIFF with overviews in strips of [`STRIP_ROWS`] rows (`render_row` gets the image
/// row index and the RGBA row slice, it is called in parallel). The file is written to a temporary path first and then
/// renamed. Compression and overview generation use all CPUs
pub fn write_rgba_strips<F> (path: &Path, target: &RgbaTarget, opts: &RgbaWriteOptions, render_row: F)->Result<RenderTiming>
    where F: Fn(usize, &mut [u8]) + Sync
{
    let mut timing = RenderTiming::default();
    let mut wopts = WriteOptions::gtiff().with_compression( opts.compression).with_tiles( STRIP_ROWS)
        .with_overview_levels( Resampling::Average, &opts.overview_levels);
    if opts.compression.is_lossy() { wopts = wopts.with_quality( opts.quality) } else { wopts = wopts.with_predictor() }

    let mut writer = RasterWriter::<u8>::create( path, &target.grid(), 4, None, &wopts)?;
    writer.set_color_interpretation( &[ColorInterp::Red, ColorInterp::Green, ColorInterp::Blue, ColorInterp::Alpha])?;
    {
        let mut strip = vec![ 0u8; target.width * STRIP_ROWS.min( target.height) * 4];
        for y0 in (0..target.height).step_by( STRIP_ROWS) {
            let rows = STRIP_ROWS.min( target.height - y0);
            let buf = &mut strip[ ..target.width * rows * 4];

            let t = Instant::now();
            render_rows( buf, target.width, y0, &render_row);
            timing.render_secs += t.elapsed().as_secs_f64();

            // interleaved RGBA rows are written with a single dataset level call. Writing band by band would be wrong
            // for lossy pixel interleaved compression (WEBP): if tiles get flushed from the block cache before all
            // bands are written they are re-read and re-compressed, i.e. they accumulate compression losses
            let t = Instant::now();
            writer.write_interleaved_rows( y0, rows, buf).map_err( |e| misc_error( format!("writing RGBA rows failed: {e}")))?;
            timing.write_secs += t.elapsed().as_secs_f64();
        }
    }

    // overviews inherit the compression settings (quality and threads are set by the writer)
    let t = Instant::now();
    writer.finish()?;
    timing.write_secs += t.elapsed().as_secs_f64();
    Ok(timing)
}

/// write a RGBA buffer (4 bytes per pixel, row major) of `target` size as tiled GeoTIFF with overviews
pub fn write_rgba_image (path: &Path, target: &RgbaTarget, rgba: &[u8], opts: &RgbaWriteOptions)->Result<RenderTiming> {
    if rgba.len() != target.width * target.height * 4 { return Err( misc_error( "RGBA buffer does not match target size".into())) }
    let row_len = target.width * 4;
    write_rgba_strips( path, target, opts, |j, row| row.copy_from_slice( &rgba[j*row_len..(j+1)*row_len]))
}

/* #endregion RGBA output */
