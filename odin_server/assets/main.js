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

/**
 * JS module for global functions and objects - this is an intrinsic module and always included
 * it is not allowed to depend on any other imports/modules
 */

//--- setting up the window.main interface object

var main = {};

if (window) {
    if (!window.main) window.main = main; // used as an anchor for global properties available from document
}

/// make a function globally available in the whole document (HTML and all JS modules)
export function exportFuncToMain(func) {
    main[func.name] = func;
}

/// make an object globally available in the whole document (HTML and all JS modules)
export function exportObjToMain(name,obj) {
    main[name] = obj;
}

/// execute f(main[<objName>]) if the main.<objName> property exists and otherwise throw an exception
/// f is a function that takes main.<objName> as an argument (if it exists)
export function withMainObj (objName, f) {
    let o = main[objName];
    if (o) {
        f(o)
    } else {
        throw "unknown main property: " + objName;
    }
}

// postInitPromises are essential promises that have to be resolved before we start post initialization of modules
// note these are dynamic promises that are created during module init, i.e. those are not the same as the
// (static) module init promises themselves (which can be obtained from dynamic import statements for each module)
export var postInitPromises = [];

export function addPostInitPromise (promise) {
    postInitPromises.push( promise);
}

// note this function call has to be awaited to make sure all promises are resolved (this is usually done from the body script module)
export async function resolvePostInitPromises() {
    console.log("resolving", postInitPromises.length, "post init promises");
    await Promise.all( postInitPromises);
    console.log("post init promises resolved.");
}

/// post module init hook
export function postInitialize() {
    console.log("main.js postInitialize complete.");
}

//--- share editors and sync commands

var shareEditors = new Map(); // item_type -> [{type,label,editor}] populated by client modules
var syncHandlers = [];        // handlers for (received) sync commands
var cmdPublisher = null;      // function to publish sync commands (set by a module that supports roles, e.g. odin_share.js)

/// shareEditors are functions that take two arguments: `edit( selValue, processEditResult(value))`
/// - `selValue` is the (optional) value that is used to initialize the editor
/// - the `processEditResult(value)` callback function is only called if the edit is not canceled
///   and takes a single edit result value argument.
export function addShareEditor (dataType, label, editorFunc) {
    let editorEntry = {type: dataType, label, editor: editorFunc};

    let editors = shareEditors.get(dataType);
    if (editors) {
        editors.push( editorEntry);
    } else {
        shareEditors.set( dataType, [editorEntry]);
    }
}

export function getShareEditorEntriesForItemType (itemType) {
    return shareEditors.get(itemType);
}

export function getDefaultShareEditorForItemType (itemType) {
    let editorEntries =  shareEditors.get(itemType);
    return editorEntries ? editorEntries[0].editor : null;
}

export function addSyncHandler (newHandler) {
    syncHandlers.push( newHandler);
}

/// called by the module that receives sync commands from other users (if the user opted in)
export function notifySyncHandlers (msg) {
    for (let h of syncHandlers) {
        try { // make sure one bad handler does not break all updates
            h(msg);
        } catch (error) {
            console.error("sync handler exception: ", error);
        }
    }
}

export function setCmdPublisher (publisher) {
    cmdPublisher = publisher;
}

/// publish a sync command (e.g. a view change) to other users. This is a no-op if there is no publisher
export function publishCmd (cmd) {
    if (cmdPublisher) cmdPublisher(cmd);
}


//--- basic share value types

const rad2deg = 180.0 / Math.PI;

export function toRadians(deg) { return deg / rad2deg; }
export function toDegrees(rad) { return rad * rad2deg; }
export function ftToMeters (ft) { return (ft * 0.3048); }

const round = Math.round;
export function round5 (x) { return Math.round( x * 100000) / 100000 }

// the basic share-able data value types (note these should *not* depend on any other module)
// it is up to client modules to provide conversion functions (e.g. to/from CesiumJS types)
// The GeoX types have to match the serialization format of odin_common::geo types

export class GeoPoint {
    constructor (lon,lat) {
        this.lon = lon;
        this.lat = lat;
    }
    static fromLonLatDegrees (lon, lat) { return new GeoPoint(lon,lat); }
    static fromLonLatRadians (lonRad, latRad) { return new GeoPoint(toDegrees(lonRad),toDegrees(latRad)); }

    static fromRoundedLonLatDegrees (lon, lat) {
        return new GeoPoint( round5(lon), round5(lat));
    }

    toRounded() {
        return new GeoPoint( round5(this.lon), round5(this.lat));
    }

    /// ODIN filename group (4 decimals) - this has to be kept in sync with odin_common::fname::FilenameBuilder::push_geo_point
    static encode (pos) {
        // note - main.js has no imports, this is the same as ui_util.toFnameGeoPoint(pos.lon, pos.lat, 4)
        const f = (x) => { let s = x.toFixed(4); return /^-[0.]+$/.test(s) ? s.substring(1) : s; };
        return `${f(pos.lon)}_${f(pos.lat)}`;
    }

    static checkType (o) {
        return (
            (o.lon != undefined && typeof o.lon == "number") &&
            (o.lat != undefined && typeof o.lat == "number")
        )
    }

    static template = '{ "lon": 0.0, "lat": 0.0 }'
}

// this is not in GeoJSON but required to represent camera positions etc.
export class GeoPoint3 {
    constructor (lon,lat, alt) {
        this.lon = lon;
        this.lat = lat;
        this.alt = alt;
    }
    static fromLonLatDegreesMeters (lon, lat, alt) { return new GeoPoint3(lon,lat, alt); }
    static fromLonLatRadiansMeters (lonRad, latRad, altMeters) { return new GeoPoint3(toDegrees(lonRad),toDegrees(latRad), altMeters); }
    static fromGeoPoint (point) { return new GeoPoint3( point.lon, point.lat, 0.0); }

    toRounded() {
        return new GeoPoint3( round5(this.lon), round5(this.lat), round(this.alt));
    }

    static checkType (o) {
        return (
            (o.lon != undefined && typeof o.lon == "number") &&
            (o.lat != undefined && typeof o.lat == "number") &&
            (o.alt != undefined && typeof o.alt == "number")
        )
    }

    static template = '{ "lon": 0.0, "lat": 0.0, "alt": 0 }'
}

export class GeoLine {
    constructor (start,end) {
        this.start = start;
        this.end = end;
    }

    toRounded() {
        return new GeoLine( this.start.toRounded(), this.end.toRounded());
    }

    static checkType (o) {
        return (
            (o.start != undefined && GeoPoint.checkType(o.start)) &&
            (o.end != undefined && GeoPoint.checkType(o.end))
        )
    }

    static template = '{\n  "start": {"lon": 0.0, "lat": 0.0},\n  "end": {"lon": 0.0, "lat": 0.0}\n}'
}

export class GeoLineString {
    constructor (points) {
        this.points = points;
    }

    toRounded() {
        let roundedPoints = this.points.map( (p) => p.toRounded() );
        return new GeoLineString( roundedPoints);
    }

    nPoints() {
        return points.length;
    }

    toWkt() {
        let pts = this.points;
        let wkt = "linestring (";
        for (let i = 0; i < pts.length; i++) {
            if (i > 0) wkt += ',';
            wkt += '\n  ';
            wkt += `${pts[i].lon.toFixed(5)} ${pts[i].lat.toFixed(5)}`;
        }
        wkt += '\n)';

        return wkt;
    }

    static checkType (o) {
        return (
            (Array.isArray(o.points) && o.points.every( p=> GeoPoint.checkType(p)))
        )
    }

    static fromWkt(wkt) {
        const wrapperRegex = /linestring\s*\(([^)]+)\)/i;
        const match = wkt.match(wrapperRegex);
        if (!match) return null;

        const coordinateString = match[1].trim();
        const coordinateRegex = /(-?\d+(?:\.\d+)?)\s+(-?\d+(?:\.\d+)?)/g;
        const points = [];
        let coordMatch;

        while ((coordMatch = coordinateRegex.exec(coordinateString)) !== null) {
            points.push({
                lon: parseFloat(coordMatch[1]),
                lat: parseFloat(coordMatch[2])
            });
        }

        return new GeoLineString(points);
    }

    static template = '{\n  "points": [\n    {"lon": 0.0, "lat": 0.0},\n    {"lon": 0.0, "lat": 0.0},\n    {"lon": 0.0, "lat": 0.0}\n  ]\n}'
}

export class GeoPolyline3 {
    constructor (points) {
        this.points = points;
    }

    toRounded() {
        let roundedPoints = this.points.map( (p) => p.toRounded() );
        return new GeoPolyline3( roundedPoints);
    }

    static checkType (o) {
        return (
            (Array.isArray(o.points) && o.points.every( p=> GeoPoint3.checkType(p)))
        )
    }

    static template = '{\n  "points": [\n    {"lon": 0.0, "lat": 0.0, "alt": 0.0},\n    {"lon": 0.0, "lat": 0.0, "alt": 0.0},\n    {"lon": 0.0, "lat": 0.0, "alt": 0.0}\n  ]\n}'
}

export class GeoPolygon {
    constructor (exterior,interiors=[]) {
        this.exterior = exterior;
        this.interiors = interiors;
    }

    toRounded() {
        let roundedExterior = this.exterior.map( (p)=> p.toRounded());
        let roundedInteriors = this.interiors; // TODO

        return new GeoPolygon( roundedExterior, roundedInteriors);
    }

    static checkType (o) {
        return (
            (Array.isArray(o.exterior) && o.exterior.every( p=> GeoPoint.checkType(p))) &&
            (o.interiors == undefined ||
                (Array.isArray(o.interiors) && o.interiors.every( a=>
                    Array.isArray(a) && a.every( p=> GeoPoint.checkType(p))
                ))
            )
        )
    }

    static template = '{\n  "exterior": [\n    {"lon": 0.0, "lat": 0.0},\n    {"lon": 0.0, "lat": 0.0},\n    {"lon": 0.0, "lat": 0.0}\n  ]\n}'
}

export class GeoRect {
    constructor (west,south,east,north) {
        this.west = west;
        this.south = south;
        this.east = east;
        this.north = north;
    }
    static fromWSENdeg (west,south,east,north) { return new GeoRect(west,south,east,north); }

    static fromPoints (p1, p2) {
        let rect = new GeoRect(0,0,0,0);
        rect.setFromPoints( p1, p2);
        return rect;
    }

    toRounded() {
        return new GeoRect(
            Math.round( this.west * 100000) / 100000,
            Math.round( this.south * 100000) / 100000,
            Math.round( this.east * 100000) / 100000,
            Math.round( this.north * 100000) / 100000
        );
    }

    toRectangle() {
        return { west: Math.toRadians(this.west), south: Math.toRadians(this.south), east: Math.toRadians(this.east), north: Math.toRadians(this.north) };
    }

    setFromPoints(p1,p2) {
        if (p1.lon < p2.lon) {
            this.west = p1.lon;
            this.east = p2.lon;
        } else {
            this.west = p2.lon;
            this.east = p1.lon;
        }

        if (p1.lat < p2.lat) {
            this.south = p1.lat;
            this.north = p2.lat;
        } else {
            this.south = p2.lat;
            this.north = p1.lat;
        }
    }

    toPoints () {
        return [ new GeoPoint( this.west, this.south), new GeoPoint( this.east, this.north) ];
    }

    static checkType (o) {
        return (
            (o.west != undefined && typeof o.west == 'number') &&
            (o.south != undefined && typeof o.south == 'number') &&
            (o.east != undefined && typeof o.east == 'number') &&
            (o.north != undefined && typeof o.north == 'number')
        )
    }

    static template = '{\n  "west": 0.0,\n  "south": 0.0,\n  "east": 0.0,\n  "north": 0.0\n}'
}


export class GeoCircle {
    constructor (lon,lat,radius){
        this.lon = lon; // degrees
        this.lat = lat; // degrees
        this.radius = radius; // meters
    }

    static fromRadians( lon, lat, radius) {
        return new GeoCircle( toDegrees(lon), toDegrees(lat), radius);
    }

    toRounded() {
        return new GeoCircle(
            Math.round( this.lon * 100000) / 100000,
            Math.round( this.lat * 100000) / 100000,
            Math.round( this.radius)
        );
    }

    toCircle () {
        return {
            lon: toRadians(this.lon),
            lat: toRadians(this.lat),
            radius: this.radius
        };
    }

    static checkType (o) {
        return (
            (o.lon != undefined && typeof o.lon == "number") &&
            (o.lat != undefined && typeof o.lat == "number") &&
            (o.radius != undefined && typeof o.radius == "number")
        )
    }

    static template = '{\n  "lon": 0.0,\n  "lat": 0.0,\n  "radius": 0.0\n}'
}


// mean earth radius [m] - used for local tangent plane approximations of small geometries
const EARTH_RADIUS = 6371000.0;

// an ellipse given by its center, semi axes [m] and the heading [deg, clockwise from north] of its major axis.
// Outlines are computed in a local tangent plane, i.e. this is only intended for small ellipses (e.g. drop patterns)
export class GeoEllipse {
    constructor (lon,lat,semiMajor,semiMinor,heading) {
        this.lon = lon;             // degrees
        this.lat = lat;             // degrees
        this.semiMajor = semiMajor; // meters
        this.semiMinor = semiMinor; // meters
        this.heading = heading;     // degrees
    }

    // create ellipse of given length and width [m] that starts at `start` (a GeoPoint) and extends in the direction of
    // `dirPoint` (only used to compute the heading of the major axis)
    static fromStartAndDirection (start, dirPoint, length, width) {
        let mPerDegLat = toRadians(1) * EARTH_RADIUS;
        let mPerDegLon = mPerDegLat * Math.cos( toRadians( start.lat));

        let dx = (dirPoint.lon - start.lon) * mPerDegLon;
        let dy = (dirPoint.lat - start.lat) * mPerDegLat;
        let h = Math.atan2( dx, dy);
        let heading = (toDegrees(h) + 360) % 360;

        let d = length / 2; // center is half the length ahead of the start point
        let lon = start.lon + (d * Math.sin(h)) / mPerDegLon;
        let lat = start.lat + (d * Math.cos(h)) / mPerDegLat;

        return new GeoEllipse( lon, lat, length/2, width/2, heading);
    }

    // closed outline as array of GeoPoints with nVertices distinct points (has to match odin_common::geo::GeoEllipse)
    outlinePoints (nVertices=32) {
        let mPerDegLat = toRadians(1) * EARTH_RADIUS;
        let mPerDegLon = mPerDegLat * Math.cos( toRadians( this.lat));
        let h = toRadians( this.heading);
        let ux = Math.sin(h), uy = Math.cos(h);  // major axis direction (east,north)
        let vx = Math.cos(h), vy = -Math.sin(h); // minor axis direction

        let pts = [];
        for (let i=0; i<nVertices; i++) {
            let t = i * 2 * Math.PI / nVertices;
            let ca = this.semiMajor * Math.cos(t);
            let sb = this.semiMinor * Math.sin(t);
            let x = ca * ux + sb * vx;
            let y = ca * uy + sb * vy;
            pts.push( new GeoPoint( this.lon + x / mPerDegLon, this.lat + y / mPerDegLat));
        }
        pts.push( pts[0]);
        return pts;
    }

    toRounded() {
        return new GeoEllipse( round5(this.lon), round5(this.lat), Math.round(this.semiMajor*10)/10, Math.round(this.semiMinor*10)/10, Math.round(this.heading*10)/10);
    }

    static checkType (o) {
        return (
            (o.lon != undefined && typeof o.lon == "number") &&
            (o.lat != undefined && typeof o.lat == "number") &&
            (o.semiMajor != undefined && typeof o.semiMajor == "number") &&
            (o.semiMinor != undefined && typeof o.semiMinor == "number") &&
            (o.heading != undefined && typeof o.heading == "number")
        )
    }

    static template = '{\n  "lon": 0.0,\n  "lat": 0.0,\n  "semiMajor": 0.0,\n  "semiMinor": 0.0,\n  "heading": 0.0\n}'
}

export const GEO_POINT = GeoPoint.name; // the type name
export const GEO_POINT3 = GeoPoint3.name;
export const GEO_LINE = GeoLine.name;
export const GEO_LINE_STRING = GeoLineString.name;
export const GEO_POLYLINE3 = GeoPolyline3.name;
export const GEO_POLYGON = GeoPolygon.name;
export const GEO_RECT = GeoRect.name;
export const GEO_CIRCLE = GeoCircle.name;
export const GEO_ELLIPSE = GeoEllipse.name; // note this is not (yet) in ALL_TYPES since there are no share editors for it

export const F64 = "F64";
export const I64 = "I64";
export const STRING = "String";
export const JSON = "Json";

export const ALL_TYPES = [JSON, STRING, F64, I64, GEO_POINT, GEO_POINT3, GEO_LINE, GEO_LINE_STRING, GEO_POLYLINE3, GEO_POLYGON, GEO_RECT, GEO_CIRCLE];


export function checkType (typeName, data, template=null) {
    switch (typeName) {
        case GEO_POINT: return GeoPoint.checkType(data);
        case GEO_POINT3: return GeoPoint3.checkType(data);
        case GEO_LINE: return GeoLine.checkType(data);
        case GEO_LINE_STRING: return GeoLineString.checkType(data);
        case GEO_POLYGON: return GeoPolygon.checkType(data);
        case GEO_RECT: return GeoRect.checkType(data);
        case GEO_CIRCLE: return GeoCircle.checkType(data);
        case GEO_ELLIPSE: return GeoEllipse.checkType(data);

        case STRING: return typeof data == "string";
        case F64: return typeof data == "number";
        case I64: return typeof data == "number";

        default:
            if (template) {
                let keys = Object.keys(template);
                return keys.every( k=> (data[k] != undefined) && typeof data[k] == typeof template[k]);
            } else {
                return true;
            }
    }
}

export function typeTemplate (typeName) {
    switch (typeName) {
        case GEO_POINT: return GeoPoint.template;
        case GEO_POINT3: return GeoPoint3.template;
        case GEO_LINE: return GeoLine.template;
        case GEO_LINE_STRING: return GeoLineString.template;
        case GEO_POLYGON: return GeoPolygon.template;
        case GEO_RECT: return GeoRect.template;
        case GEO_CIRCLE: return GeoCircle.template;
        case GEO_ELLIPSE: return GeoEllipse.template;

        case STRING: return '""';
        case F64: return "0.0";
        case I64: return "0";

        default: return "{\n}"
    }
}

export function getClass(obj) {
  if (obj === null || typeof obj !== 'object') return undefined;
  return Object.getPrototypeOf(obj)?.constructor;
}

/* #region query based shared items *********************************************************************************/

// Shared items are plain objects `{ key, type, data, comment?, owner?, created, modified, isLocal? }`. Keys are '/'
// separated paths, `type` is one of the type names above (or a client defined type name) and `data` the JSON value.
//
// Items are either client-local (only shared between the modules of this document, `isLocal: true`) or stored in a
// server side store. The server store is only available if a share backend has been registered with
// `setShareBackend(..)` (this is done by the odin_share client module). Without a backend all items are local.
//
// Key patterns use glob syntax: `*` matches any character sequence (including '/'), `?` a single char, `[..]` char
// classes (`[^..]` negated), `{a,b}` alternatives and `**/` or `/**` zero or more path elements (e.g. `**/rect`
// matches both `rect` and `incident/czu/rect`). This is the same syntax the server uses.
//
// Queries are objects `{ key?: <pattern>, types?: [<type-name>..], bbox?: {west,south,east,north}, modifiedAfter?: <epoch-ms>, limit?: <n> }`.
// All set constraints have to be satisfied.

/// the share backend interface (all methods return promises):
///   query(query) -> [item]
///   children(prefix) -> [{name, path, nItems, itemType?}]
///   watch(query, onChange) -> {id, items}    with onChange({op: "set"|"remove"|"reset", key, type, item, items})
///   unwatch(id)
///   put(item, overwrite) -> {ok, error?}
///   remove(key) -> {ok, removed, error?}
var shareBackend = null;

var localItems = new Map(); // key -> item
var localWatches = new Map(); // id -> { query, matcher, onChange }
var watchCount = 0;

export function setShareBackend (backend) { shareBackend = backend; }
export function hasShareBackend () { return shareBackend != null; }

//--- share type registry (text format/parse are used by generic input elements)

var shareTypes = new Map(); // type name -> { check(data), template, format(data)->string, parse(string)->data|null, placeHolder }

/// register (or override) a share type. `spec` can have
///   check(data)->bool, template (JSON text), format(data)->string, parse(text)->data or null, placeHolder (input hint)
export function registerShareType (typeName, spec) {
    let e = shareTypes.get(typeName) || {};
    shareTypes.set( typeName, Object.assign( e, spec));
}

export function getShareType (typeName) { return shareTypes.get(typeName); }

function fmtNum (x, maxDigits=5) { return Number.parseFloat( x.toFixed(maxDigits)).toString(); }

/// parse a comma (or whitespace) separated list of numbers, returns null if count or values are invalid
export function parseNumbers (text, n) {
    if (!text) return null;
    let a = text.trim().split(/\s*[,\s]\s*/).filter( s => s.length > 0).map( s => Number(s));
    return (a.length == n && a.every( x => Number.isFinite(x))) ? a : null;
}

registerShareType( GEO_POINT, {
    check: GeoPoint.checkType, template: GeoPoint.template, placeHolder: "lon,lat (deg)",
    format: (p) => `${fmtNum(p.lon)},${fmtNum(p.lat)}`,
    parse: (s) => {
        let a = parseNumbers(s, 2);
        return (a && Math.abs(a[0]) <= 180 && Math.abs(a[1]) <= 90) ? new GeoPoint(a[0], a[1]) : null;
    }
});
registerShareType( GEO_POINT3, {
    check: GeoPoint3.checkType, template: GeoPoint3.template, placeHolder: "lon,lat (deg),alt (m)",
    format: (p) => `${fmtNum(p.lon)},${fmtNum(p.lat)},${fmtNum(p.alt,1)}`,
    parse: (s) => {
        let a = parseNumbers(s, 3);
        return (a && Math.abs(a[0]) <= 180 && Math.abs(a[1]) <= 90) ? new GeoPoint3(a[0], a[1], a[2]) : null;
    }
});
registerShareType( GEO_RECT, {
    check: GeoRect.checkType, template: GeoRect.template, placeHolder: "west,south,east,north (deg)",
    format: (r) => `${fmtNum(r.west)},${fmtNum(r.south)},${fmtNum(r.east)},${fmtNum(r.north)}`,
    parse: (s) => {
        let a = parseNumbers(s, 4);
        return (a && a[0] < a[2] && a[1] < a[3] && Math.abs(a[0]) <= 180 && Math.abs(a[2]) <= 180 && Math.abs(a[1]) <= 90 && Math.abs(a[3]) <= 90)
            ? new GeoRect(a[0], a[1], a[2], a[3]) : null;
    }
});
registerShareType( STRING, { format: (s) => s, parse: (s) => s });
registerShareType( F64, { format: (x) => x.toString(), parse: (s) => { let x = Number(s); return Number.isFinite(x) ? x : null; } });
registerShareType( I64, { format: (x) => x.toString(), parse: (s) => { let x = Number(s); return Number.isInteger(x) ? x : null; } });

/// text representation of a shared value (falls back to JSON)
export function formatShareValue (typeName, data) {
    let t = shareTypes.get(typeName);
    if (t && t.format) {
        try { return t.format(data); } catch (e) {}
    }
    return globalThis.JSON.stringify(data);
}

/// parse text into a shared value of the given type, returns null if the text is not valid
export function parseShareValue (typeName, text) {
    let t = shareTypes.get(typeName);
    if (t && t.parse) return t.parse(text);
    try {
        let data = globalThis.JSON.parse(text);
        return checkType( typeName, data) ? data : null;
    } catch (e) {
        return null;
    }
}

//--- keys and patterns

/// canonical form of a key (no empty path elements) or null if the key is not valid
export function canonicalShareKey (key) {
    if (typeof key !== "string" || /[*?\[\]{}\x00-\x1f]/.test(key)) return null;
    let elems = key.trim().split('/').filter( e => e.length > 0);
    return elems.length > 0 ? elems.join('/') : null;
}

/// the last element of a key
export function shareKeyName (key) {
    let idx = key.lastIndexOf('/');
    return (idx >= 0) ? key.substring(idx+1) : key;
}

const RE_SPECIAL = /[.+^$()|\\]/; // note "/" does not need to be escaped in RegExp ctor sources

/// translate a key pattern (see above) into an anchored RegExp. Throws an Error if the pattern is not valid
export function shareKeyRegExp (pattern) {
    let p = pattern.trim().replace(/^\/+/, "");
    if (p.length == 0) throw new Error("empty key pattern");

    let re = "^";
    let depth = 0;
    let i = 0;
    let atElemStart = true;

    while (i < p.length) {
        let c = p[i];
        if (c == '*') {
            let j = i;
            while (j < p.length && p[j] == '*') j++;
            let isDouble = (j - i) >= 2;
            if (isDouble && atElemStart && p[j] == '/') { // "**/" -> zero or more leading path elements
                re += "(?:.*/)?";
                i = j + 1;
                continue;
            }
            if (isDouble && re.endsWith("/") && (j == p.length || p[j] == '}' || p[j] == ',')) { // trailing "/**" -> optional sub path
                re = re.substring(0, re.length-1) + "(?:/.*)?";
                i = j;
                continue;
            }
            re += ".*";
            i = j;
        } else if (c == '?') {
            re += "."; i++;
        } else if (c == '[') {
            let j = i + 1;
            if (p[j] == '^') j++;
            if (p[j] == ']') j++; // literal ']' as first class char
            while (j < p.length && p[j] != ']') j++;
            if (j >= p.length) return /(?!)/; // unterminated class never matches (same as SQLite)
            let body = p.substring(i+1, j);
            let neg = body.startsWith('^');
            if (neg) body = body.substring(1);
            re += "[" + (neg ? "^" : "") + body.replace(/[\\\]\[]/g, (m) => "\\" + m) + "]";
            i = j + 1;
        } else if (c == '{') {
            re += "(?:"; depth++; i++;
        } else if (c == '}') {
            if (depth == 0) throw new Error(`unbalanced '}' in pattern '${pattern}'`);
            re += ")"; depth--; i++;
        } else if (c == ',' && depth > 0) {
            re += "|"; i++;
        } else {
            re += RE_SPECIAL.test(c) ? "\\" + c : c;
            i++;
        }
        atElemStart = (c == '/' || c == '{' || (c == ',' && depth > 0));
    }
    if (depth > 0) throw new Error(`unbalanced '{' in pattern '${pattern}'`);
    return new RegExp(re + "$");
}

//--- bounds of geo values (same rules as the server: nested lon/lat, west/south/east/north, radius/semiMajor in meters)

export function shareValueBounds (data) {
    let b = null;
    let add = (w,s,e,n) => {
        if (b) { b.west = Math.min(b.west,w); b.south = Math.min(b.south,s); b.east = Math.max(b.east,e); b.north = Math.max(b.north,n); }
        else b = {west: w, south: s, east: e, north: n};
    };
    let collect = (v) => {
        if (Array.isArray(v)) { v.forEach(collect); }
        else if (v && typeof v === "object") {
            if (typeof v.lon === "number" && typeof v.lat === "number") {
                let r = (typeof v.radius === "number") ? v.radius : (typeof v.semiMajor === "number") ? v.semiMajor : 0;
                let dlat = r / 111320.0;
                let dlon = dlat / Math.max( Math.abs( Math.cos( toRadians(v.lat))), 1e-6);
                add( v.lon - dlon, Math.max(v.lat - dlat, -90), v.lon + dlon, Math.min(v.lat + dlat, 90));
            } else if (["west","south","east","north"].every( k => typeof v[k] === "number")) {
                add( v.west, v.south, v.east, v.north);
            } else {
                Object.values(v).forEach(collect);
            }
        }
    };
    collect(data);
    return b;
}

function boundsIntersect (a, b) {
    return a.west <= b.east && a.east >= b.west && a.south <= b.north && a.north >= b.south;
}

/// a predicate function for items matching `query`. Throws an Error if the key pattern is not valid
export function shareQueryMatcher (query={}) {
    let keyType = shareKeyTypeMatcher(query);
    return (item) => {
        if (!keyType(item)) return false;
        if (query.modifiedAfter && !(item.modified > query.modifiedAfter)) return false;
        if (query.bbox) {
            if (!item.type.startsWith("Geo")) return false;
            let b = shareValueBounds(item.data);
            if (!b || !boundsIntersect(b, query.bbox)) return false;
        }
        return true;
    };
}

/// a predicate that only checks key pattern and types of `query`
function shareKeyTypeMatcher (query={}) {
    let re = query.key ? shareKeyRegExp(query.key) : null;
    let types = (query.types && query.types.length > 0) ? query.types : null;
    return (item) => (!re || re.test(item.key)) && (!types || types.includes(item.type));
}

function compareKeys (a,b) { return a.key < b.key ? -1 : (a.key > b.key ? 1 : 0); }

//--- the query API

/// get items matching `query` (local and server items, ordered by key). Local items shadow server items with the same
/// key. Resolves to an array of items
export async function queryShared (query={}) {
    let matcher = shareQueryMatcher(query);
    let items = Array.from( localItems.values()).filter( matcher);
    if (shareBackend) {
        let remote = await shareBackend.query(query);
        items = items.concat( remote.filter( i => !localItems.has(i.key))); // local items shadow server items with the same key
    }
    items.sort( compareKeys);
    return (query.limit && items.length > query.limit) ? items.slice(0, query.limit) : items;
}

/// get a single item (local items take precedence). Resolves to the item or null
export async function getShared (key) {
    let k = canonicalShareKey(key);
    if (!k) return null;
    let item = localItems.get(k);
    if (item) return item;
    if (shareBackend) {
        let items = await shareBackend.query( {key: k}); // canonical keys don't contain pattern meta chars
        return items.find( i => i.key == k) || null;
    }
    return null;
}

/// get the direct child nodes of a key prefix ("" for root). Resolves to [{name, path, nItems, itemType?, isLocal?}]
export async function getSharedChildren (prefix="") {
    let p = prefix.trim().replace(/^\/+|\/+$/g, "");
    let nodes = new Map();
    let addNode = (n) => {
        let e = nodes.get(n.name);
        if (e) { e.nItems += n.nItems; if (n.itemType) e.itemType = n.itemType; }
        else nodes.set(n.name, Object.assign({}, n));
    };

    let pp = p.length > 0 ? p + "/" : "";
    for (let item of localItems.values()) {
        if (pp.length == 0 || item.key.startsWith(pp)) {
            let rest = item.key.substring(pp.length);
            let idx = rest.indexOf('/');
            let name = idx >= 0 ? rest.substring(0, idx) : rest;
            addNode( {name, path: pp + name, nItems: 1, itemType: idx >= 0 ? undefined : item.type, isLocal: true});
        }
    }
    if (shareBackend) (await shareBackend.children(p)).forEach( addNode);
    return Array.from(nodes.values()).sort( (a,b) => a.name < b.name ? -1 : (a.name > b.name ? 1 : 0));
}

/// watch items matching `query`. `onChange` is called with `{op, key, type, item}` for each change (`op` is "set" or
/// "remove"), or with `{op: "reset", items}` if the watched items had to be re-queried (e.g. after a reconnect).
/// Resolves to `{items, unwatch()}` with `items` being the currently matching items
export async function watchShared (query, onChange) {
    let matcher = shareQueryMatcher(query);
    let localId = ++watchCount;
    localWatches.set( localId, { matcher, keyTypeMatcher: shareKeyTypeMatcher(query), onChange });

    let items = Array.from( localItems.values()).filter( matcher);
    let remoteId = null;
    if (shareBackend) {
        try {
            let res = await shareBackend.watch( query, onChange);
            remoteId = res.id;
            items = items.concat( res.items.filter( i => !localItems.has(i.key)));
        } catch (e) {
            localWatches.delete( localId);
            throw e;
        }
    }
    items.sort( compareKeys);

    return {
        items,
        unwatch: () => {
            localWatches.delete( localId);
            if (remoteId != null && shareBackend) shareBackend.unwatch( remoteId);
        }
    };
}

// notify local watches about a change of a local item. A set that does not satisfy the bbox/time constraints of a
// watch (anymore) is reported as a remove (same as for server items)
function notifyLocalWatches (op, item) {
    for (let w of localWatches.values()) {
        if (w.keyTypeMatcher(item)) {
            let change = (op == "set" && w.matcher(item))
                ? { op: "set", key: item.key, type: item.type, item }
                : { op: "remove", key: item.key, type: item.type };
            try { w.onChange( change); } catch (e) { console.error("share watch callback failed: ", e); }
        }
    }
}

/// store an item. `opts` = { isLocal: false, comment: null, overwrite: true }. Without a share backend items are always
/// local. Resolves to `{ok, key, isLocal, error?}` (failures are not thrown but returned)
export async function putSharedItem (key, type, data, opts={}) {
    let k = canonicalShareKey(key);
    if (!k) return { ok: false, key, error: `invalid key '${key}'` };

    let t = shareTypes.get(type);
    if (t && t.check && !t.check(data)) return { ok: false, key: k, error: `not a valid ${type} value` };

    let overwrite = (opts.overwrite === undefined) ? true : opts.overwrite;
    let isLocal = opts.isLocal || !shareBackend;
    let now = Date.now();

    if (isLocal) {
        let old = localItems.get(k);
        if (old && !overwrite) return { ok: false, key: k, isLocal, error: `key exists: ${k}` };
        let item = { key: k, type, data, comment: opts.comment || undefined, created: old ? old.created : now, modified: now, isLocal: true };
        localItems.set( k, item);
        notifyLocalWatches( "set", item);
        return { ok: true, key: k, isLocal };

    } else {
        let item = { key: k, type, data, comment: opts.comment || undefined };
        let res = await shareBackend.put( item, overwrite);
        return Object.assign( { key: k, isLocal: false }, res);
    }
}

/// remove an item. Resolves to `{ok, key, removed, error?}`
export async function deleteSharedItem (key, isLocal=false) {
    let k = canonicalShareKey(key);
    if (!k) return { ok: false, key, removed: false, error: `invalid key '${key}'` };

    if (isLocal || !shareBackend) {
        let old = localItems.get(k);
        if (old) {
            localItems.delete(k);
            notifyLocalWatches( "remove", old);
        }
        return { ok: true, key: k, removed: old != undefined };
    } else {
        return Object.assign( { key: k }, await shareBackend.remove(k));
    }
}

/* #endregion query based shared items */
