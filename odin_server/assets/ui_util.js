/*
 * Copyright (c) 2023, United States Government, as represented by the
 * Administrator of the National Aeronautics and Space Administration.
 * All rights reserved.
 *
 * The RACE - Runtime for Airspace Concept Evaluation platform is licensed
 * under the Apache License, Version 2.0 (the "License"); you may not use
 * this file except in compliance with the License. You may obtain a copy
 * of the License at http://www.apache.org/licenses/LICENSE-2.0.
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

/**
 * return the relative asset path of the provided url.
 * Can be used to register module specific actions (e.g. websocket handlers)
 * Example: "http://localhost:9009/basic_globe/asset/odin_cesium/odin_cesium.js" -> "odin_cesium/odin_cesium.js"
 */
export function asset_path(url) {
    let idx = url.indexOf("/asset/");
    if (idx >= 0) {
        return url.substring(idx+7);
    } else {
        return url;
    }
}

export function filename(path) {
    let idx = path.lastIndexOf('/');
    return path.substring(idx+1);
}

// allows number extensions and minified web and standard compression 2-dot extensions
const RE_EXT = /\.(?:(?:min\.(?:js|css|html))|(?:[^.]+(?:\.(?:gz|bz2|xz|zst|lz|lzma))?))$/;

export function stripExtension(fname) {
    let idx = fname.search(RE_EXT);
    return (idx < 0) ? fname : fname.substring(0, idx);
}

export function extension(fname) {
    let idx = fname.search(RE_EXT);
    return idx < 0 ? "" : fname.substring(idx + 1);
}

/**
 * a simple (extended) glob pattern to RegExp translator
 * we handle the Java PathMatcher glob syntax
 */
export function glob2regexp(globPattern) {
    var len = globPattern.length;
    var buf = "^";
    var inAltGroup = false;

    for (var i = 0; i < len; i++) {
        var c = globPattern[i];

        switch (c) {
            // special regex chars that have no glob meaning and need to be escaped
            case "!": case "$": case "(": case ")": case "+": case ".": case "^": case "/":
                buf += "\\";
                buf += c;
                break;

                // simple one-to-one translations of special chars
            case "?":
                buf += ".";
                break;

                // state change
            case "{":
                buf += "(";
                inAltGroup = true;
                break;
            case "}":
                buf += ")";
                inAltGroup = false;
                break;

                // state dependent translation
            case ",":
                if (inAltGroup) buf += "|";
                else buf += c;
                break;

                // the complex case - substring wildcards (both '*' and '**')
            case "*":
                buf += "(?:[^/]*/?)"; // needs to be non-greedy
                i++;
                if (i < len && globPattern[i] == "*") {
                    buf += "*";
                } else {
                    i--;
                }
                break;

                // the rest is added verbatim
            default:
                buf += c;
        }
    }

    buf += "$"; // we match whole path strings
    return new RegExp(buf);
}

/**
 * ODIN filename support
 */

// extract groups (0-based) from ODIN filenames. Can be used in `setListItemDisplayColumns()`
export function odinFnameGroup(fname, n) {
    let i = 0;
    let j = -2;
    while (n >= 0) {
        i = j + 2;
        j = fname.indexOf("__", i);
        if (j < 0) {
            if (n > 0) return null; // not enough groups
            if (n == 0) break; // requested group
        }
        n--;
    }

    if (j >= 0) {
        return fname.substring(i, j);
    } else { // last group, no ending "__" separator
        let j = fname.search(RE_EXT);
        if (j > 0) { // there is an extension
            return fname.substring(i, j);
        } else { //no extension
            return fname.substring(i, fname.length);
        }
    }
}

// return the filename without extension and "__" group separators replaced with a more readable "・" (katakana middle dot)
// this can be used to make Lists with ODIN filenames more readable without breaking out groups
export function odinFnameDotted(fname) {
    let i = fname.search(RE_EXT);
    if (i < 0) i = fname.length;
    return fname.substring(0, i).replaceAll("__", "・"); //   "⋅"
}

/**
 * CSS conversions
 */
const lengthConverters = {
    //--- absolute sizes
    'px': value => value,
    'cm': value => value * 38,
    'mm': value => value * 3.8,
    'q': value => value * 0.95,
    'in': value => value * 96,
    'pc': value => value * 16,
    'pt': value => value * 1.333333,

    //--- relative sizes
    'rem': value => value * parseFloat(getComputedStyle(document.documentElement).fontSize),
    'em': value => value * parseFloat(getComputedStyle(target).fontSize),
    'vw': value => value / 100 * window.innerWidth,
    'vh': value => value / 100 * window.innerHeight
};

const lengthPattern = new RegExp(`^ *([\-\+]?(?:\\d+(?:\\.\\d+)?))(px|cm|mm|q|in|pc|pt|rem|em|vw|vh)$`, 'i');


export function convertCSSsizeToPx(cssValue, target) {
    target = target || document.body;

    const matches = cssValue.match(lengthPattern);

    if (matches) {
        const value = Number(matches[1]); // the number part of the match
        const unit = matches[2].toLocaleLowerCase(); // the unit part of the match
        const conv = lengthConverters[unit];
        if (conv) return conv(value);
    }

    return cssValue;
}

/**
 * utf-8 encoding
 */
export function toUtf8Array(str) {
    var utf8 = [];
    for (var i = 0; i < str.length; i++) {
        var c = str.charCodeAt(i);
        if (c < 0x80) utf8.push(c);
        else if (c < 0x800) {
            utf8.push(0xc0 | (c >> 6), 0x80 | (c & 0x3f));
        } else if (c < 0xd800 || c >= 0xe000) {
            utf8.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 0x3f), 0x80 | (c & 0x3f));
        } else {
            i++;
            c = ((c & 0x3ff) << 10) | (str.charCodeAt(i) & 0x3ff);
            utf8.push(0xf0 | (c >> 18), 0x80 | ((c >> 12) & 0x3f), 0x80 | ((c >> 6) & 0x3f), 0x80 | (c & 0x3f));
        }
    }
    return utf8;
}

//--- string matching

const pathRegex = /^(.+)\/([^\/]+)$/;

export function matchPath(path) {
    return path.match(pathRegex);
}

//--- number formatting

export function degString (rad) {
    return f_0.format( toDegrees(rad));
}

export function maxString (str, maxLen) {
    if (str && str.length > maxLen) {
        return str.substring(0, maxLen-1) + '…';
    }
    return str;
}

export const f_0 = new Intl.NumberFormat('en-US', { notation: 'standard', maximumFractionDigits: 0, minimumFractionDigits: 0 });
export const f_1 = new Intl.NumberFormat('en-US', { notation: 'standard', maximumFractionDigits: 1, minimumFractionDigits: 1 });
export const f_2 = new Intl.NumberFormat('en-US', { notation: 'standard', maximumFractionDigits: 2, minimumFractionDigits: 2 });
export const f_3 = new Intl.NumberFormat('en-US', { notation: 'standard', maximumFractionDigits: 3, minimumFractionDigits: 3 });
export const f_4 = new Intl.NumberFormat('en-US', { notation: 'standard', maximumFractionDigits: 4, minimumFractionDigits: 4 });
export const f_5 = new Intl.NumberFormat('en-US', { notation: 'standard', maximumFractionDigits: 5, minimumFractionDigits: 5 });

const f_N = [f_0, f_1, f_2, f_3, f_4, f_5];

export const fg_0 = new Intl.NumberFormat('en-US', { notation: 'standard', useGrouping: 'always', maximumFractionDigits: 0, minimumFractionDigits: 0 });
export const fg_1 = new Intl.NumberFormat('en-US', { notation: 'standard', useGrouping: 'always', maximumFractionDigits: 1, minimumFractionDigits: 1 });
export const fg_2 = new Intl.NumberFormat('en-US', { notation: 'standard', useGrouping: 'always', maximumFractionDigits: 2, minimumFractionDigits: 2 });
export const fg_3 = new Intl.NumberFormat('en-US', { notation: 'standard', useGrouping: 'always', maximumFractionDigits: 3, minimumFractionDigits: 3 });
export const fg_4 = new Intl.NumberFormat('en-US', { notation: 'standard', useGrouping: 'always', maximumFractionDigits: 4, minimumFractionDigits: 4 });
export const fg_5 = new Intl.NumberFormat('en-US', { notation: 'standard', useGrouping: 'always', maximumFractionDigits: 5, minimumFractionDigits: 5 });

const fg_N = [fg_0, fg_1, fg_2, fg_3, fg_4, fg_5];


export const fmax_0 = new Intl.NumberFormat('en-US', { notation: 'standard', maximumFractionDigits: 0 });
export const fmax_1 = new Intl.NumberFormat('en-US', { notation: 'standard', maximumFractionDigits: 1 });
export const fmax_2 = new Intl.NumberFormat('en-US', { notation: 'standard', maximumFractionDigits: 2 });
export const fmax_3 = new Intl.NumberFormat('en-US', { notation: 'standard', maximumFractionDigits: 3 });
export const fmax_4 = new Intl.NumberFormat('en-US', { notation: 'standard', maximumFractionDigits: 4 });
export const fmax_5 = new Intl.NumberFormat('en-US', { notation: 'standard', maximumFractionDigits: 5 });


export function formatNullable(value, fmt) {
    return (typeof value === "undefined") ? "-" : fmt.format(value);
}

//--- position formatting

export function degreesToString(arr, fmt=fmax_5) {
    let s = "";
    arr.forEach( v=> {
        if (s.length > 0) s += ",";
        s += fmt.format(v);
    });
    return s;
}

export function toLatLonString(lat, lon, decimals = 5) {
    let i = decimals > 5 ? 5 : (decimals < 0) ? 0 : decimals;
    let fmt = f_N[i];
    let sLat = fmt.format(lat);
    let sLon = fmt.format(lon);
    return sLat + ',' + sLon;
}

//--- string formatting

export function toRightAlignedString(n, minChars) {
    let s = n.toString();
    if (s.length < minChars) s = ' '.repeat(minChars - s.length) + s;
    return s;
}

//--- unit conversions

export function metersPerSecToKnots(spd) {
    return (spd * 1.94384449);
}

export function metersToFlightLevel(alt) {
    return Math.round(alt * 0.00656167979) * 5;
}

export function squareMetersToAcres(area) {
    return (area * 0.000247105381);
}

export function squareKilometersToAcres(area) {
    return (area * 247.105381);
}

export function squareMetersToHectares(area) {
    return area/10000.0;
}

export function acresToSquareMiles (area) {
    return area/640;
}

export function metersToUsMiles (len) {
    return len / 1609.344;
}

export function usMilesToMeters (len) {
    return len * 1609.344;
}

export function metersToYards (len) {
    return len / metersPerYard;
}

export function metersToFeet (len) {
    return len / 0.3048;
}

export function feetToMeters (len){
    return len * 0.3048;
}

export function metersToNauticalMiles (len) {
    return len / 1852;
}

export function nauticalMilesToMeters (len) {
    return len * 1852;
}


//--- date utilities

export const MILLIS_IN_DAY = 86400000;
export const MILLIS_IN_HOUR = 3600000;

export function days(n) {
    return n * MILLIS_IN_DAY;
}

export function hours(n) {
    return n * MILLIS_IN_HOUR;
}

export function hoursFromMillis (n) {
    return n / MILLIS_IN_HOUR;
}

export function minutes(n) {
    return n * 60000;
}

export function seconds(n) {
    return n * 1000;
}

function toZeroPaddedString(num,len=2) {
    return num.toString().padStart(len,'0');
}

// YYYY-MM-DD-HHmm (datetime in filesystem compatible encoding)
export function toYYYYMMDDhhmmZString(timestamp,withSeconds=false, withZ=false) {
    let date = new Date(timestamp);

    let ts = date.getUTCFullYear().toString();
    ts += '-';
    ts += toZeroPaddedString(date.getUTCMonth()+1);
    ts += '-';
    ts += toZeroPaddedString(date.getUTCDate());
    ts += '-';
    ts += toZeroPaddedString(date.getUTCHours());
    ts += toZeroPaddedString(date.getUTCMinutes());

    if (withSeconds) {
        ts += toZeroPaddedString(date.getUTCSeconds());
    }

    if (withZ) {
        ts += "Z";
    }

    return ts;
}

//--- ODIN filename convention groups (keep in sync with odin_common::fname::FilenameBuilder)

// sanitized string group, see FilenameBuilder::push_str (empty results are encoded as "-")
export function toFnameGroup(s) {
    let res = "";
    for (let c of s) {
        if (/[A-Za-z0-9.]/.test(c)) { /* keep */ }
        else if ("-/\\:".includes(c)) { c = "-"; }
        else if ("_ \t,;".includes(c)) { c = "_"; }
        else if ("()[]{}<>'\"`".includes(c)) { continue; }
        else { c = "-"; }

        if ((c == "_" || c == ".") && res.length == 0) continue; // no leading '_' or '.'
        if (c == "_" && res.endsWith("_")) continue; // no embedded "__"
        res += c;
    }
    while (res.endsWith("_") || res.endsWith(".")) res = res.slice(0, -1);
    return res.length > 0 ? res : "-";
}

// UTC date-time-group with second resolution, e.g. "2026-12-20-200507z", see FilenameBuilder::push_hmsz_dtg
export function toFnameHmszDtg(timestamp) {
    return toYYYYMMDDhhmmZString(timestamp, true, false) + "z";
}

// UTC date-time-group with minute resolution, e.g. "2026-12-20-2005z", see FilenameBuilder::push_hmz_dtg
export function toFnameHmzDtg(timestamp) {
    return toYYYYMMDDhhmmZString(timestamp, false, false) + "z";
}

function toFnameFloat(x, decimals) {
    let s = x.toFixed(decimals);
    return /^-[0.]+$/.test(s) ? s.substring(1) : s; // no "-0.00"
}

// "<lon>_<lat>" group, see FilenameBuilder::push_geo_point
export function toFnameGeoPoint(lon, lat, decimals) {
    return `${toFnameFloat(lon, decimals)}_${toFnameFloat(lat, decimals)}`;
}

export function toISOString(timestamp, withSeconds = false) {
    let ds = new Date(timestamp).toISOString();
    if (!withSeconds) {
        ds = ds.substring(0, 16) + 'Z';
    }
    return ds;
}

export function fromISOString(ds) {
    return Date.parse(ds);
}

// [h+]:mm:ss
export function toHMSTimeString(millis) {
    let s = Math.floor(millis / 1000) % 60;
    let m = Math.floor(millis / 60000) % 60;
    let h = Math.floor(millis / 3600000);

    let ts = h.toString();
    ts += ':';
    if (m < 10) ts += '0';
    ts += m;
    ts += ':';
    if (s < 10) ts += '0';
    ts += s;

    return ts;
}

export function timeZone(tz) {
    if (!tz) return 'UTC';
    else if (tz == "local") return Intl.DateTimeFormat().resolvedOptions().timeZone;
    else return tz;
}

//hour12: false does show 24:xx on Chrome

const defaultDateTimeFormat = new Intl.DateTimeFormat('en-US', {
    timeZone: 'UTC',
    month: '2-digit',
    day: '2-digit',
    year: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
    hourCycle: 'h23',
    timeZoneName: 'short'
});

const defaultDateHMTimeFormat = new Intl.DateTimeFormat('en-US', {
    timeZone: 'UTC',
    month: '2-digit',
    day: '2-digit',
    year: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    hourCycle: 'h23',
    timeZoneName: 'short'
});

const defaultLocalDateTimeFormat = new Intl.DateTimeFormat('en-US', {
    month: '2-digit',
    day: '2-digit',
    year: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
    hourCycle: 'h23'
});

const defaultLocalDateHMTimeFormat = new Intl.DateTimeFormat('en-US', {
    month: '2-digit',
    day: '2-digit',
    year: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    hourCycle: 'h23'
});

const defaultLocalDateFormat = new Intl.DateTimeFormat('en-US', {
    month: '2-digit',
    day: '2-digit',
    year: '2-digit'
});

const defaultLocalMDDateFormat = new Intl.DateTimeFormat('en-US', {
    month: '2-digit',
    day: '2-digit'
});

const defaultTimeFormat = new Intl.DateTimeFormat('en-US', {
    timeZone: 'UTC',
    hour: 'numeric',
    minute: 'numeric',
    second: 'numeric',
    hourCycle: 'h23',
    timeZoneName: 'short'
});

const defaultLocalTimeFormat = new Intl.DateTimeFormat('default', {
    hour: 'numeric',
    minute: 'numeric',
    second: 'numeric',
    hourCycle: 'h23'
});

const defaultLocalHMTimeFormat = new Intl.DateTimeFormat('default', {
    hour: 'numeric',
    minute: 'numeric',
    hourCycle: 'h23'
});


export function timeFormat(timeOpts) {
    let to;
    if (!timeOpts) {
        to = defaultTimeFormat;
    } else {
        to = timeOpts;
        if (!to.timeZone) to.timeZone = 'UTC';
        if (!to.timeZoneName) to.timeZoneName = 'short';
    }

    return new Intl.DateTimeFormat('en-US', to);
}

export function toLocalDateString(d) {
    return toFormattedDateTimeString(d, defaultLocalDateFormat);
}

export function toFormattedDateTimeString (d,fmt) {
    return (d) ? fmt.format(d) : "-";
}

export function toDateTimeString(d) {
    return toFormattedDateTimeString(d, defaultDateTimeFormat);
}

export function toDateHMTimeString(d) {
    return toFormattedDateTimeString(d, defaultDateHMTimeFormat);
}

export function toLocalDateTimeString(d) {
    return toFormattedDateTimeString(d, defaultLocalDateTimeFormat);
}

export function toLocalDateHMTimeString(d) {
    return toFormattedDateTimeString(d, defaultLocalDateHMTimeFormat);
}

export function toTimeString(d) {
    return toFormattedDateTimeString(d, defaultTimeFormat);
}

export function toLocalTimeString(d) {
    return toFormattedDateTimeString(d, defaultLocalTimeFormat);
}

export function toLocalHMTimeString(d) {
    return toFormattedDateTimeString(d, defaultLocalHMTimeFormat);
}

export function toLocalMDHMString(d) {
    if (d) {
        return defaultLocalMDDateFormat.format(d) + " " + defaultLocalHMTimeFormat.format(d);
    } else return "-";
}

export function toLocalMDHMSString(d) {
    if (d) {
        return defaultLocalMDDateFormat.format(d) + " " + defaultLocalTimeFormat.format(d);
    } else return "-";
}

export function isUndefinedDateTime(d) {
    return d == Number.MIN_SAFE_INTEGER;
}

export function dayOfYear (d) {
    let date = (typeof d === "object") ? d : new Date(d);
    return (Date.UTC(date.getFullYear(), date.getMonth(), date.getDate()) - Date.UTC(date.getFullYear(), 0, 0)) / 24 / 60 / 60 / 1000;
}

export function hoursBetween (d1,d2) {
    return (d2 - d1) / 3600000;
}

//--- string interning support

const _uiInterned = new Map();

export function intern(s) {
    let sInterned = _uiInterned.get(s);
    if (!sInterned) {
        _uiInterned.set(s, s);
        return s;
    } else {
        return sInterned;
    }
}

//--- type tests

export function isDefined(v) {
    return !(typeof v === 'undefined');
}

export function isNumber(v) {
    return Number.isFinite(v);
}

export function isString(obj) {
    return (typeof obj === 'string' || obj instanceof String);
}

export function isHtmlElementWithType(obj, expectedTag) {
  if (!(obj instanceof HTMLElement)) {
    return false;
  }

  return obj.tagName.toUpperCase() === expectedTag.toUpperCase();
}

//--- geo & math

export const metersPerUsMile = 1609.344;
export const yardsPerUsMile = 1760;
export const metersPerYard = 0.9144;
export const metersPerFeet = 0.3048;

export const meanEarthRadius = 6371000.0; // in meters
const e2_wgs84 = 0.00669437999014;
const a_wgs84 = 6378137.0;
const mrcNom_wgs84 = a_wgs84 * (1.0 - e2_wgs84);

const rad2deg = 180.0 / Math.PI;

export function degrees360 (deg) {
    let x = deg % 360.0;
    return (x < 0.0) ?  360.0 + x : x;
}

export function degrees180 (deg) {
    let x = deg % 360.0;

    if (x < -180.0) { return 360.0 + x; }
    else if (x > 180.0) { return x - 360.0; }
    else { return x; }
}

export function degrees90 (deg) {
    let x = deg % 360.0;

    if (x < -90.0) { return -180.0 - x; }
    else if (x > 90.0) { return 180.0 - x; }
    else { return x; }
}

export function toRadians(deg) {
    return deg / rad2deg;
}

export function toDegrees(rad) {
    return rad * rad2deg;
}

export function rectToRadians (rect) {
    rect.west = toRadians(rect.west);
    rect.south = toRadians(rect.south);
    rect.east = toRadians(rect.east);
    rect.north = toRadians(rect.north);
}

export function toRadiansRect (rect) {
    return {
        west:  toRadians(rect.west),
        south: toRadians(rect.south),
        east:  toRadians(rect.east),
        north: toRadians(rect.north)
    };
}

export function rectToDegrees (rect) {
    rect.west  = toDegrees(rect.west);
    rect.south = toDegrees(rect.south);
    rect.east  = toDegrees(rect.east);
    rect.north = toDegrees(rect.north);
}

export function toDegreesRect (rect) {
    return {
        west:  toDegrees(rect.west),
        south: toDegrees(rect.south),
        east:  toDegrees(rect.east),
        north: toDegrees(rect.north)
    };
}

const sin = Math.sin;
const cos = Math.cos;
const tan = Math.tan;
const asin = Math.asin;
const acos = Math.acos;
const sqrt = Math.sqrt;
const atan2 = Math.atan2;

export function sin2(rad) {
    let x = Math.sin(rad);
    return x * x;
}
export function cos2(rad) {
    let x = Math.cos(rad);
    return x * x;
}
export function tan2(rad) {
    let x = Math.tan(rad);
    return x * x;
}

export function pow2(x) {
    return x*x;
}

export function anyNaN(...numbers) {
    for (let x of numbers) {
        if (Number.isNaN(x)) return true;
    }

    return false;
}

export function checkLat (deg) {
    return (!Number.isNaN(deg) && deg >= -90.0 && deg <= 90.0);
}

export function checkLon (deg) {
    return (!Number.isNaN(deg) && deg >= -180.0 && deg <= 180.0);
}

export function meanRadiusOfCurvature(latDeg) {
    return mrcNom_wgs84 / Math.pow(1.0 - e2_wgs84 * sin2(toRadians(latDeg)), 1.5);
}

export function deltaDeg(latDeg, length) {
    return length / meanRadiusOfCurvature(latDeg);
}

export function roundToNearest(x, d) {
    return Math.round(x / d) * d;
}

export function roundToDecimals(x, d) {
    let e = Math.pow(10, Math.floor(d));
    return Math.round(x * e) / e;
}

export function formatLatLon(latDeg, lonDeg, digits) {
    let fmt = f_N[digits];
    return fmt.format(latDeg) + " " + fmt.format(lonDeg);
}

export function formatFloat(v, digits) {
    let fmt = f_N[digits];
    return fmt.format(v);
}

export function formatGroupedFloat(v, digits) {
    let fmt = fg_N[digits];
    return fmt.format(v);
}

export function lengthString (meters, isMetric) {
    if (isMetric) {
        if (meters > 100000) { // above 100km -> rounded to km
            return `${Math.round(meters / 1000)} km`;
        } else if (meters > 1000) { // above 1km -> rounded to 100m
            return `${Math.round(meters / 100)/10 } km`;
        } else { // below 1km -> rounded m
            return `${Math.round(meters)} m`;
        }
    } else {
        let mi = metersToUsMiles(meters);
        if (mi > 100) { // > 100mi -> rounded mi
            return `${Math.round(mi)} mi`
        } else if (mi > 1) { // > 1mi -> rounded to 1/10 mi
            return `${Math.round(mi * 10)/10} mi`;
        } else { // < 1mi -> rounded yd
            return `${Math.round(metersToYards(meters))} yd`;
        }
    }
}

export function areaString (meters2, isMetric) {
    if (isMetric) {
        if (meters2 > 100000000) { // > 10x10km -> rounded km²
            return `${Math.round(meters2/1000000)} km²`;
        } else if (meters2 > 10000) { // > 100x100m -> rounded to 1/10 ha
            return `${Math.round(meters2 / 1000) /10} ha`;
        } else { // < 100x100m -> rounded m²
            return `${Math.round(meters2)} m²`;
        }
    } else {
        let ac = squareMetersToAcres(meters2);
        if (ac > 2589988) { // > 100 mi² -> rounded mi²
            return `${Math.round(ac/25899.88110336)} mi²`
        } else if (ac > 100) { // > 100 ac -> rounded ac
            return `${Math.round(ac)} ac`;
        } else { // < 100 ac -> rounded to 1/10 ac
            return `${Math.round(ac * 10)/10} ac`;
        }
    }
}

// WGS84 approximation for latitude delta in degrees for given meridional distance in meters (Bowring approximation)
export function deltaLatDegForDistance (s, latDeg) {
    let lat = latDeg / rad2deg;
    return s / (111132.92 - 559.82 * cos(lat * 2.0) + 1.175 * cos(lat * 4.0) - 0.0023 * cos(lat * 6.0));
}

// WGS84 approximation for longitude delta for given parallel distance in meters (Bowring approximation)
export function deltaLonDegForDistance (s, latDeg) {
    let lat = latDeg / rad2deg;
    return s / (111412.84 * cos(lat) - 93.5 * cos(lat * 3.0) + 0.118 * cos(lat * 5.0));

}

export function distanceBetweenGeoPoints (p1, p2) {
    return distanceBetweenGeoPos( p1.lon, p1.lat, p2.lon, p2.lat);
}

// along great circle, in meters
export function distanceBetweenGeoPos (lon1Deg, lat1Deg, lon2Deg, lat2Deg) {
    let lat1 = toRadians(lat1Deg);
    let lon1 = toRadians(lon1Deg);
    let lat2 = toRadians(lat2Deg);
    let lon2 = toRadians(lon2Deg);
    return distanceBetweenGeoPosRadians( lon1, lat1, lon2, lat2);
}

export function distanceBetweenGeoPosRadians(lon1, lat1, lon2, lat2) {
    let dLat = lat2 - lat1;
    let dLon = lon2 - lon1;
    let a = sin2(dLat/2.0) + cos(lat1) * cos(lat2) * sin2(dLon/2.0);
    let c = 2.0 * atan2( sqrt(a), sqrt(1.0 - a));
    return meanEarthRadius * c;
}

export function distanceOverGeoPoints (points) {
    let l = 0;
    for (let i=1; i<points.length; i++) {
        l += distanceBetweenGeoPoints( points[i-1], points[i]);
    }
    return l;
}

// law of cos  based on 2 Cartesian3 points on the surface
// d^2 = 2 R^2 - 2R^2 cos 𝞪  -> 𝞪 = acos( 1 - d^2/2R^2)
export function gcDistanceBetweenECEF (p1, p2) {
    let dx = p2.x - p1.x;
    let dy = p2.y - p1.y;
    let dz = p2.z - p1.z;
    let d = sqrt( dx*dx + dy*dy + dz*dz );

    //let d = Cesium.Cartesian3.distance( p1, p2);
    let r = meanEarthRadius; // mean earth radius in m

    let a = acos( 1 - (d*d)/(2*r*r) );
    return a * r;
}


export function gcEndPosDegrees (lonDeg, latDeg, initialBearingDeg, dist) {
    let p = gcEndPosRadians( toRadians(lonDeg), toRadians(latDeg), toRadians(initialBearingDeg), dist);
    return {lon: degrees180( toDegrees( p.longitude)), lat: degrees90( toDegrees( p.latitude))};
}

export function gcEndPosRadians (longitude, latitude, initialBearing, dist) {
    let λ1 = longitude;
    let φ1 = latitude;
    let θ = (dist > 0.0) ? initialBearing : initialBearing + Math.PI;
    let δ = dist / meanEarthRadius;

    let sin_φ1 = sin(φ1);
    let cos_δ = cos(δ);
    let cos_φ1sin_δ = cos(φ1) * sin(δ);

    let φ2 = asin( sin_φ1 * cos_δ + cos_φ1sin_δ * cos(θ));
    let λ2 = λ1 + atan2( sin(θ) * cos_φ1sin_δ, cos_δ - sin_φ1 * sin(φ2));

    return {longitude: λ2, latitude: φ2};
}

/**
 * calculate area of spherical polygon given as geodetic coordinates (lon,lat in degrees)
 * see Chamberlain, R.G., Duquette W.H.
 * Some Algorithms for Polygons on a Sphere,
 * AGU 2007
 */
export function geoPolygonArea (geoPoints) {
    const c = -20294820500000; // - R^2/2

    // account for potential closing point
    const iMax = (geoPoints[0] == geoPoints[geoPoints.length-1]) ? geoPoints.length - 2 : geoPoints.length-1;

    let sum = 0.0;
    let pPrev = geoPoints[iMax];
    for (let i=0; i<=iMax; i++) {
        let p = geoPoints[i];
        let pNext = (i==iMax) ? geoPoints[0] : geoPoints[i+1];
        sum += (toRadians(pNext.lon) - toRadians(pPrev.lon)) * Math.sin( toRadians(p.lat));
        pPrev = p;
    }
    return Math.abs(c * sum);
}


export function ecefPolygonArea (points) {
    const c = -20294820500000; // - R^2/2

    // account for potential closing point
    const iMax = (points[0] == points[points.length-1]) ? points.length - 2 : points.length-1;

    let u = points[0];
    let p0 = ecefToGeo( u.x, u.y, u.z);

    u = points[iMax];
    let pPrev = ecefToGeo( u.x, u.y, u.z);

    let pNext;
    let sum = 0.0;

    for (let i=0; i<=iMax; i++) {
        let p = (i==0) ? p0 : pNext;

        if (i == iMax) {
            pNext = p0;
        } else {
            u = points[i+1];
            pNext = ecefToGeo( u.x, u.y, u.z);
        }

        sum += (pNext.lon - pPrev.lon) * Math.sin(p.lat);
        pPrev = p;
    }
    return Math.abs(c * sum);
}

// rect is west,south,east,north in radians
export function rectArea(rect) {
    const r2 = 40589641000000;
    return Math.abs(r2 * (Math.sin(rect.north) - Math.sin(rect.south)) * (rect.east - rect.west));
}

export function geoRectArea (geoRect) {
    let west = toRadians( geoRect.west);
    let south = toRadians( geoRect.south);
    let east = toRadians( geoRect.east);
    let north = toRadians( geoRect.north);
    return rectArea( { west, south, east, north });
}

// naive center
export function centerLonLat (geoPoints) {
    let lon = 0;
    let lat = 0;

    geoPoints.forEach( p=> {
        lon += p.lon;
        lat += p.lat;
    });

    lon /= geoPoints.length;
    lat /= geoPoints.length;

    return { lon, lat };
}

export function toGeoArray (points) {
    return points.map( (p)=> ecefToGeo( p.x, p.y, p.z));
}

 /**
   * Olson, D. K. (1996).
   * "Converting Earth-Centered, Earth-Fixed Coordinates to Geodetic Coordinates"
   * IEEE Transactions on Aerospace and Electronic Systems, 32(1), 473–476. https://doi.org/10.1109/7.481290
   *
   * this is ~1.4x faster than Osen and roundtrip errors are still below 1e-10 so we pick this as default
   * ECEF in meters, lat,lon in radians, alt in meters
   */
export function ecefToGeo (x,y,z, result=null) {
    const a  = 6378137.0;
    const e2 = 6.6943799901377997e-3;
    const a1 = 4.2697672707157535e+4;
    const a2 = 1.8230912546075455e+9;
    const a3 = 1.4291722289812413e+2;
    const a4 = 4.5577281365188637e+9;
    const a5 = 4.2840589930055659e+4;
    const a6 = 9.9330562000986220e-1;

    const zp = Math.abs(z);
    const w2 = x*x + y*y;
    const w = Math.sqrt(w2);
    const z2 = z*z;
    const r2 = w2 + z2;
    const r = Math.sqrt(r2);

    if (!result) result = {};

    if (r >= 100000) {
        const lon = Math.atan2(y,x);
        const s2 = z2 / r2;
        const c2 = w2 / r2;
        let u = a2 / r;
        let v = a3 - a4 / r;

        let c = 0.0;
        let s = 0.0;
        let ss = 0.0;
        let lat = 0.0;

        if (c2 > 0.3) {
            s = (zp/r)*(1.0 + c2*(a1 + u + s2*v)/r);
            lat = Math.asin(s);
            ss = s*s;
            c = Math.sqrt(1.0 - ss);
        } else {
            c = (w/r)*(1.0 - s2*(a5 - u - c2*v)/r);
            lat = Math.acos(c);
            ss = 1.0 - c*c;
            s = Math.sqrt(ss);
        }
        const g = 1.0 - e2*ss;
        const rg = a / Math.sqrt(g);
        const rf = a6 * rg;
        u = w - rg * c;
        v = zp - rf * s;
        const f = c * u + s * v;
        const m = c * v - s * u;
        const p = m / (rf / g + f);

        lat += p;
        const alt = f + m*p/2.0;
        if (z < 0.0) lat = -lat;

        result.lon = lon;
        result.lat = lat;
        result.alt = alt;

    } else {
        result.lon = 0.0;
        result.lat = 0.0;
        result.alt = 0.0;
    }

    return result;
}

/// convert geodetic longitude and latitude (in radians) to ECEF (m)
export function geoToECEF (lon, lat, alt, result=null) {
    const a = 6378137.0;
    const e2 = 0.006694379990197619; // e²
    const b2a2 = 9.93305620009858682943e-1; // `b²/a²

    const sin_lat = Math.sin(lat);
    const cos_lat = Math.cos(lat);

    const v = a / Math.sqrt( 1.0 - e2 * sin_lat * sin_lat);
    const u = (v + alt) * cos_lat;

    if (!result) result = {};
    result.x = u *  Math.cos( lon);
    result.y = u *  Math.sin( lon);
    result.z = (b2a2 * v + alt) * sin_lat;

    return result;
}

//--- array utilities

export function prependElement(e, array) {
    var newArray = array.slice();
    newArray.unshift(e);
    return newArray;
}

export function countMatching(array, pred) {
    return array.reduce((acc, e) => pred(e) ? acc + 1 : acc, 0);
}

export function haveEqualElements (array1, array2) {
    for (var i=0; i<array1.length; i++) {
        for (var j=0; j<array2.length; j++) {
            if (array1[i] == array2[j]) return true;
        }
    }
    return false;
}

export function mkString(array, sep) {
    return array.reduce( (acc,e) =>  (acc.length == 0) ? e.toString() : acc + sep + e.toString(), "");
}

export function sortIn (list, e, compareFunc) {
    for (let i=0; i<list.length; i++) {
        if (compareFunc(list[i],e) > 0) {
            list.splice(i,0,e);
            return i;
        }
    }

    list.push(e);
    return list.length-1;
}

export function sortInUnique (list, e, compareFunc = defaultCompare, replace = false) {
    for (let i=0; i<list.length; i++) {
        switch (compareFunc(list[i],e)) {
            case -1: continue;
            case 0:
                if (replace) {
                    list.splice(i,1,e); return i;
                } else {
                    return -1;
                }
            case 1: list.splice(i,0,e); return i;
        }
    }

    list.push(e);
    return list.length-1;
}

export function defaultCompare (a,b) {
    if (a < b) return -1;
    else if (a > b) return 1;
    else return 0;
}

export function firstElement(list) {
    if (list && list.length) {
        return list[0];
    }
    return null;
}

export function lastElement(list) {
    if (list && list.length) {
        return list[list.length-1];
    }
    return null;
}

//--- misc

export function firstDefined(...theArgs) {
    for (const arg of theArgs) {
        if (arg) return arg;
    }
    return undefined;
}

export function checkDefined(...theArgs) {
    var arg = undefined;
    for (arg of theArgs) {
        if (!arg) return undefined;
    }
    return arg;
}

export function filterIterator(it,f) {
    let matching = [];
    it.forEach( e=> {
        if (f(e)) matching.push(e);
    });
    return matching;
}

export function isWithin(x,lower,upper) {
    return (x >= lower) && (x <=upper);
}

export function getLatLonArrayBoundingRect(pts) {
    let w = Number.MAX_SAFE_INTEGER;
    let s = Number.MAX_SAFE_INTEGER;
    let e = Number.MIN_SAFE_INTEGER;
    let n = Number.MIN_SAFE_INTEGER;

    pts.forEach( p=> {
        let lat = p[0];
        let lon = p[1];
        if (lon < w) w = lon;
        if (lat < s) s = lat;
        if (lon > e) e = lon;
        if (lat > n) n = lat;
    });
    return { west: w, south: s, east: e, north: n };
}

export const EPSG_4326 = "epsg:4326";  // WGS84 geographic (lat/lon)
export const EPSG_4978 = "epsg:4978";  // WGS84 ECEF (x,y,z)

export const SRS = {
    _4326: EPSG_4326,
    GEO: EPSG_4326,
    _4978: EPSG_4978,
    ECEF:  EPSG_4978,
    //... more to follow
};

// length of longitude degree at given latitude in meters
export function lonDegMeters(lat) {
    let latitude = lat * Math.PI / 180;
    let term5 = 111412.84 * Math.cos(latitude);
    let term6 = 93.5 * Math.cos(3.0 * latitude);
    let term7 = 0.118 * Math.cos(5.0 * latitude);
    return term5 - term6 + term7;
}

// length of latitude degree at given latitude in meters
export function latDegMeters(lat) {
    let latitude = lat * Math.PI / 180;
    let term1 = 111132.92;
    let term2 = 559.82 * Math.cos(2.0 * latitude);
    let term3 = 1.175 * Math.cos(4.0 * latitude);
    let term4 = 0.0023 * Math.cos(6.0 * latitude);
    return term1 - term2 + term3 - term4;
}

export function getRectCenter (rect) {
    let x = (rect.west + rect.east)/2;
    let y = (rect.north + rect.south)/2;
    return { lat: y, lon: x};
}


//--- UTM coordinate transformation

function getUtmTransform () {
    const sin = Math.sin;
    const cos = Math.cos;
    const sinh = Math.sinh;
    const cosh = Math.cosh;
    const atan = Math.atan;
    const atanh = Math.atanh;
    const round = Math.round;
    const floor = Math.floor;
    const sqrt = Math.sqrt;

    const a = 6378.137;
    const f = 1/298.257223563;
    const n = f / (2.0 - f);
    const n2 = n * n;
    const n3 = n2 * n;
    const n4 = n2 * n2;
    const A = (a / (1 + n)) * (1 + n2/4 + n4/64);
    const α1 = n/2 - (2/3)*n2 + (5/16)*n3;
    const α2 = (13/48)*n2 - (3/5)*n3;
    const α3 = (61/240)*n3;
    const C = (2*sqrt(n)) / (1 + n);
    const k0 = 0.9996;
    const D = k0 * A;
    const E0 = 500.0;

    // no 'I' or 'O' band
    const latBands = ["A","B","C","D","E","F","G","H","J","K","L","M","N","P","Q","R","S","T","U","V","W","X"];

    return function (latDeg, lonDeg) {
        if (latDeg < -80.0 || latDeg > 84.0) return undefined;
        let band = latBands[floor((latDeg+80)/8)];

        let φ = toRadians(latDeg);
        let λ = toRadians(lonDeg);
        let utmZone = round((lonDeg + 180) / 6);
        let λ0 = toRadians((utmZone-1)*6 - 180 + 3);
        let dλ = λ - λ0;
        let N0 = φ < 0 ? 10000 : 0;

        let sin_φ = sin(φ);
        let t = sinh( atanh(sin_φ) - C * atanh( C*sin_φ));
        let ξ = atan( t/cos(dλ));
        let η = atanh( sin(dλ) / sqrt(1 + t*t));

        let E = E0 + D*(η + (α1 * cos(2*ξ)*sinh(2*η)) + (α2 * cos(4*ξ)*sinh(4*η)) + (α3 * cos(6*ξ)*sinh(6*η)));
        let N = N0 + D*(ξ + (α1 * sin(2*ξ)*cosh(2*η)) + (α2 * sin(4*ξ)*cosh(4*η)) + (α3 * sin(6*ξ)*cosh(6*η)));

        return { utmZone: utmZone, band: band, easting: round(E*1000), northing: round(N*1000)};
    }
}

export const latLon2Utm = getUtmTransform();

function getLatLonTransform() {
    //--- WGS84 ellipsoid constants
    const a = 6378137.0;                        // Semi-major axis
    const f = 1 / 298.257223563;                // Flattening
    const k0 = 0.9996;                          // UTM Scale factor

    const b = a * (1 - f);                      // Semi-minor axis
    const e = Math.sqrt(1 - (b * b) / (a * a)); // First eccentricity
    const eSq = (e * e) / (1 - e * e);          // Second eccentricity

    const e1 = (1 - Math.sqrt(1 - e * e)) / (1 + Math.sqrt(1 - e * e));
    const J1 = (3 * e1 / 2 - 27 * Math.pow(e1, 3) / 32);
    const J2 = (21 * Math.pow(e1, 2) / 16 - 55 * Math.pow(e1, 4) / 32);
    const J3 = (151 * Math.pow(e1, 3) / 96);
    const J4 = (1097 * Math.pow(e1, 4) / 512);

    const AE1 = a * (1 - Math.pow(e, 2) / 4 - 3 * Math.pow(e, 4) / 64 - 5 * Math.pow(e, 6) / 256);
    const AE2 = a * (1 - e*e);

    return function (easting, northing, zone, band) {
        const isSouth = band.toUpperCase() < "N";
        const totalZoneCM = (zone - 1) * 6 - 180 + 3;

        const x = easting - 500000.0;
        const y = isSouth ? northing - 10000000.0 : northing;

        const M = y / k0;
        const mu = M / AE1;
        const fp = mu + J1 * Math.sin(2 * mu) + J2 * Math.sin(4 * mu) + J3 * Math.sin(6 * mu) + J4 * Math.sin(8 * mu);
        const C1 = eSq * Math.pow(Math.cos(fp), 2);
        const T1 = Math.pow(Math.tab = Math.tan(fp), 2);
        const R1 = AE2 / Math.pow(1 - Math.pow(e * Math.sin(fp), 2), 1.5);
        const N1 = a / Math.sqrt(1 - Math.pow(e * Math.sin(fp), 2));
        const D = x / (N1 * k0);

        let lat = fp - (N1 * Math.tan(fp) / R1) * (
            (D * D) / 2 -
            (5 + 3 * T1 + 10 * C1 - 4 * C1 * C1 - 9 * eSq) * Math.pow(D, 4) / 24 +
            (61 + 90 * T1 + 298 * C1 + 45 * T1 * T1 - 252 * eSq - 3 * C1 * C1) * Math.pow(D, 6) / 720
        );

        let lon = (D -
            (1 + 2 * T1 + C1) * Math.pow(D, 3) / 6 +
            (5 - 2 * C1 + 28 * T1 - 3 * C1 * C1 + 8 * eSq + 24 * T1 * T1) * Math.pow(D, 5) / 120
        ) / Math.cos(fp);

        lat = roundToDecimals( toDegrees(lat), 6);
        lon = roundToDecimals( toDegrees(lon) + totalZoneCM, 6);

        return { lat, lon };
    }
}

export const utmToLatLon = getLatLonTransform();

export function downSampleWithFirstAndLast (a, newLen) {
    let len = a.length;
    if (newLen > len) return a; // nothing to downsample
    let step = Math.floor(len / newLen);

    let b = Array(newLen);
    let j = 0;
    for (var i=0; i<len; i+= step) {
        b[j++] = a[i];
    }

    //b[j-1] = a[len-1]; // TODO - causes Cesium corridor errors (centerline points need to be equidistant ?)

    return b;
}

export function evalProperty(p) {
    if (p) {
        return (p instanceof Function) ? p() : p;
    } else {
        return undefined;
    }
}

export function copyArrayIfSame (oldArr,newArr) {
    return (oldArr === newArr) ? [...oldArr] : newArr;
}


async function* textLineIterator (url) {
    const decoder = new TextDecoder("utf-8");
    const response = await fetch(url);
    const reader = response.body.getReader();

    let { value: chunk, done: readerDone } = await reader.read();
    chunk = chunk ? decoder.decode(chunk) : "";

    const newline = /\r?\n/gm;
    let i0 = 0;

    while (true) {
        const result = newline.exec(chunk);
        if (!result) {
            if (readerDone) break;

            const leftOver = chunk.substring(i0);
            ({ value: chunk, done: readerDone } = await reader.read());
            chunk = leftOver + (chunk ? decoder.decode(chunk) : "");
            i0 = newline.lastIndex = 0;
            continue;
        }

        yield chunk.substring(i0, result.index);
        i0 = newline.lastIndex;
    }

    if (i0 < chunk.length) { // last line had no newline
        yield chunk.substring(i0);
    }
}

export async function forEachTextLine (url, processLine, skip=0) {
    let i = 0;
    for await (const line of textLineIterator(url)) {
        if (++i > skip) processLine(line);
    }
}

export function parseCsvValue(s) {
    if (!s) {  // undefined
        return null;

    } else if (s[0] == '"') { // string
      s = s.substring(1,s.length-1);
      s = s.replaceAll('""', '"');
      return s;

    } else { // number
      return Number(s);
    }
}

const csvRe = /(?:,|\n|^)("(?:(?:"")*[^"]*)*"|[^",\n]*|(?:\n|$))/g;
const csvRegexp = new RegExp(csvRe);

export function parseCsvValues(line) {
    let values = [];
    var matches = null;
    while (matches = csvRegexp.exec(line)) {
        if (matches.length > 1) {
            values.push( parseCsvValue( matches[1]));
        }
    }
    return values;
}

export function parseLatitude(v) {
    let lat = Number.parseFloat(v);
    return (isNaN(lat) || lat < -90.0 || lat > 90.0) ? NaN : lat;
}

export function parseLongitude(v) {
    let lon = Number.parseFloat(v);
    return (isNaN(lon) || lon < -180.0 || lon > 180.0) ? NaN : lon;
}

const localDtgRe = /(\d{1,2})[/-](\d{1,2})(?:[/-](\d{2,4}))? *T? *(\d{1,2})\:(\d{1,2})(?:\:(\d{1,2}))?/;
const localDtgRegexp = new RegExp(localDtgRe);

// this first tries to parse the standard formats and then falls back to local DTGs like "08/09 14:42" with optional year and seconds groups
export function parseDtg(input) {
    let dtg = Date.parse(input);
    if (!isNaN(dtg)) { // try the standard formats first
        return dtg;

    } else { // if that doesn't work fall back to our "mm/dd[/yyyy] HH:MM[:SS]
        let matches = localDtgRegexp.exec(input);
        if (matches.length >= 4) {
            let month = Number.parseInt(matches[1]);
            let day = Number.parseInt(matches[2]);
            let year = (matches[3]) ? Number.parseInt(matches[3]) : new Date().getFullYear();
            if (year < 100) year += 2000;
            let hours = Number.parseInt(matches[4]);
            let minutes = Number.parseInt(matches[5]);
            let seconds = (matches[6]) ? Number.parseInt(matches[6]) : 0;

            let date = new Date(year, month, day, hours, minutes, seconds);
            let dtg = date.valueOf();

            return dtg;

        } else {
            return null;
        }
    }
}


//--- comparators

export function dateCompare (a,b) {
    let va = a.valueOf();
    let vb = b.valueOf();
    return (va < vb) ? -1 : (va == vb) ? 0 : 1;
}

export function compare (a,b) {
    return (a < b) ? -1 : (a == b) ? 0 : 1;
}

//--- filters

export function filterMapValues (map,func) {
    let list = [];
    for (const e of map.values()) {
        if (func(e)) list.push(e);
    }
    return list;
}

export function haveEqualKeys (a,b) {
    let ka = Object.keys(a).sort();
    let kb = Object.keys(b).sort();

    if (ka.length != kb.length) return false;
    for (var i=0; i<ka.length; i++) {
      if (ka[i] != kb[i]) return false;
    }

    return true;
}

//--- promises

export function withAllPromises (promises, f) {
    if (promises && promises.length > 0) {
        Promise.all( promises).then( ()=>f() );
    } else {
        f();
    }
}

//--- string buffering

export function StringBuffer (initSize=1024) {
    const textEncoder = new TextEncoder();
    const textDecoder = new TextDecoder();

    var _bufString = '';
    let _buf = new ArrayBuffer(initSize);
    let _u8Buf = new Uint8Array(_buf);
    var _off = 0;

    let push = function (s) {
        let enc = textEncoder.encode(s);
        let len = enc.length;
        if (len > _u8Buf.length) {
            if (_off) {
                _bufString += textDecoder.decode( _u8Buf.subarray(0,_off));
            }
            _buf = new ArrayBuffer(len);
            _u8Buf = new Uint8Array(_buf);
            _off = 0;
        } else {
            if (_off + len > _u8Buf.length) {
            _bufString += textDecoder.decode( _u8Buf.subarray(0,_off));
            _off = 0;
            }
        }
        _u8Buf.set(enc,_off);
        _off += len;
    };

    let toString = function () {
        if (_off) { // flush
            _bufString += textDecoder.decode( _u8Buf.subarray(0,_off));
            _off = 0;
        }

        return _bufString;
    };

    let clear = function () {
        _off = 0;
        _bufString = '';
    };

    let size = function () {
        return _bufString.length + _off;
    };

    return { push, toString, clear, size }
}

/// remove all undefined items from given array
export function removeUndefinedItems(arr) {
    return arr.filter(item => item !== undefined);
}

/// register an action that triggers after debounce() not being called for 'delaySecs'
export function debounce(func, delaySecs) {
    let timeoutId;

    return function (...args) {
        clearTimeout(timeoutId); // remove pending timers

        timeoutId = setTimeout(() => {
            func.apply(this, args);
        }, delaySecs * 1000);
    };
}

// return an new object that has its properties cloned from the original properties, including their prototypes. Do not clone below level 1
export function levelOneCloneOf(original) {
    let clone = {};

    for (let key of Object.keys(original)) {
        clone[key] = { ...original[key] };
        Object.setPrototypeOf(clone[key], Object.getPrototypeOf(original[key]));
    }

    return clone;
}
