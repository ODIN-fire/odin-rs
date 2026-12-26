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

//! support for the [ODIN filename convention](https://odin-fire.org/book/conventions.html):
//!  - lossy translation, primarily for OS compatibility, human readability and sorting (lexicographical ordering in shells).
//!    filename length is secondary
//!  - mandatory filename extension (directory names are stems without extension)
//!  - composed of "__" separated groups
//!  - embedded '-', '_' and '.' single chars allowed in groups
//!    + '-' can be used as sign or instead of path separator
//!    + '_' can be used to represent space, commas or snake_case strings
//!    + '.' embedded dot represents decimal point
//!  - no leading or trailing '_' and no embedded "__" in groups
//!  - group order depends on primary/secondary sort order and can differ between usages
//!  - the use of suffix units is preferred over raw numbers
//!  - clients that parse ODIN filenames need to know group types and formats. They can extract any subset of groups
//!
//! Each group type has a dedicated [`FilenameBuilder`] `push_<type>(..)` method and a corresponding [`FilenameParser`]
//! `<type>(idx)` getter. Different time zones (UTC, local) and time resolutions (minutes, seconds, millis) use different
//! functions to make the encoding explicit. UTC date-time-groups are suffixed with a (deliberately lower case) 'z' to
//! make the time part more readable, e.g. "2026-12-20-2005z"

use std::{fmt::{self,Display,Formatter}, hash::{Hash,Hasher}, time::Duration};
use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use thiserror::Error;
use uom::si::{f64::Length, length::meter};

use crate::{BoundingBox, datetime::EpochMillis, geo::{GeoPoint, GeoRect}, utm::{UtmRect, UtmZone}};

pub const GROUP_SEPARATOR: &'static str = "__";

/// the group that represents an empty string (e.g. if no chars are left after sanitizing)
pub const EMPTY_GROUP: &'static str = "-";

/// separator of [`FilenameBuilder::push_list`] items
pub const LIST_SEPARATOR: char = '-';

const HM_DTG: &'static str = "%Y-%m-%d-%H%M";
const HMS_DTG: &'static str = "%Y-%m-%d-%H%M%S";
const HMSF_DTG: &'static str = "%Y-%m-%d-%H%M%S%3f";
const HMZ_DTG: &'static str = "%Y-%m-%d-%H%Mz";
const HMSZ_DTG: &'static str = "%Y-%m-%d-%H%M%Sz";
const HMSFZ_DTG: &'static str = "%Y-%m-%d-%H%M%S%3fz";
const DATE: &'static str = "%Y-%m-%d";

/* #region builder  ***********************************************************************************************/

/// builder for ODIN filenames. Each `push_..` method adds a new group
pub struct FilenameBuilder {
    buf: String
}

impl FilenameBuilder {
    #[inline] pub fn with_capacity (n: usize)->Self { FilenameBuilder { buf: String::with_capacity(n) } }
    #[inline] pub fn new ()->Self { Self::with_capacity(64) }

    #[inline] fn start_group (&mut self) {
        if !self.buf.is_empty() {
            self.buf.push_str( GROUP_SEPARATOR);
        }
    }

    /// add a string group. If the string contains chars that are not valid within groups it is sanitized:
    ///  - ' ', '\t', ',' and ';' are replaced by '_'
    ///  - '/', '\' and ':' are replaced by '-'
    ///  - brackets and quotes are removed
    ///  - all other chars except of ASCII alphanumerics, '-', '_' and '.' are replaced by '-'
    ///  - leading '_' and '.', trailing '_' and '.' and multiple consecutive '_' are removed
    ///
    /// valid strings are copied without intermediate allocation. Empty results are encoded as [`EMPTY_GROUP`]
    pub fn push_str (mut self, s: &str)->Self {
        self.start_group();
        if is_valid_group( s) {
            self.buf.push_str( s);
        } else {
            push_sanitized( &mut self.buf, s, false);
        }
        self
    }

    /// add a list of strings as one group, separated by [`LIST_SEPARATOR`] ('-'). Items are sanitized like
    /// [`push_str`](Self::push_str), and embedded '-' chars are replaced by '_' so that items can be separated when
    /// parsing. Empty items are skipped
    pub fn push_list<S: AsRef<str>> (mut self, items: &[S])->Self {
        self.start_group();
        let start = self.buf.len();
        for item in items {
            let len = self.buf.len();
            if len > start { self.buf.push( LIST_SEPARATOR); }
            let item_start = self.buf.len();
            push_sanitized_raw( &mut self.buf, item.as_ref(), true);
            if self.buf.len() == item_start { self.buf.truncate( len); } // skip empty item
        }
        if self.buf.len() == start { self.buf.push_str( EMPTY_GROUP); }
        self
    }

    /// add a `"<tag>_<value>"` group (e.g. "epsg_4326"). The value is sanitized like [`push_str`](Self::push_str)
    pub fn push_tagged (mut self, tag: &str, value: &str)->Self {
        self = self.push_str( tag);
        self.buf.push('_');
        if is_valid_group( value) {
            self.buf.push_str( value);
        } else {
            push_sanitized( &mut self.buf, value, false);
        }
        self
    }

    pub fn push_float (mut self, x: f64, decimals: usize)->Self {
        self.start_group();
        push_fmt_float( &mut self.buf, x, decimals);
        self
    }

    /// add a float with a unit suffix, e.g. "3.5x" or "30m"
    pub fn push_float_unit (mut self, x: f64, decimals: usize, unit: &str)->Self {
        self.start_group();
        push_fmt_float( &mut self.buf, x, decimals);
        self.buf.push_str( unit);
        self
    }

    pub fn push_int (mut self, x: i64)->Self {
        self.start_group();
        self.buf.push_str( &x.to_string());
        self
    }

    /// add a zero padded unsigned int (e.g. for sequence numbers that should sort lexicographically)
    pub fn push_uint_padded (mut self, x: u64, width: usize)->Self {
        self.start_group();
        self.buf.push_str( &format!("{x:0width$}"));
        self
    }

    /// add a length in meters with "m" suffix, e.g. "30m"
    pub fn push_length (self, len: Length, decimals: usize)->Self {
        self.push_float_unit( len.get::<meter>(), decimals, "m")
    }

    /// add grid or image dimensions as `"<width>x<height>"`
    pub fn push_dims (mut self, width: u32, height: u32)->Self {
        self.start_group();
        self.buf.push_str( &format!("{width}x{height}"));
        self
    }

    /// add a (x,y) resolution pair as `"<x>_<y>"`
    pub fn push_res (mut self, res_x: f64, res_y: f64, decimals: usize)->Self {
        self.start_group();
        push_fmt_float( &mut self.buf, res_x, decimals);
        self.buf.push('_');
        push_fmt_float( &mut self.buf, res_y, decimals);
        self
    }

    //--- dates and date-time-groups

    /// add the UTC date as "YYYY-mm-dd"
    pub fn push_date (self, date: &DateTime<Utc>)->Self {
        self.push_naive_date( &date.date_naive())
    }

    pub fn push_naive_date (mut self, date: &NaiveDate)->Self {
        self.start_group();
        self.buf.push_str( &date.format( DATE).to_string());
        self
    }

    /// add a date-time-group with minute resolution and without time zone, e.g. "2026-12-20-2005"
    pub fn push_hm_dtg (self, date: &NaiveDateTime)->Self { self.push_dtg( date, HM_DTG) }

    /// add a date-time-group with second resolution and without time zone, e.g. "2026-12-20-200500"
    pub fn push_hms_dtg (self, date: &NaiveDateTime)->Self { self.push_dtg( date, HMS_DTG) }

    /// add a date-time-group with millisecond resolution and without time zone, e.g. "2026-12-20-200500123"
    pub fn push_hmsf_dtg (self, date: &NaiveDateTime)->Self { self.push_dtg( date, HMSF_DTG) }

    /// add a local (time zone) date-time-group with minute resolution, e.g. "2026-12-20-1205"
    pub fn push_local_hm_dtg<Tz: TimeZone> (self, date: &DateTime<Tz>)->Self { self.push_hm_dtg( &date.naive_local()) }

    /// add a local (time zone) date-time-group with second resolution, e.g. "2026-12-20-120500"
    pub fn push_local_hms_dtg<Tz: TimeZone> (self, date: &DateTime<Tz>)->Self { self.push_hms_dtg( &date.naive_local()) }

    /// add a UTC date-time-group with minute resolution, e.g. "2026-12-20-2005z"
    pub fn push_hmz_dtg (self, date: &DateTime<Utc>)->Self { self.push_dtg( date, HMZ_DTG) }

    /// add a UTC date-time-group with second resolution, e.g. "2026-12-20-200500z"
    pub fn push_hmsz_dtg (self, date: &DateTime<Utc>)->Self { self.push_dtg( date, HMSZ_DTG) }

    /// add a UTC date-time-group with millisecond resolution, e.g. "2026-12-20-200500123z"
    pub fn push_hmsfz_dtg (self, date: &DateTime<Utc>)->Self { self.push_dtg( date, HMSFZ_DTG) }

    pub fn push_hmz_epoch_millis (self, timestamp: EpochMillis)->Self { self.push_hmz_dtg( &epoch_millis_to_utc( timestamp)) }
    pub fn push_hmsz_epoch_millis (self, timestamp: EpochMillis)->Self { self.push_hmsz_dtg( &epoch_millis_to_utc( timestamp)) }
    pub fn push_hmsfz_epoch_millis (self, timestamp: EpochMillis)->Self { self.push_hmsfz_dtg( &epoch_millis_to_utc( timestamp)) }

    fn push_dtg<D: DtgFormat> (mut self, date: &D, fmt: &str)->Self {
        self.start_group();
        date.push_formatted( &mut self.buf, fmt);
        self
    }

    //--- durations

    /// add a duration as `"<secs>s"`
    pub fn push_secs_duration (self, dur: Duration)->Self { self.push_unit_duration( dur.as_secs(), "s") }

    /// add a duration as `"<minutes>min"` (truncated)
    pub fn push_mins_duration (self, dur: Duration)->Self { self.push_unit_duration( dur.as_secs() / 60, "min") }

    /// add a duration as `"<hours>h"` (truncated)
    pub fn push_hours_duration (self, dur: Duration)->Self { self.push_unit_duration( dur.as_secs() / 3600, "h") }

    /// add a duration as `"<days>d"` (truncated)
    pub fn push_days_duration (self, dur: Duration)->Self { self.push_unit_duration( dur.as_secs() / (24*3600), "d") }

    /// add a duration in the largest unit (d, h, min, s, ms) that represents it without loss, e.g. "90min" or "2h"
    pub fn push_duration (self, dur: Duration)->Self {
        let millis = dur.as_millis() as u64;
        if millis % 1000 != 0 { return self.push_unit_duration( millis, "ms") }

        let secs = dur.as_secs();
        if secs == 0 { self.push_unit_duration( 0, "s") }
        else if secs % (24*3600) == 0 { self.push_unit_duration( secs / (24*3600), "d") }
        else if secs % 3600 == 0 { self.push_unit_duration( secs / 3600, "h") }
        else if secs % 60 == 0 { self.push_unit_duration( secs / 60, "min") }
        else { self.push_unit_duration( secs, "s") }
    }

    fn push_unit_duration (mut self, n: u64, unit: &str)->Self {
        self.start_group();
        self.buf.push_str( &n.to_string());
        self.buf.push_str( unit);
        self
    }

    //--- spatial

    /// add a GeoRect as `"<west>_<south>_<east>_<north>"` (degrees)
    pub fn push_geo_rect (mut self, rect: &GeoRect, decimals: usize)->Self {
        self.start_group();
        push_wsen( &mut self.buf, rect.west().degrees(), rect.south().degrees(), rect.east().degrees(), rect.north().degrees(), decimals);
        self
    }

    /// add a BoundingBox as `"<west>_<south>_<east>_<north>"`
    pub fn push_bbox (mut self, bbox: &BoundingBox<f64>, decimals: usize)->Self {
        self.start_group();
        push_wsen( &mut self.buf, bbox.west, bbox.south, bbox.east, bbox.north, decimals);
        self
    }

    /// add a GeoPoint as `"<lon>_<lat>"` (degrees)
    pub fn push_geo_point (mut self, p: &GeoPoint, decimals: usize)->Self {
        self.start_group();
        push_fmt_float( &mut self.buf, p.longitude_degrees(), decimals);
        self.buf.push('_');
        push_fmt_float( &mut self.buf, p.latitude_degrees(), decimals);
        self
    }

    /// add a spatial reference system as `"epsg_<number>"`
    pub fn push_epsg (mut self, epsg: u32)->Self {
        self.start_group();
        self.buf.push_str( &format!("epsg_{epsg}"));
        self
    }

    /// add a UTM zone as `"utm_<zone><MGRS latitude band>"`, e.g. "utm_10S"
    pub fn push_utm_zone (mut self, zone: &UtmZone)->Self {
        self.start_group();
        push_utm_zone( &mut self.buf, zone);
        self
    }

    /// add a UtmRect as `"utm_<zone><MGRS latitude band>_<west>_<south>_<east>_<north>"` (meters), e.g. "utm_10S_550000_4180000_560000_4190000"
    pub fn push_utm_rect (mut self, rect: &UtmRect, decimals: usize)->Self {
        self.start_group();
        push_utm_zone( &mut self.buf, &rect.utm_zone);
        self.buf.push('_');
        let b = &rect.bbox;
        push_wsen( &mut self.buf, b.west, b.south, b.east, b.north, decimals);
        self
    }

    //--- misc

    /// add a (16 hex digit) hash of a value, e.g. for parameter sets that are too large for individual groups.
    /// The hash function (FNV-1a) is stable across runs, platforms and Rust versions as long as the `Hash` implementation
    /// of the value does not change
    pub fn push_hash<T: Hash + ?Sized> (mut self, value: &T)->Self {
        self.start_group();
        self.buf.push_str( &format!("{:016x}", fname_hash( value)));
        self
    }

    /// consume this builder by providing a filename extension and return the filename as String.
    /// The extension can have several parts (e.g. "geojson.gz")
    pub fn finish (mut self, ext: &str)->String {
        self.buf.push('.');
        self.buf.push_str( ext);
        self.buf
    }

    /// consume this builder and return the filename stem (without extension), e.g. for directory names or
    /// stems that are shared between several files
    pub fn finish_stem (self)->String {
        self.buf
    }
}

impl Default for FilenameBuilder {
    fn default()->Self { Self::new() }
}

impl Display for FilenameBuilder {
    fn fmt (&self, f: &mut Formatter<'_>)->fmt::Result {
        f.write_str( &self.buf)
    }
}

/// check if all chars of `s` are valid group chars, and if `s` does not have leading '_' or '.', trailing '_' or '.'
/// and embedded "__" (i.e. if [`FilenameBuilder::push_str`] would not change it)
pub fn is_valid_group (s: &str)->bool {
    !s.is_empty()
        && s.bytes().all( |b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
        && !s.starts_with(['_','.']) && !s.ends_with(['_','.'])
        && !s.contains( GROUP_SEPARATOR)
}

fn push_sanitized (buf: &mut String, s: &str, list_item: bool) {
    let start = buf.len();
    push_sanitized_raw( buf, s, list_item);
    if buf.len() == start { buf.push_str( EMPTY_GROUP); }
}

fn push_sanitized_raw (buf: &mut String, s: &str, list_item: bool) {
    let start = buf.len();
    for c in s.chars() {
        let c = match c {
            c if c.is_ascii_alphanumeric() || c == '.' => c,
            '-' | '/' | '\\' | ':' => if list_item { '_' } else { '-' },
            '_' | ' ' | '\t' | ',' | ';' => '_',
            '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '\'' | '"' | '`' => continue,
            _ => if list_item { '_' } else { '-' },
        };
        if (c == '_' || c == '.') && buf.len() == start { continue }  // no leading '_' or '.'
        if c == '_' && buf.ends_with('_') { continue } // no embedded "__"
        buf.push( c);
    }
    while buf.len() > start && buf.ends_with(['_','.']) { buf.pop(); }
}

fn push_fmt_float (buf: &mut String, x: f64, decimals: usize) {
    let s = format!("{x:.decimals$}");
    // avoid "-0.00" for small negative values
    if s.starts_with('-') && s[1..].bytes().all( |b| b == b'0' || b == b'.') {
        buf.push_str( &s[1..]);
    } else {
        buf.push_str( &s);
    }
}

fn push_wsen (buf: &mut String, west: f64, south: f64, east: f64, north: f64, decimals: usize) {
    push_fmt_float( buf, west, decimals); buf.push('_');
    push_fmt_float( buf, south, decimals); buf.push('_');
    push_fmt_float( buf, east, decimals); buf.push('_');
    push_fmt_float( buf, north, decimals);
}

fn push_utm_zone (buf: &mut String, zone: &UtmZone) {
    buf.push_str( &format!("utm_{}{}", zone.zone, zone.band));
}

fn epoch_millis_to_utc (timestamp: EpochMillis)->DateTime<Utc> {
    // safe to unwrap as we start from valid EpochMillis
    DateTime::from_timestamp_millis( timestamp.millis()).unwrap()
}

trait DtgFormat {
    fn push_formatted (&self, buf: &mut String, fmt: &str);
}
impl DtgFormat for NaiveDateTime {
    fn push_formatted (&self, buf: &mut String, fmt: &str) { buf.push_str( &self.format( fmt).to_string()) }
}
impl DtgFormat for DateTime<Utc> {
    fn push_formatted (&self, buf: &mut String, fmt: &str) { buf.push_str( &self.format( fmt).to_string()) }
}

/// 64bit FNV-1a hasher (stable, unlike std DefaultHasher)
struct FnvHasher(u64);

impl Default for FnvHasher {
    fn default()->Self { FnvHasher( 0xcbf29ce484222325) }
}

impl Hasher for FnvHasher {
    fn finish (&self)->u64 { self.0 }
    fn write (&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 ^= *b as u64;
            self.0 = self.0.wrapping_mul( 0x100000001b3);
        }
    }
}

/* #endregion builder */

/* #region parser  ***********************************************************************************************/

#[derive(Error,Debug)]
#[error("error parsing filename: {0}")]
pub struct FilenameParseError(String);

macro_rules! parse_error {
    ($fmt:literal $(, $arg:expr )* ) => {
        FilenameParseError(format!( $fmt $(, $arg)* ))
    };
}

pub type FilenameParseResult<T> = Result<T,FilenameParseError>;

/// parser for ODIN filenames that provides typed getters for groups (by group index). Callers can extract any
/// subset of groups. Getters return an error if the group does not exist or does not have the requested type/format
pub struct FilenameParser<'a> {
    fname: &'a str,
    groups: Vec<&'a str>,
    ext: &'a str,
}

impl<'a> FilenameParser<'a> {
    /// parse a filename with a single part extension (the chars after the last '.')
    pub fn try_new (fname: &'a str)->FilenameParseResult<Self> {
        if let Some(idx) = fname.rfind('.') {
            Ok( Self::from_parts( fname, &fname[..idx], &fname[idx+1..]) )
        } else {
            Err( parse_error!("no extension in '{}'", fname) )
        }
    }

    /// parse a filename with a known (possibly multi part) extension such as "geojson.gz"
    pub fn try_new_with_ext (fname: &'a str, ext: &str)->FilenameParseResult<Self> {
        let stem = fname.strip_suffix( ext).and_then( |s| s.strip_suffix('.'))
            .ok_or_else( || parse_error!("'{}' does not have extension '{}'", fname, ext))?;
        Ok( Self::from_parts( fname, stem, &fname[stem.len()+1..]) )
    }

    /// parse a filename stem without extension (e.g. a directory name)
    pub fn new_stem (stem: &'a str)->Self {
        Self::from_parts( stem, stem, "")
    }

    fn from_parts (fname: &'a str, stem: &'a str, ext: &'a str)->Self {
        let groups = stem.split( GROUP_SEPARATOR).collect();
        FilenameParser { fname, groups, ext }
    }

    #[inline] pub fn fname (&self)->&'a str { self.fname }
    #[inline] pub fn ext (&self)->&'a str { self.ext }
    #[inline] pub fn len (&self)->usize { self.groups.len() }
    #[inline] pub fn groups (&self)->&[&'a str] { &self.groups }

    /// the raw group at `idx` (if any)
    pub fn get (&self, idx: usize)->Option<&'a str> {
        self.groups.get( idx).copied()
    }

    /// the non-empty raw group at `idx`
    pub fn group (&self, idx: usize)->FilenameParseResult<&'a str> {
        match self.groups.get( idx) {
            Some(grp) if !grp.is_empty() => Ok( grp),
            Some(_) => Err( self.err( idx, "empty group")),
            None => Err( parse_error!("no group {} in '{}'", idx, self.fname))
        }
    }

    fn err (&self, idx: usize, msg: impl Display)->FilenameParseError {
        parse_error!("group {} of '{}': {}", idx, self.fname, msg)
    }

    fn parse_num<T: std::str::FromStr> (&self, idx: usize, s: &str, what: &str)->FilenameParseResult<T> {
        s.parse::<T>().map_err( |_| self.err( idx, format!("invalid {what} '{s}'")))
    }

    fn strip_unit<'s> (&self, idx: usize, grp: &'s str, unit: &str)->FilenameParseResult<&'s str> {
        grp.strip_suffix( unit).filter( |s| !s.is_empty()).ok_or_else( || self.err( idx, format!("no '{unit}' unit suffix")))
    }

    //--- strings and numbers

    /// string group (as is - no reverse sanitizing). [`EMPTY_GROUP`] is returned as empty string
    pub fn str (&self, idx: usize)->FilenameParseResult<&'a str> {
        let grp = self.group( idx)?;
        Ok( if grp == EMPTY_GROUP { "" } else { grp })
    }

    /// list group items (see [`FilenameBuilder::push_list`])
    pub fn list (&self, idx: usize)->FilenameParseResult<Vec<&'a str>> {
        let grp = self.group( idx)?;
        Ok( if grp == EMPTY_GROUP { Vec::new() } else { grp.split( LIST_SEPARATOR).collect() })
    }

    /// value of a `"<tag>_<value>"` group (see [`FilenameBuilder::push_tagged`])
    pub fn tagged (&self, idx: usize, tag: &str)->FilenameParseResult<&'a str> {
        let grp = self.group( idx)?;
        grp.strip_prefix( tag).and_then( |s| s.strip_prefix('_')).filter( |s| !s.is_empty())
            .ok_or_else( || self.err( idx, format!("not a '{tag}_..' group")))
    }

    pub fn float (&self, idx: usize)->FilenameParseResult<f64> {
        self.parse_num( idx, self.group( idx)?, "float")
    }

    /// float with given unit suffix (see [`FilenameBuilder::push_float_unit`])
    pub fn float_unit (&self, idx: usize, unit: &str)->FilenameParseResult<f64> {
        let s = self.strip_unit( idx, self.group( idx)?, unit)?;
        self.parse_num( idx, s, "float")
    }

    pub fn int (&self, idx: usize)->FilenameParseResult<i64> {
        self.parse_num( idx, self.group( idx)?, "integer")
    }

    /// unsigned (possibly zero padded) integer
    pub fn uint (&self, idx: usize)->FilenameParseResult<u64> {
        self.parse_num( idx, self.group( idx)?, "unsigned integer")
    }

    /// length in meters with "m" suffix
    pub fn length (&self, idx: usize)->FilenameParseResult<Length> {
        Ok( Length::new::<meter>( self.float_unit( idx, "m")?) )
    }

    /// `"<width>x<height>"` dimensions
    pub fn dims (&self, idx: usize)->FilenameParseResult<(u32,u32)> {
        let grp = self.group( idx)?;
        let (w,h) = grp.split_once('x').ok_or_else( || self.err( idx, "not a '<width>x<height>' group"))?;
        Ok( (self.parse_num( idx, w, "width")?, self.parse_num( idx, h, "height")?) )
    }

    /// `"<x>_<y>"` resolution pair
    pub fn res (&self, idx: usize)->FilenameParseResult<(f64,f64)> {
        let v = self.floats::<2>( idx, self.group( idx)?, "resolution")?;
        Ok( (v[0], v[1]) )
    }

    fn floats<const N: usize> (&self, idx: usize, s: &str, what: &str)->FilenameParseResult<[f64;N]> {
        let mut v = [0.0; N];
        let mut split = s.split('_');
        for x in v.iter_mut() {
            let e = split.next().ok_or_else( || self.err( idx, format!("not enough {what} elements")))?;
            *x = self.parse_num( idx, e, what)?;
        }
        if split.next().is_some() { return Err( self.err( idx, format!("too many {what} elements"))) }
        Ok( v )
    }

    //--- dates and date-time-groups

    /// "YYYY-mm-dd" date
    pub fn date (&self, idx: usize)->FilenameParseResult<NaiveDate> {
        let grp = self.group( idx)?;
        NaiveDate::parse_from_str( grp, DATE).map_err( |e| self.err( idx, format!("invalid date: {e}")))
    }

    /// "YYYY-mm-dd" date as UTC start of day
    pub fn utc_date (&self, idx: usize)->FilenameParseResult<DateTime<Utc>> {
        Ok( self.date( idx)?.and_hms_opt( 0, 0, 0).unwrap().and_utc() ) // safe to unwrap (valid hms)
    }

    /// date-time-group with minute resolution and without time zone
    pub fn hm_dtg (&self, idx: usize)->FilenameParseResult<NaiveDateTime> { self.naive_dtg( idx, HM_DTG) }

    /// date-time-group with second resolution and without time zone
    pub fn hms_dtg (&self, idx: usize)->FilenameParseResult<NaiveDateTime> { self.naive_dtg( idx, HMS_DTG) }

    /// date-time-group with millisecond resolution and without time zone
    pub fn hmsf_dtg (&self, idx: usize)->FilenameParseResult<NaiveDateTime> { self.naive_dtg( idx, HMSF_DTG) }

    /// local date-time-group with minute resolution in the given time zone
    pub fn local_hm_dtg<Tz: TimeZone> (&self, idx: usize, tz: &Tz)->FilenameParseResult<DateTime<Tz>> {
        self.local_dtg( idx, tz, HM_DTG)
    }

    /// local date-time-group with second resolution in the given time zone
    pub fn local_hms_dtg<Tz: TimeZone> (&self, idx: usize, tz: &Tz)->FilenameParseResult<DateTime<Tz>> {
        self.local_dtg( idx, tz, HMS_DTG)
    }

    /// UTC date-time-group with minute resolution
    pub fn hmz_dtg (&self, idx: usize)->FilenameParseResult<DateTime<Utc>> { Ok( self.naive_dtg( idx, HMZ_DTG)?.and_utc()) }

    /// UTC date-time-group with second resolution
    pub fn hmsz_dtg (&self, idx: usize)->FilenameParseResult<DateTime<Utc>> { Ok( self.naive_dtg( idx, HMSZ_DTG)?.and_utc()) }

    /// UTC date-time-group with millisecond resolution
    pub fn hmsfz_dtg (&self, idx: usize)->FilenameParseResult<DateTime<Utc>> { Ok( self.naive_dtg( idx, HMSFZ_DTG)?.and_utc()) }

    fn naive_dtg (&self, idx: usize, fmt: &str)->FilenameParseResult<NaiveDateTime> {
        let grp = self.group( idx)?;
        NaiveDateTime::parse_from_str( grp, fmt).map_err( |e| self.err( idx, format!("invalid date-time-group: {e}")))
    }

    fn local_dtg<Tz: TimeZone> (&self, idx: usize, tz: &Tz, fmt: &str)->FilenameParseResult<DateTime<Tz>> {
        let dt = self.naive_dtg( idx, fmt)?;
        // ambiguous local times (DST end) resolve to the earlier one
        tz.from_local_datetime( &dt).earliest().ok_or_else( || self.err( idx, "non-existent local time"))
    }

    //--- durations

    /// `"<secs>s"` duration
    pub fn secs_duration (&self, idx: usize)->FilenameParseResult<Duration> {
        Ok( Duration::from_secs( self.unit_duration( idx, "s")?))
    }

    /// `"<minutes>min"` duration
    pub fn mins_duration (&self, idx: usize)->FilenameParseResult<Duration> {
        Ok( Duration::from_secs( self.unit_duration( idx, "min")? * 60))
    }

    /// `"<hours>h"` duration
    pub fn hours_duration (&self, idx: usize)->FilenameParseResult<Duration> {
        Ok( Duration::from_secs( self.unit_duration( idx, "h")? * 3600))
    }

    /// `"<days>d"` duration
    pub fn days_duration (&self, idx: usize)->FilenameParseResult<Duration> {
        Ok( Duration::from_secs( self.unit_duration( idx, "d")? * 24*3600))
    }

    /// duration with any of the "ms", "s", "min", "h" or "d" unit suffixes (see [`FilenameBuilder::push_duration`])
    pub fn duration (&self, idx: usize)->FilenameParseResult<Duration> {
        let grp = self.group( idx)?;
        let n = |s: &str| self.parse_num::<u64>( idx, s, "duration");

        if let Some(s) = grp.strip_suffix("ms") { Ok( Duration::from_millis( n(s)?)) }
        else if let Some(s) = grp.strip_suffix("min") { Ok( Duration::from_secs( n(s)? * 60)) }
        else if let Some(s) = grp.strip_suffix('s') { Ok( Duration::from_secs( n(s)?)) }
        else if let Some(s) = grp.strip_suffix('h') { Ok( Duration::from_secs( n(s)? * 3600)) }
        else if let Some(s) = grp.strip_suffix('d') { Ok( Duration::from_secs( n(s)? * 24*3600)) }
        else { Err( self.err( idx, "no duration unit suffix")) }
    }

    fn unit_duration (&self, idx: usize, unit: &str)->FilenameParseResult<u64> {
        let s = self.strip_unit( idx, self.group( idx)?, unit)?;
        self.parse_num( idx, s, "duration")
    }

    //--- spatial

    /// `"<west>_<south>_<east>_<north>"` GeoRect (degrees)
    pub fn geo_rect (&self, idx: usize)->FilenameParseResult<GeoRect> {
        let [west,south,east,north] = self.floats::<4>( idx, self.group( idx)?, "GeoRect")?;

        if west < -180.0 || west > 180.0 { return Err( self.err( idx, "west outside range")) }
        if south < -90.0 || south > 90.0 { return Err( self.err( idx, "south outside range")) }
        if east < -180.0 || east > 180.0 { return Err( self.err( idx, "east outside range")) }
        if north < -90.0 || north > 90.0 { return Err( self.err( idx, "north outside range")) }

        Ok( GeoRect::from_wsen_degrees( west, south, east, north) )
    }

    /// `"<west>_<south>_<east>_<north>"` BoundingBox (any units)
    pub fn bbox (&self, idx: usize)->FilenameParseResult<BoundingBox<f64>> {
        let [west,south,east,north] = self.floats::<4>( idx, self.group( idx)?, "BoundingBox")?;
        Ok( BoundingBox { west, south, east, north } )
    }

    /// `"<lon>_<lat>"` GeoPoint (degrees)
    pub fn geo_point (&self, idx: usize)->FilenameParseResult<GeoPoint> {
        let [lon,lat] = self.floats::<2>( idx, self.group( idx)?, "GeoPoint")?;

        if lon < -180.0 || lon > 180.0 { return Err( self.err( idx, "longitude outside range")) }
        if lat < -90.0 || lat > 90.0 { return Err( self.err( idx, "latitude outside range")) }

        Ok( GeoPoint::from_lon_lat_degrees( lon, lat) )
    }

    /// `"epsg_<number>"` spatial reference system
    pub fn epsg (&self, idx: usize)->FilenameParseResult<u32> {
        let epsg: u32 = self.parse_num( idx, self.tagged( idx, "epsg")?, "EPSG number")?;
        if epsg < 1024 || epsg > 32766 { return Err( self.err( idx, "EPSG number out of range")) }
        Ok( epsg )
    }

    /// `"utm_<zone><MGRS latitude band>"` UTM zone
    pub fn utm_zone (&self, idx: usize)->FilenameParseResult<UtmZone> {
        self.parse_utm_zone( idx, self.tagged( idx, "utm")?)
    }

    /// `"utm_<zone><MGRS latitude band>_<west>_<south>_<east>_<north>"` UtmRect (meters)
    pub fn utm_rect (&self, idx: usize)->FilenameParseResult<UtmRect> {
        let s = self.tagged( idx, "utm")?;
        let (zone, wsen) = s.split_once('_').ok_or_else( || self.err( idx, "no UtmRect bounds"))?;
        let utm_zone = self.parse_utm_zone( idx, zone)?;
        let [west,south,east,north] = self.floats::<4>( idx, wsen, "UtmRect")?;
        Ok( UtmRect::from_wsen_meters( west, south, east, north, utm_zone) )
    }

    fn parse_utm_zone (&self, idx: usize, s: &str)->FilenameParseResult<UtmZone> {
        let band = s.chars().last().ok_or_else( || self.err( idx, "no UTM zone"))?;
        if !matches!( band, 'C'..='X') || band == 'I' || band == 'O' { return Err( self.err( idx, "invalid UTM latitude band")) }
        let zone: u32 = self.parse_num( idx, &s[..s.len()-1], "UTM zone")?;
        if zone < 1 || zone > 60 { return Err( self.err( idx, "UTM zone out of range")) }
        Ok( UtmZone { zone, band } )
    }

    //--- misc

    /// 16 hex digit hash (see [`FilenameBuilder::push_hash`])
    pub fn hash (&self, idx: usize)->FilenameParseResult<u64> {
        let grp = self.group( idx)?;
        if grp.len() != 16 { return Err( self.err( idx, "hash does not have 16 hex digits")) }
        u64::from_str_radix( grp, 16).map_err( |_| self.err( idx, "invalid hash"))
    }
}

/// compute the [`FilenameBuilder::push_hash`] value of `value` (e.g. to compare with [`FilenameParser::hash`])
pub fn fname_hash<T: Hash + ?Sized> (value: &T)->u64 {
    let mut hasher = FnvHasher::default();
    value.hash( &mut hasher);
    hasher.finish()
}

/* #endregion parser */
