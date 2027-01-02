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
import { config } from "./odin_orbital_config.js";

import * as main from "../odin_server/main.js";
import * as util from "../odin_server/ui_util.js";
import * as ui from "../odin_server/ui.js";
import * as dialogs from "../odin_server/ui_dialogs.js";
import * as wnd from "../odin_server/ui_windows.js";
import * as ws from "../odin_server/ws.js";
import * as odinCesium from "../odin_cesium/odin_cesium.js";

// orbital data is provided by several services (with their own websocket message sources): the overpass service is the
// base (satellites, overpasses), data product services (hotspots, ..) refer to its overpasses
const OVERPASS_MODULE_PATH = "odin_orbital::overpass_service::OrbitalOverpassService";
const HOTSPOT_MODULE_PATH = "odin_orbital::hotspot_service::OrbitalHotspotService";
const MOSAIC_MODULE_PATH = "odin_orbital::mosaic_service::OrbitalMosaicService";
const SNAPSHOT_MODULE_PATH = "odin_orbital::snapshot_service::OrbitalSnapshotService";

ws.addWsHandler( OVERPASS_MODULE_PATH, handleWsMessages);
ws.addWsHandler( HOTSPOT_MODULE_PATH, handleWsMessages);
ws.addWsHandler( MOSAIC_MODULE_PATH, handleWsMessages);
ws.addWsHandler( SNAPSHOT_MODULE_PATH, handleWsMessages);

var lastInit = undefined; // epoch when we last got initialized through the websocket

// to store SatelliteEntries
var satelliteEntries = [];
var selSat = undefined;
var selSatOnly = false;

// to store OverpassEntries (all of them - not filtered by satellite or region)
var upcomingEntries = [];
var completedEntries = [];

// the filtered OverpassEntries shown in the upcoming/past lists
var shownUpcomingEntries = [];
var shownCompletedEntries = [];

var moveTimer = undefined; // set once we get the first upcoming overpass

var selCompleted = undefined;
var showHistory = false;  // shall we show footprints of past entries?
var followLatest = false; // always show latest completed overpass
var areaHotspotsOnly = false; // should we only show hotspots in area (if there is one set)

// min cluster size of displayed high resolution hotspots (that have a 'cluster' attribute)
var clusterSizes = (config.cluster && config.cluster.sizes) ? config.cluster.sizes : [1, 2, 3, 4, 5, 10];
var minClusterSize = (config.cluster && config.cluster.minSize) ? config.cluster.minSize : 1;
var clusterChoice = undefined;

var areaAsset = undefined;
var area = undefined;  // bounds (as Rectangle) of on-demand region of interest <<< TODO: replace, can be either overpass or image
var areaVertices = [];

var zoomHeight = 20000;

// the Cesium assets to display fire pixels
var hsFootprintPrimitive = undefined;  // the surface footprint polygon of a hotspot
var hsPointPrimitive = undefined;   // the brightness/frp points
var hsOutlinePrimitive = undefined; // the surface footprint polyline of a (small) hotspot

var areaInfoText = undefined;

// true color snapshots of Sentinel-2 overpasses (see snapshot section below)
var snapshotConfig = undefined; // {sources:[{name,maxSize,satIds}]} - set by the server if it supports snapshots
var snapshotTree = undefined;   // stored snapshots and dataset paths (ui_windows.SnapshotTree)
var snapshotPaths = { root: "snapshot", maxDepth: 2, paths: [] }; // dataset paths of the server
var snapshotWindow = undefined; // the (transient) RectSnapshotWindow to enter capture area, dataset path and filename
var snapshotAreaAsset = undefined;
var snapshotPosAsset = undefined; // ground position of tracked snapshot image points
var snapshotAttributesTemplate = undefined;

function resetData () {
    completedEntries.forEach( oe => hideMosaic( oe));
    satelliteEntries = [];
    upcomingEntries = [];
    completedEntries = [];
    pendingHsLists = [];
    mosaicInfos.clear();
}

// published true color mosaics (WMS layers), keyed by "<satId>:<overpass start>". Kept separately since mosaic and
// overpass messages come from different actors
var mosaicInfos = new Map();
var isOrbitalVisible = config.layer.show;

function mosaicKey (satId, start) { return `${satId}:${start}`; }

// hotspot lists we received before their overpasses (data product and overpass messages come from different actors)
var pendingHsLists = [];

class SatelliteEntry {
    constructor(sat) {
        this.satId = sat.satId;
        this.satName = sat.name;
        this.avgSwathWidth = sat.avgSwathWidth;
        this.avgOrbitDuration = sat.avgOrbitDuration;

        this.show = true; // can be changed interactively

        this.prev = 0; // overpass times updated when we get new overpasses and hotspots
        this.next = 0;
    }
}

class OverpassEntry {
    constructor(o) {
        this.satId = o.satId;
        this.start = o.start;
        this.end = o.end;

        this.meanSwathWidth = o.meanSwathWidth;
        this.meanGpDist = gpSecantFromSwathWidth(o.meanSwathWidth); // cartesian3 distance between ground point and swath horizon

        this.track = undefined; // dynamically loaded ground track points
        this.fname = o.fname; // filename to load ground track from

        this.swathEntity = undefined; // set when we interactively select to show
        this.showSwath = false;

        // the data for this overpass - set when we get a hotspots message
        this.hsList = undefined;

        // the true color mosaic for this overpass - set when we get a mosaics/mosaicUpdate message
        this.mosaic = mosaicInfos.get( mosaicKey( o.satId, o.start));
        this.showMosaic = false;
        this.mosaicLayer = undefined; // Cesium.ImageryLayer if shown
    }

    stats () {
        if (this.hsList) {
            let hs = this.hsList;
            if (isNoDataList( hs)) return "no data";
            if (hs.hotspots && hs.hotspots.length > 0 && minClusterSize > 1) { // count displayed hotspots only
                let shown = hs.hotspots.filter( isClusterHotspot);
                let high = shown.filter( h=> h.conf == 2).length;
                return `${high}/${shown.length}`;
            }
            let total = hs.high + hs.nominal + hs.low;
            return `${hs.high}/${total}`;
        } else {
            return "-";
        }
    }
}

// a completed hotspot list for which the importer did not find any input data (e.g. tiles), as opposed to a list of
// processed data without hotspots. Importers without progress info (e.g. FIRMS) are never reported as "no data"
function isNoDataList (hs) {
    let total = (hs.high || 0) + (hs.nominal || 0) + (hs.low || 0);
    return hs.complete && Array.isArray( hs.progress) && hs.progress[0] === 0 && total == 0 &&
           !(hs.hotspots && hs.hotspots.length > 0);
}

function gpSecantFromSwathWidth (s) {
    let alpha = s / util.meanEarthRadius;
    let beta = (Math.PI - alpha) / 2;
    return util.meanEarthRadius * Math.sin(alpha) / Math.sin(beta);
}

createIcon();
createWindow();

var satelliteView = initSatelliteView();
var upcomingView = initUpcomingView();
var completedView = initPastView();
var hotspotView = initHotspotView();
initSnapshotView();


var dataSource = new Cesium.CustomDataSource("orbital");
odinCesium.addDataSource(dataSource);

var maxAgeInDays = config.maxAgeInDays;
var timeSteps = config.timeSteps;
var brightThreshold = config.bright.value;
var brightThresholdColor = config.bright.color;
var frpThreshold = config.frp.value;
var frpThresholdColor = config.frp.color;
var pixelSize = config.pixelSize;
var outlineWidth = config.outlineWidth;

var smallFootprintLength = config.smallFootprintLength;
var smallFootprintDist = config.smallFootprintDist;
var footprintDist = config.footprintDist;

initSliders();

ui.setCheckBox("orbital.sel_sat", selSatOnly);
ui.setCheckBox("orbital.show_history", showHistory);
initClusterChoice();

odinCesium.initLayerPanel("orbital", config, showOrbital);
console.log("odin_orbital initialized");

//--- end init

function createIcon() {
    return ui.Icon("./asset/odin_orbital/polar-sat-icon.svg", (e)=> ui.toggleWindow(e,'orbital'), "polar sat hotspots");
}

function createWindow() {
    return ui.Window("Orbiting Satellites", "orbital", "./asset/odin_orbital/polar-sat-icon.svg")(
        ui.LayerPanel("orbital"),
        ui.Panel("area", false)(
            ui.GeoRectEntryGroup("orbital.bounds", {
                pick: (setValue) => odinCesium.enterGeoRect( setValue),
                keySuggestion: "rect/",
                onChange: (rect) => { if (rect) setArea(rect); else clearArea(); },
                zoom: zoomToArea
            }),
            (areaInfoText = ui.VarText("", "orbital.bounds-info"))
        ),
        ui.Panel("satellite overpasses:", true)(
            ui.List("orbital.satellites", 7, selectOrbitalSatellite),
            ui.RowContainer("start")(
                ui.Label("upcoming"),
                ui.List("orbital.upcoming", 4)
            ),
            ui.RowContainer("start")(
                ui.ColumnContainer("start")(
                    ui.Label("completed"),
                    ui.CheckBox("sel sat", toggleSelSatOnly, "orbital.sel_sat"),
                    ui.CheckBox("area", toggleAreaHotspotsOnly, "orbital.area_hs_only"),
                    ui.CheckBox("follow", toggleFollowLatest, "orbital.follow_latest"),
                    ui.CheckBox("history", toggleShowHistory, "orbital.show_history")
                ),
                ui.ColumnContainer()(
                    ui.List("orbital.past", 6, selectCompleted),
                    ui.RowContainer()(
                        (clusterChoice = ui.Choice("cluster", "orbital.cluster", selectMinClusterSize, "3.8rem")),
                        ui.HorizontalSpacer(2),
                        ui.ListControls("orbital.past",null,null,null,null,clearOrbits)
                    )
                )
            )
        ),
        ui.Panel("hotspots", false)(
            ui.List("orbital.hotspots", 10, null, null, null, zoomToHotspot)
        ),
        ui.Panel("snapshots", false)(
            (snapshotTree = createSnapshotTree()).element,
            ui.RowContainer("end")(
                ui.CheckBox("draw hotspots", toggleDrawSnapshotHotspots, "orbital.snapshot.draw_hs"),
                ui.HorizontalSpacer(1),
                ui.Button("capture", openSnapshotWindow)
            )
        ),
        ui.Panel("display parameters", false)(
            ui.Slider("max age [d]", "orbital.history", setOrbitalHistory),
            ui.Slider("bright [K]", "orbital.bright", setOrbitalBrightThreshold),
            ui.Slider("frp [MW]", "orbital.frp", setOrbitalFrpThreshold),
            ui.Slider("size [pix]", "orbital.pixsize", setOrbitalPixelSize),
            ui.Slider("outline [pix]", "orbital.outline", setOrbitalOutlineWidth)
        )
    );
}

function initSatelliteView() {
    let view = ui.getList("orbital.satellites");
    if (view) {
        ui.setListItemDisplayColumns(view, ["fit", "header"], [
            { name: "show", tip: "show/hide satellite", width: "3rem", attrs: [], map: e => ui.createCheckBox(e.show, toggleShowSatellite) },
            { name: "sat", tip: "satellite name", width: "4rem", attrs: [], map: e => e.satName },
            { name: "swt", tip: "half swath width [km]", width: "4rem", attrs:["fixed", "alignRight"], map: e => Math.round(e.avgSwathWidth / 1000.0) },
            { name: "next", tip: "next upcoming overpass (local)", width: "8rem", attrs: ["fixed", "alignRight"], map: e => util.toLocalMDHMString(e.next) },
            { name: "last", tip: "most recent overpass (local)", width: "8rem", attrs: ["fixed", "alignRight"], map: e => util.toLocalMDHMString(e.prev) }

        ]);
    }
    return view;
}

function initUpcomingView() {
    let view = ui.getList("orbital.upcoming");
    if (view) {
        ui.setListItemDisplayColumns(view, ["fit", "header"], [
            { name: "swt", tip: "show swath/ground track", width: "2rem", attrs: [], map: e => ui.createCheckBox(e.showSwath, toggleShowSwath) },
            { name: "sat", tip: "satellite name", width: "4rem", attrs: [], map: e => satName(e.satId) },
            ui.listItemSpacerColumn(9),
            { name: "date", tip: "overpass end date", width: "7rem", attrs: ["fixed", "alignRight"], map: e => util.toLocalMDHMString(e.end) }        ]);
    }
    return view;
}

function initPastView() {
    let view = ui.getList("orbital.past");
    if (view) {
        ui.setListItemDisplayColumns(view, ["fit", "header"], [
            { name: "swt", tip: "show swath/ground track", width: "2rem", attrs: [], map: e => ui.createCheckBox(e.showSwath, toggleShowSwath) },
            { name: "sat", tip: "satellite name", width: "4rem", attrs: [], map: e => satName(e.satId) },
            { name: "img", tip: "show true color mosaic ('-' if not available (yet))", width: "1.6rem", attrs: [], map: e => e.mosaic ? ui.createCheckBox(e.showMosaic, toggleShowMosaic) : "  -" },
            { name: "hot", tip: "number of high-confidence / total hotspots", width: "6.5rem", attrs: ["fixed", "alignRight"], map: e => e.stats() },
            { name: "date", tip: "overpass end date", width: "8rem", attrs: ["fixed", "alignRight"], map: e => util.toLocalMDHMString(e.end) }
        ]);
    }
    return view;
}

function initHotspotView() {
    let view = ui.getList("orbital.hotspots");
    if (view) {
        ui.setListItemDisplayColumns(view, ["fit", "header"], [
            { name: "conf", tip: "hotspot confidence [0:low,1:med,2:high]", width: "2rem", attrs: ["fixed", "alignRight"], map: e => hotspotConfidence(e) },
            { name: "temp", tip: "hotspot brightness [K]", width: "4rem", attrs: ["fixed", "alignRight"], map: e => util.f_0.format(e.temp) },
            { name: "frp", tip: "hotspot fire radiative power [MW]", width: "4.5rem", attrs: ["fixed", "alignRight"], map: e => util.f_2.format(e.frp) },
            { name: "lon", tip: "longitude", width:  "7rem", attrs: ["fixed", "alignRight"], map: e => util.formatFloat(e.lon,4)},
            { name: "lat", tip: "latitude", width:  "5rem", attrs: ["fixed", "alignRight"], map: e => util.formatFloat(e.lat,4)},
        ]);
    }
    return view;
}

function initSliders() {
    let e = ui.getSlider("orbital.history");
    ui.setSliderRange(e, 0, 20, 1, util.f_0);
    ui.setSliderValue(e, maxAgeInDays);

    e = ui.getSlider("orbital.pixsize");
    ui.setSliderRange(e, 0, 8, 1, util.fmax_0);
    ui.setSliderValue(e, pixelSize);

    e = ui.getSlider("orbital.outline");
    ui.setSliderRange(e, 0, 3, 0.5, util.fmax_1);
    ui.setSliderValue(e, outlineWidth);

    e = ui.getSlider("orbital.bright");
    ui.setSliderRange(e, 0, 400, 25, util.fmax_0);
    ui.setSliderValue(e, brightThreshold);

    e = ui.getSlider("orbital.frp");
    ui.setSliderRange(e, 0, 300, 25, util.fmax_0);
    ui.setSliderValue(e, frpThreshold);
}

function toggleShowSatellite(event) {
    let cb = ui.getCheckBox(event.target);
    if (cb) {
        let se = ui.getListItemOfElement(cb);
        if (se) {
            se.show = ui.isCheckBoxSelected(cb);
            updateUpcoming();
            updateCompleted();
        }
    }
}

function toggleShowSwath (event) {
    let cb = ui.getCheckBox(event.target);
    let oe = ui.getListItemOfElement(cb);

    oe.showSwath = ui.isCheckBoxSelected(cb);

    if (oe.showSwath) {
        if (oe.showSwath) { // check again - could have been de-selected in the meantime
            showSwath(oe);
        }
    } else {
        // TODO - shall we unload the track here if there is no filter rect set ? If there is a rect we need it to filter overpasses
        if (oe.swathEntity) {
            dataSource.entities.remove(oe.swathEntity);
            oe.swathEntity = undefined;
            odinCesium.requestRender(true);
        }
    }
}

function showSwath (oe) {
    if (!oe.swathEntity) {
        oe.swathEntity = createSwathEntity(oe);
        if (oe.swathEntity) {
            dataSource.entities.add( oe.swathEntity);
            dataSource.show = true;
        }
    }
    //odinCesium.requestRender(true);
    odinCesium.render();
}

function satEntry(satId) {
    return satelliteEntries.find( e=> e.satId == satId);
}

function isSatShowing(satId) {
    let se = satEntry(satId);
    if (se) {
        if (selSatOnly) return Object.is( se, selSat);
        return se.show;
    }

    return false;
}

function satName(satId) {
    let se = satelliteEntries.find( e=> e.satId == satId);
    return se ? se.satName : undefined;
}

function hotspotConfidence (e) {
    // TODO - shall we decode the ordinals ?
    return e.conf ? e.conf : "-";
}

function pastClassifier (he) {
    if (he.nGood > 0) {
        if (he.date > now - util.MILLIS_IN_DAY) return ui.createImage("orbital-asset/fire"); // good pix within 24h
        else return "";
    } else return "";
}

function hotspotClassifier (he) {
    if (he.conf > 1) return ui.createImage("orbital-asset/fire");
    else if (he.conf > 0) return "";
    else return "";
}

function initClusterChoice() {
    let items = clusterSizes.map( n=> ({ label: (n <= 1) ? "all" : `≥ ${n}`, value: n }));
    let idx = items.findIndex( it=> it.value == minClusterSize);
    if (idx < 0) { idx = 0; minClusterSize = items[0].value; }
    ui.setChoiceItems( clusterChoice, items, idx);
}

function selectMinClusterSize(event) {
    let item = ui.getSelectedChoiceValue( clusterChoice);
    if (item && item.value != minClusterSize) {
        minClusterSize = item.value;
        updateCompleted(); // update hotspot counts
        updateHotspots();
        showHotspots();
    }
}

// is this hotspot shown with respect to the min cluster size (only applies to hotspots with a 'cluster' attribute)
function isClusterHotspot (hs) {
    return !hs.cluster || hs.cluster >= minClusterSize;
}

function isHotspotInArea (hs) {
    if (area && areaHotspotsOnly) {
        let lat = hs.lat;
        let lon = hs.lon;
        return (lat > area.south) && (lat < area.north) && (lon > area.west) && (lon < area.east);
    } else {
        return true;
    }
}

function updateSatellites () {
    for (let se of satelliteEntries) {
        updateSatEntryNext(se);
        updateSatEntryLast(se);
    }
}

function updateSatEntryNext (se) {
    let next = shownUpcomingEntries.find(e => (e.satId == se.satId));
    if (next) {
        se.next = next.end;
        ui.updateListItem(satelliteView, se);
    }
}

function updateSatEntryLast (se) {
    let last = shownCompletedEntries.find( e=> e.satId == se.satId);
    if (last) {
        se.prev = last.end;
        ui.updateListItem(satelliteView, se);
    }
}

function updateUpcoming() {
    shownUpcomingEntries = filterOverpasses( upcomingEntries);
    ui.setListItems(upcomingView, shownUpcomingEntries);
}

function updateCompleted() {  // FIXME
    shownCompletedEntries = filterOverpasses( completedEntries);

    if (followLatest) {
        ui.setListItems(completedView, shownCompletedEntries);
        ui.selectFirstListItem( completedView);

    } else { // try to restore selection
        let lastSel = selCompleted;
        if (lastSel && !shownCompletedEntries.includes(lastSel)) lastSel = undefined;

        ui.setListItems(completedView, shownCompletedEntries);

        if (lastSel) ui.setSelectedListItem(completedView,lastSel); // restore selection
    }
}

function filterOverpasses (overpasses) {
    let matches = [];
    for (let oe of overpasses) {
        if (isSatShowing(oe.satId)) {
            if (isAreaOverpass(oe)) {
                matches.push(oe)
            }
        }
    }
    return matches;
}

// note this returns a new array with all overpasses, sorted by ascending overpass end times
function allOverpasses() {
    return completedEntries.toReversed().concat( upcomingEntries);
}

// the ascending end time ordered list of all showing overpasses (selected satellites)
function allShowingOverpasses() {
    return completedEntries.filter( (oe)=>isSatShowing(oe.satId)).toReversed()
        .concat( upcomingEntries.filter((oe)=>isSatShowing(oe.satId)));
}

function isAreaOverpass(oe) {
    // check if at least one vertex is within swath of this overpass
    if (areaVertices && areaVertices.length > 0) {
        let track = oe.track;
        if (track) {
            let d2Max = util.pow2(oe.meanGpDist);

            for (let v of areaVertices) {
                let i = findClosestIndex(track, v);
                if (i >= 0) {
                    let d2 = distSquared( v, track[i]);
                    if (d2 <= d2Max) return true;
                }
            }
        } else {
            console.log("warning - overpass has no track", oe.end);
        }
        return false;
    }

    return true; // this is conservative
}

function updateHotspots() {
    // if hsList is still in flight this will be called again after it was loaded
    if (selCompleted && selCompleted.hsList && selCompleted.hsList.hotspots){
        ui.setListItems(hotspotView, selCompleted.hsList.hotspots.filter( isClusterHotspot));
        setHotspotAssets();
    } else {
        ui.clearList(hotspotView);
    }
}

function handleWsMessages(msgType, msg) {
    switch (msgType) {
        case "satellites":
            handleSatelliteMessage(msg); break;
        case "overpasses":
            handleOverpassMessage(msg); break;
        case "hotspots":
            handleHotspotMessage(msg); break;
        case "mosaics":
            handleMosaicsMessage(msg); break;
        case "mosaicUpdate":
            handleMosaicUpdateMessage(msg); break;
        case "snapshots":
            handleSnapshotsMessage(msg); break;
        case "snapshot":
            snapshotTree.updateEntry(msg); break;
        case "snapshotRemoved":
            snapshotTree.removeFile(msg.file); break;
        case "snapshotPathRemoved":
            snapshotTree.removePath(msg.path); break;
        case "paths":
            handleSnapshotPathsMessage(msg); break;
        default:
            console.log("unknown websock message ", msgType, " ignored");
            break;
    }
}

// we get this message for each websocket initialization and it is always the first (followed by overpasses and then hotspots)
function handleSatelliteMessage(satellites) {
    if (lastInit) { // this is a re-initialization (probably the websocket got re-opened)
        console.log("resetting orbiting satellite data");
        resetData();
    }
    lastInit = Date.now();

    satellites.forEach( sat=> satelliteEntries.push( new SatelliteEntry(sat)));
    ui.setListItems( satelliteView, satelliteEntries);
}

function handleOverpassMessage(overpasses) {
    // this is async - we do need the utcClock to be initialized so this has to go through the respective promise
    odinCesium.withCurrentUtcMillis( (now) => {
        let loadPromises = [];
        for (let o of overpasses) {
            let oe = new OverpassEntry(o);
            sortInOverpass(oe, now);
            loadPromises.push( loadTrack(oe));
        }

        util.withAllPromises( loadPromises, ()=> {
            updateAll();
            attachPendingHotspots();
            attachPendingMosaics();
        });
    });
}

function sortInOverpass (newEntry, now) {
    if (newEntry.end <= now) { // completed overpass - latest on top
        for (let i =0; i<completedEntries.length; i++) {
            let e = completedEntries[i];
            if (newEntry.end > e.end) {
                completedEntries.splice(i,0,newEntry);
                return;
            } else if (isSameOverpass(newEntry, e)) {
                return; // we already have this one
            }
        }
        completedEntries.push( newEntry);

    } else { // upcoming overpass - next on top
        for (let i =0; i<upcomingEntries.length; i++) {
            let e = upcomingEntries[i];
            if (newEntry.end <= e.end) {
                upcomingEntries.splice(i,0,newEntry);
                return;
            } else if (isSameOverpass(newEntry, e)) {
                return; // we already have this one
            }
        }
        upcomingEntries.push( newEntry);

        if (!moveTimer) { // start the timer to check for completed overpasses
            moveTimer = setInterval( moveCompletedOverpasses, config.checkInterval);
        }
    }
}

function isSameOverpass (a, b) {
    let maxDeltaMs = 1000;
    return (a.satId == b.satId)
            &&  (Math.abs(a.start - b.start) < maxDeltaMs)
            &&  (Math.abs(a.end - b.end) < maxDeltaMs);
}

// this returns a future that resolves once we have the full track
function loadTrack (oe) {
    let url = "orbital-data/" + oe.fname;
    return fetch(url).then( (response) => { // TODO - this should handle errors
        if (response.ok) {
            response.json().then( (fullOverpass) => {
                oe.track = fullOverpass.track;
            });
        }
    });
}

// note we have to do this periodically since setTimeout() does not properly account for system suspension/sleep
function moveCompletedOverpasses () {
    odinCesium.withCurrentUtcMillis( (now) => updateCompletedOverpasses(now));
}

function updateCompletedOverpasses (now) {
    dropOldCompletedOverpasses(now);

    let update = false;
    while (upcomingEntries.length > 0 && upcomingEntries[0].end <= now) {
        completedEntries.splice( 0, 0, upcomingEntries[0]);
        upcomingEntries.splice( 0, 1);
        update = true;
    }

    if (update) {
        updateAll();

        if ((upcomingEntries.length == 0) && moveTimer) { // nothing left to move, stop checking
            clearInterval( moveTimer);
            moveTimer = undefined;
        }
    }
}

function dropOldCompletedOverpasses (now) {
    let maxAgeInMillis = maxAgeInDays * 86400000;
    for (let i = completedEntries.length - 1; i>= 0; i--) {
        if ((now - completedEntries[i].end) > maxAgeInMillis) {
            hideMosaic( completedEntries[i]);
            completedEntries.pop();
        }
    }
}

function updateAll() {
    updateUpcoming();
    updateCompleted();
    updateSatellites();
}

function handleHotspotMessage(hotspots) {
    odinCesium.withCurrentUtcMillis( (now) => { // we don't have overpasses until we have the UTC clock set
        updateCompletedOverpasses(now); // first make sure we have up-to-date completedEntries

        for (let hsList of hotspots) {
            if (!attachHotspots( hsList)) { // we don't have the overpass yet - keep it until we get it
                pendingHsLists = pendingHsLists.filter( (h) => !((h.satId == hsList.satId) && (h.end == hsList.end)));
                pendingHsLists.push( hsList);
            }
        }
    });
}

function attachHotspots (hsList) {
    let oe = completedEntries.find( (oe) => { return (oe.satId == hsList.satId) && (oe.end == hsList.end); });
    if (oe) {
        oe.hsList = hsList;
        ui.updateListItem( completedView, oe); // might not show if filtered
        loadHotspots(oe); // trampoline action - load full hsList (with hotspots) from file
        return true;
    } else {
        return false;
    }
}

function attachPendingHotspots () {
    if (pendingHsLists.length > 0) {
        pendingHsLists = pendingHsLists.filter( (hsList) => !attachHotspots( hsList));
        if (pendingHsLists.length > 0) console.log("orbital hotspot lists without overpasses: ", pendingHsLists.length);
    }
}

function loadHotspots (oe) {
    let url = "orbital-data/" + oe.hsList.fname;
    fetch(url).then( (response) => {
        if (response.ok) {
            response.json().then( (hsList) => {
                oe.hsList = hsList;
                computeHotspotFootprints( hsList.hotspots);
                ui.updateListItem( completedView, oe); // counts might depend on cluster filter
                updateHotspots();
            })
        }
    })
}

function computeHotspotFootprints (hotspots) {
    for (let h of hotspots) {
        let lon = h.lon;
        let lat = h.lat;
        h.geoPos = Cesium.Cartographic.fromDegrees( lon, lat);

        h.area.push( h.area[0]); // close polygon
    }
}

function showOrbital(cond) {
    isOrbitalVisible = cond;
    completedEntries.forEach( oe => { if (oe.mosaicLayer) oe.mosaicLayer.show = cond; });
    showHotspotAssets(cond);
    if (areaAsset) areaAsset.show = cond;
    odinCesium.requestRender();
 }


function showHotspotAssets(isVisible) {
    if (hsPointPrimitive) hsPointPrimitive.show = isVisible;
    if (hsFootprintPrimitive) hsFootprintPrimitive.show = isVisible;
    odinCesium.requestRender();
}

function showHotspots() {
    if (selCompleted) {
        setHotspotAssets();
    } else {
        clearHotspotAssets();
    }
}

function setHotspotAssets() {
    clearHotspotAssets();

    if (selCompleted) { // if none is selected we don't have anything to display
        let refDate = selCompleted.end;
        let areaGeoms = [];
        let outlineGeoms = [];
        let points = [];

        let areaDCAttr = new Cesium.DistanceDisplayConditionGeometryInstanceAttribute( 0, footprintDist);
        let smallOutlineColorAttr = Cesium.ColorGeometryInstanceAttribute.fromColor( brightThresholdColor);
        let smallOutlineDCAttr = new Cesium.DistanceDisplayConditionGeometryInstanceAttribute(0, smallFootprintDist);
        let smallFootprintPointDC = new Cesium.DistanceDisplayCondition( smallFootprintDist, Number.MAX_VALUE);

        let selIdx = shownCompletedEntries.findIndex( (oe) => Object.is( selCompleted, oe));
        let i0 = showHistory ? shownCompletedEntries.length-1 : selIdx;

        for (let i = selIdx; i<= i0; i++) { // z-order of entities is in order of addition
            let oe = shownCompletedEntries[i];
            if (oe.hsList && oe.hsList.hotspots) {
                let clr = getFootprintColor( oe.end, refDate);
                if (clr) {
                    let clrAttr = Cesium.ColorGeometryInstanceAttribute.fromColor(clr);

                    for (let h of oe.hsList.hotspots) {
                        if (isClusterHotspot( h) && (!area || isHotspotInArea( h))) {
                            areaGeoms.push( new Cesium.GeometryInstance({ // we always show the footprint area
                                geometry: new Cesium.PolygonGeometry({
                                    polygonHierarchy: new Cesium.PolygonHierarchy(h.area),
                                }),
                                attributes: {
                                    color: clrAttr,
                                    distanceDisplayCondition: areaDCAttr
                                }
                            }));

                            if (i == selIdx) { // points and (small footprint) outlines are only shown for the selected overpass
                                let position = Cesium.Cartesian3.clone( h.pos); // don't modify h.pos (terrain might change)

                                // points are not Geometries - PointPrimitives do not support clamp-to-ground so we have project to ellipsoid surface
                                if (!odinCesium.isUsingTopoTerrain()) {
                                    Cesium.Ellipsoid.WGS84.scaleToGeodeticSurface( position, position);
                                }

                                let point = {
                                    position,
                                    pixelSize: pixelSize,
                                    color: brightThresholdColor
                                };
                                if (h.frp >= frpThreshold) {
                                    point.outlineWidth = outlineWidth;
                                    point.outlineColor = frpThresholdColor;
                                }
                                points.push(point);

                                if (isSmallFootprintHotspot(h)) { // hide point when we get close, display footprint outline instead
                                    point.distanceDisplayCondition = smallFootprintPointDC;

                                    outlineGeoms.push( new Cesium.GeometryInstance({
                                        geometry: new Cesium.GroundPolylineGeometry({
                                            positions: h.area
                                        }),
                                        attributes: {
                                            color: smallOutlineColorAttr,
                                            distanceDisplayCondition: smallOutlineDCAttr
                                        }
                                    }));
                                }

                            }
                        }
                    }
                }
            }
        }

        setFootprintAssets( areaGeoms);
        setFootprintOutlineAssets( outlineGeoms);
        setPointAssets( points);
    }
}

function isSmallFootprintHotspot (h) {
    return Math.min( h.scan, h.track) < smallFootprintLength;
}

function setFootprintAssets (geoms) {
    if (geoms.length > 0) {
        hsFootprintPrimitive = new Cesium.GroundPrimitive({
            geometryInstances: geoms,
            allowPicking: false,
            //asynchronous: true,
            //releaseGeometryInstances: true,
            //vertexCacheOptimize: true,

            appearance: new Cesium.PerInstanceColorAppearance({
                faceForward: true,
                flat: true,
                translucent: true,
                //renderState: { depthTest: { enabled: false, } }, // this makes it appear always on top but translucent
            }),
        });
        odinCesium.addPrimitive(hsFootprintPrimitive);
    }
}

function setFootprintOutlineAssets (geoms) {
    if (geoms.length > 0) {
        hsOutlinePrimitive = new Cesium.GroundPolylinePrimitive({
            geometryInstances: geoms,
            allowPicking: false,
            appearance: new Cesium.PolylineColorAppearance()
        });

        odinCesium.addPrimitive( hsOutlinePrimitive);
    }
}

function setPointAssets (points) {
    if (points.length > 0) {
        hsPointPrimitive = new Cesium.PointPrimitiveCollection({
            blendOption: Cesium.BlendOption.OPAQUE
        });
        points.forEach( p=> {
            // while the Cesium doc does not mention it the PointPrimitive ctor does honor a distanceDisplayCondition
            // and hence we don't have to set it here explicitly
            hsPointPrimitive.add(p);
        });
        odinCesium.addPrimitive(hsPointPrimitive);
    }

    odinCesium.requestRender();
}

function getFootprintColor(oeDate, refDate) {
    let dt = util.hoursFromMillis(refDate - oeDate); // refDate is always > oeDate

    for (let i = 0; i < timeSteps.length; i++) {
        let ts = timeSteps[i];
        if (dt < ts.hours) {
            return ts.color;
        }
    }

    return timeSteps[timeSteps.length - 1].color; // we use the last as the catch-all
}

function createSwathEntity (oe) {
    //let earth = Cesium.Ellipsoid.WGS84;
    let cfg = config;

    // track is already in ECEF Cartesian3 coords (on ellipsoid)
    let pts = util.downSampleWithFirstAndLast(oe.track,10);

    //let cp = earth.scaleToGeodeticSurface(pts[Math.round(pts.length/2)]);
    let cp = pts[Math.round(pts.length/2)];

    let info = `${satName(oe.satId)}\n${util.toLocalDateString(oe.end)}\n${util.toLocalHMTimeString(oe.start)} - ${util.toLocalHMTimeString(oe.end)}`;

    return new Cesium.Entity( {
        position: cp,
        corridor: {
            positions: pts,
            width: 2*oe.meanSwathWidth,
            cornerType: Cesium.CornerType.MITERED,
            material: cfg.swathColor,
            height: 0,
            heightReference: Cesium.HeightReference.CLAMP_TO_GROUND,
            //distanceDisplayCondition: cfg.swathDC // Cesium BUG ? does not work correctly
        },
        polyline: {
            positions: pts,
            material: cfg.trackColor,
            clampToGround: true,
            //distanceDisplayCondition: cfg.swathDC
        },
        label: {
            text: info,
            font: cfg.font,
            fillColor: cfg.labelColor,
            //heightReference: Cesium.HeightReference.CLAMP_TO_GROUND,
            //distanceDisplayCondition: cfg.swathDC
        }
    });
}

function clearHotspotAssets() {
    if  (hsFootprintPrimitive || hsPointPrimitive || hsOutlinePrimitive){
        if (hsFootprintPrimitive) {
            odinCesium.removePrimitive(hsFootprintPrimitive);
            hsFootprintPrimitive = undefined;
        }

        if (hsOutlinePrimitive) {
            odinCesium.removePrimitive(hsOutlinePrimitive);
            hsOutlinePrimitive = undefined;
        }

        if (hsPointPrimitive) {
            odinCesium.removePrimitive(hsPointPrimitive);
            hsPointPrimitive = undefined;
        }

        odinCesium.requestRender();
    }
}

//--- interaction

function clearOrbits () {
    ui.clearSelectedListItem(upcomingView);
    ui.clearListItemCheckBoxes(upcomingView);

    ui.clearSelectedListItem(completedView);
    ui.clearListItemCheckBoxes(completedView);
    completedEntries.forEach( oe => hideMosaic( oe)); // the mosaic checkboxes were just cleared

    clearHotspotAssets();
    odinCesium.requestRender();
}

function clearHotspots() {
    ui.clearSelectedListItem(completedView);
    clearHotspotAssets();
    odinCesium.requestRender();
}

function resetDisplayParams() {
    timeSteps = structuredClone(config.timeSteps);
    brightThreshold = structuredClone(config.bright);
    frpThreshold = structuredClone(config.frp);
}

function selectOrbitalSatellite(event) {
    selSat = ui.getSelectedListItem(satelliteView);
    if (selSatOnly) {
        updateUpcoming();
        updateCompleted();
    }
}

function toggleSelSatOnly(event) {
    selSatOnly = ui.isCheckBoxSelected(event);
    if (selSat) {
        updateUpcoming();
        updateCompleted();
    }
}

function toggleFollowLatest(event){
    followLatest = ui.isCheckBoxSelected(event);
    if (followLatest) {
        ui.selectFirstListItem( completedView);
    }
}

function toggleAreaHotspotsOnly(event){
    areaHotspotsOnly = ui.isCheckBoxSelected(event);
    if (area) {
        updateHotspots();
        showHotspots();
    }
}

function selectCompleted(event) {
    selCompleted = ui.getSelectedListItem(completedView);
    updateHotspots();
    showHotspots();
    if (snapshotWindow) snapshotWindow.setFilename( snapshotFilenameSuggestion()); // includes satellite and date
}

function zoomToHotspot(event) {
    let h = ui.getSelectedListItem(event);
    if (h) {
        odinCesium.zoomTo(Cesium.Cartesian3.fromDegrees(h.lon, h.lat, zoomHeight));
    }
}

function toggleShowHistory(event) {
    showHistory = ui.isCheckBoxSelected(event.target);
    if (selCompleted) {
        showHotspots();
    }
}

//--- interactive area selection

function clearArea() {
    if (area) {
        area = undefined;
        areaVertices = undefined;
    }
    if (areaAsset) {
        odinCesium.removeEntity(areaAsset);
        areaAsset = undefined;
    }

    ui.setVarText(areaInfoText, null);

    updateAll();
    showHotspots();
    odinCesium.requestRender();
}

function setArea (rect) {
    area = rect;
    areaVertices = odinCesium.cartesian3ArrayFromDegreesRect(rect);

    setAreaInfo();
    setAreaAsset();

    updateAll();
}

function setAreaInfo () {
    if (area) {
        let du = util.distanceBetweenGeoPos( area.west, area.north, area.east, area.north);
        let dv = util.distanceBetweenGeoPos( area.west, area.north, area.west, area.south);
        let sqAcres = util.fmax_0.format(util.squareMetersToAcres( du * dv));
        let duMi = util.fmax_1.format(util.metersToUsMiles(du));
        let dvMi = util.fmax_1.format(util.metersToUsMiles(dv));
        ui.setVarText(areaInfoText, `${duMi} × ${dvMi} miles, ${sqAcres} acres`);
    }
}

function setAreaAsset() {
    if (areaAsset) {
        odinCesium.removeEntity(areaAsset);
    }

    areaAsset = new Cesium.Entity({
        polyline: {
            positions: areaVertices,
            clampToGround: true,
            width: 1,
            material: Cesium.Color.YELLOW
        },
        selectable: false
    });
    odinCesium.addEntity(areaAsset);
}


function zoomToArea(area) {
    if (area) {
        let rect = Cesium.Rectangle.fromDegrees( area.west, area.south, area.east, area.north);
        let cameraPos = odinCesium.viewer.camera.getRectangleCameraCoordinates(rect);
        odinCesium.zoomTo(cameraPos);
    }
}

//--- layer parameters

function setOrbitalBrightThreshold(event) {
    brightThreshold = ui.getSliderValue(event.target);
    if (hsPointPrimitive) {
        showHotspots(ui.getSelectedListItemIndex(completedView));
    }
}

function setOrbitalFrpThreshold(event) {
    frpThreshold = ui.getSliderValue(event.target);
    if (hsPointPrimitive) {
        showHotspots(ui.getSelectedListItemIndex(completedView));
    }
}

function setOrbitalPixelSize(event) {
    pixelSize = ui.getSliderValue(event.target);
    if (hsPointPrimitive) {
        const len = hsPointPrimitive.length;
        for (let i = 0; i < len; ++i) {
            hsPointPrimitive.get(i).pixelSize = pixelSize;
        }
        odinCesium.requestRender();
    }
}

function setOrbitalOutlineWidth(event) {
    outlineWidth = ui.getSliderValue(event.target);
    if (hsPointPrimitive) {
        const len = hsPointPrimitive.length;
        for (let i = 0; i < len; ++i) {
            hsPointPrimitive.get(i).outlineWidth = outlineWidth;
        }
        odinCesium.requestRender();
    }
}

function setOrbitalHistory(event) {
    maxAgeInDays = ui.getSliderValue(event.target);
    if (hsFootprintPrimitive && showHistory) {
        showHotspots();
    }
}

// both ps and p are Cartesian3
function findClosestIndex (ps, p) {
    let len = ps.length;

    // corner cases
    if (len == 0) { return -1; }
    if (len == 1) { return 0 } // only choice
    if (len == 2) { return distSquared( ps[1], p) > distSquared( ps[0], p) ? 0 : 1 }

    let l = 1;
    let r = len-2;
    let i = Math.trunc(r/2);

    let di = distSquared( ps[i], p);
    let dl = di - distSquared( ps[i-1], p);
    let dr = distSquared( ps[i+1], p) - di;

    while (Math.sign(dl) == Math.sign(dr)) {
        if (dr < 0.0) {  // bisect right
            l = i;
          } else {  // bisect left
            r = i;
          }
          let i_last = i;
          i = Math.trunc((l + r)/2);
          if (i == i_last) { break; }

          di = distSquared( ps[i], p);
          dl = di - distSquared( ps[i-1], p);
          dr = distSquared( ps[i+1], p) - di;
    }

    return i;
}

// both p and q are Cartesian3
function distSquared (p, q) {
    let dx = p.x - q.x;
    let dy = p.y - q.y;
    let dz = p.z - q.z;

    return (dx*dx + dy*dy + dz*dz);
}

//--- shared items

//--- true color mosaics

// snapshot of all published mosaics of a source (sent on connection or when the respective mosaic actor gets
// initialized): {source, mosaics:[..]}. There can be several sources (e.g. Sentinel-2 and Sentinel-3 OLCI)
function handleMosaicsMessage (msg) {
    let layers = new Set( msg.mosaics.map( m => m.layer));
    for (let [key,info] of mosaicInfos) { // remove mosaics of this source that are no longer published
        if (info.source === msg.source && !layers.has( info.layer)) setOverpassMosaic( key, undefined);
    }
    for (let m of msg.mosaics) setOverpassMosaic( mosaicKey( m.satId, m.start), m);
}

function handleMosaicUpdateMessage (update) {
    for (let layer of update.removed) {
        for (let [key,info] of mosaicInfos) { if (info.layer === layer) setOverpassMosaic( key, undefined); }
    }
    for (let m of update.updated) setOverpassMosaic( mosaicKey( m.satId, m.start), m);
}

// set (or remove if info is undefined) the mosaic of an overpass. If it is shown and has a new version we reload it
function setOverpassMosaic (key, info) {
    if (info) mosaicInfos.set( key, info); else mosaicInfos.delete( key);

    let oe = completedEntries.find( oe => mosaicKey( oe.satId, oe.start) === key);
    if (oe) {
        let prev = oe.mosaic;
        oe.mosaic = info;
        if (!info) {
            hideMosaic( oe);
        } else if (oe.showMosaic && (!prev || prev.version !== info.version)) {
            showMosaic( oe); // replace with new version
        }
        ui.updateListItem( completedView, oe); // might not show if filtered
    }
}

// mosaics might have been published before we got the overpass (e.g. on connection)
function attachPendingMosaics () {
    for (let oe of completedEntries) {
        if (!oe.mosaic) {
            let info = mosaicInfos.get( mosaicKey( oe.satId, oe.start));
            if (info) {
                oe.mosaic = info;
                ui.updateListItem( completedView, oe);
            }
        }
    }
}

function toggleShowMosaic (event) {
    let cb = ui.getCheckBox( event.target);
    let oe = cb ? ui.getListItemOfElement( cb) : undefined;
    if (!oe) return;
    if (ui.isCheckBoxSelected( cb)) showMosaic( oe); else hideMosaic( oe);
}

// show (or replace) the WMS layer of the overpass mosaic
function showMosaic (oe) {
    let info = oe.mosaic;
    if (!info) return;

    let prev = oe.mosaicLayer;
    let mc = config.mosaic;
    // a WMS GetMap URL template for EPSG:4326 tiles of 256 declared pixels (which determines the tile level Cesium
    // selects) but images with `oversample` times the resolution. The version parameter avoids stale cached images
    let px = 256 * (mc.oversample || 1);
    let provider = new Cesium.UrlTemplateImageryProvider({
        url: `${mc.wmsUrl}?service=WMS&version=1.1.1&request=GetMap&layers=${info.layer}&styles=&srs=EPSG:4326` +
             `&format=image/png&transparent=true&width=${px}&height=${px}&v=${info.version}` +
             `&bbox={westDegrees},{southDegrees},{eastDegrees},{northDegrees}`,
        tilingScheme: new Cesium.GeographicTilingScheme(),
        rectangle: Cesium.Rectangle.fromDegrees( info.bounds[0], info.bounds[1], info.bounds[2], info.bounds[3]),
        tileWidth: 256,
        tileHeight: 256,
        maximumLevel: mc.maximumLevel,
    });
    let layer = new Cesium.ImageryLayer( provider);
    layer.alpha = mc.opacity;
    layer.show = isOrbitalVisible;
    oe.mosaicLayer = layer;
    oe.showMosaic = true;

    // the registered imagery layers have to be set first (they replace all existing layers)
    odinCesium.imageryReadyPromise.then( () => {
        if (oe.mosaicLayer === layer) {
            odinCesium.addImageryLayerAboveBase( layer); // replaces the base map but doesn't cover overlays and data layers
            if (prev) removeImageryLayer( prev);
            odinCesium.requestRender();
        }
    });
}

function hideMosaic (oe) {
    if (oe.mosaicLayer) {
        removeImageryLayer( oe.mosaicLayer);
        oe.mosaicLayer = undefined;
    }
    oe.showMosaic = false;
}

function removeImageryLayer (layer) {
    if (odinCesium.viewer.imageryLayers.contains( layer)) odinCesium.viewer.imageryLayers.remove( layer, true);
    odinCesium.requestRender();
}

/* #region snapshots ***********************************************************************************************/

// true color snapshots of user selected areas of Sentinel-2 overpasses at native (10m) resolution. Snapshots are
// created and stored on the server (see odin_orbital::snapshot_service) and can be annotated with label rectangles and
// YAML attributes, e.g. to collect training data for AI models. New snapshots and annotation changes are broadcast to
// all clients

function snapshotConf () { return config.snapshot || {}; }

// the tree of stored snapshots and dataset paths (see ui_windows.SnapshotTree). Double clicking a snapshot opens a
// SnapshotImageWindow, double clicking a directory its attributes window (`<dir>/_dir.yaml`)
function createSnapshotTree() {
    let sc = snapshotConf();
    return new wnd.SnapshotTree( "orbital.snapshots", {
        service: SNAPSHOT_MODULE_PATH,
        mapName: mapSnapshotNodeName,
        annotationUrl: "./orbital-snapshot-annotation",
        removeUrl: "./orbital-snapshot-remove",
        enhanceUrl: "./orbital-snapshot-enhance",
        cutUrl: "./orbital-snapshot-cut",
        labelsSymbol: sc.labelsSymbol,
        attributesSymbol: sc.attributesSymbol,
        dirAttributesTemplate: sc.dirAttributesTemplate,
        dirAttributesHeight: sc.attributesHeight,
        describe: (e) => `"${e.file}" (${e.satName} ${util.toLocalMDHMString( e.overpassEnd)})`,
        createImageWindow: (entry, wopts) => new SnapshotImageWindow( entry, wopts),
        onChange: () => { if (snapshotWindow) snapshotWindow.update(); } // filename might exist now
    });
}

const DTG_RE = /(.+__)?(\d\d\d\d-\d\d-\d\d)-(\d\d)(\d\d)z(__.+)?/;

// this assumes a <camera>__<dtg>__<zoom>__<azimuth>.* filename
// note that users might chose other filenames so this should make an effort to not interfere
// it especially should leave dir names untouched (other than swapping the group separator)
function mapSnapshotNodeName(s) {
    s = s.replace(DTG_RE, "$1$2 $3:$4 Z$5");
    return s.replaceAll("__", "・");
}

function initSnapshotView() {
    snapshotTree.setColumns([
    //    { name: "sat", tip: "satellite name", width: "4rem", attrs: [], map: e => e.satName },
    //    { name: "date", tip: "overpass end date (local)", width: "8rem", attrs: ["fixed", "alignRight"], map: e => util.toLocalMDHMString(e.overpassEnd) }
    ]);
    loadSnapshotAttributesTemplate();
}

async function loadSnapshotAttributesTemplate() {
    let url = snapshotConf().attributesTemplate;
    if (url) {
        try {
            let response = await fetch( url);
            if (!response.ok) throw new Error(`HTTP ${response.status}`);
            snapshotAttributesTemplate = await response.text();
        } catch (e) {
            console.warn(`cannot load snapshot attributes template ${url}: ${e}`);
        }
    }
}

function snapshotName (e) { return e.file.split('/').pop(); }

//--- server messages

// sent by the server for each new connection (only if it supports snapshots)
function handleSnapshotsMessage (msg) {
    snapshotConfig = { sources: msg.sources || [] };
    snapshotTree.setEnhancements( msg.enhancements); // server side image enhancements (e.g. super resolution)
    snapshotTree.setEntries( msg.snapshots);
}

// dataset paths and directory attribute stamps of the server (sent on connection and broadcast when changed)
function handleSnapshotPathsMessage (msg) {
    snapshotPaths = { root: msg.root, maxDepth: msg.maxDepth, paths: msg.paths || [] };
    snapshotTree.setPaths( msg);
    if (snapshotWindow) snapshotWindow.setPaths( snapshotPaths.paths, snapshotPaths.maxDepth);
}

//--- snapshot window (capture area, dataset path and filename)

function openSnapshotWindow (event) {
    if (!snapshotConfig) return dialogs.alert("this server does not support snapshots", "Snapshot");

    if (snapshotWindow && snapshotWindow.isOpen()) {
        snapshotWindow.raise();
    } else {
        snapshotWindow = new wnd.RectSnapshotWindow( "Capture Snapshot", "orbital.snapshot", {
            root: snapshotPaths.root,
            paths: snapshotPaths.paths,
            maxDepth: snapshotPaths.maxDepth,
            filename: snapshotFilenameSuggestion(),
            actionLabel: "capture",
            action: captureSnapshot,
            addPath: (path) => wnd.addSnapshotPath( SNAPSHOT_MODULE_PATH, snapshotPaths.root, path),
            removePath: (path) => snapshotTree.requestRemovePath( path),
            countFiles: (path) => snapshotTree.countFiles( path),
            validateFilename: (path, filename) => snapshotTree.hasFile( `${path}/${filename}`) ? "file exists" : null,
            area: {
                pick: (setValue) => odinCesium.enterGeoRect( setValue),
                keySuggestion: "rect/",
                onChange: (rect) => setSnapshotArea( rect),
                zoom: zoomToArea
            },
            closeAction: () => { snapshotWindow = undefined; },
            x: event ? event.clientX + 10 : undefined,
            y: event ? event.clientY - 300 : undefined
        });
    }
}

// `<event>__<overpass-end>__<sat>` following the data file name pattern convention (area name first, then UTC date).
// The "<event>" placeholder has to be replaced by the user (it is not a valid filename)
function snapshotFilenameSuggestion () {
    let oe = selCompleted;
    if (!oe || !isSnapshotSat( oe.satId)) return "";
    return `${util.toFnameHmzDtg( oe.end)}__${util.toFnameGroup( satName( oe.satId))}`;
}

function setSnapshotArea (rect) {
    if (snapshotAreaAsset) {
        dataSource.entities.remove( snapshotAreaAsset);
        snapshotAreaAsset = undefined;
    }
    if (rect) {
        snapshotAreaAsset = new Cesium.Entity({
            polyline: {
                positions: odinCesium.cartesian3ArrayFromDegreesRect( rect),
                clampToGround: true,
                width: 2,
                material: snapshotConf().areaColor || Cesium.Color.LIME
            },
            selectable: false
        });
        dataSource.entities.add( snapshotAreaAsset);
    }
    odinCesium.requestRender();
}

// [width,height] of a GeoRect in meters (max of the north/south edge widths)
function geoRectSize (r) {
    let w = Math.max( util.distanceBetweenGeoPos( r.west, r.north, r.east, r.north), util.distanceBetweenGeoPos( r.west, r.south, r.east, r.south));
    let h = util.distanceBetweenGeoPos( r.west, r.north, r.west, r.south);
    return [w, h];
}

//--- capture

// the snapshot source of the server for satellite `satId` ({name,maxSize,satIds}), undefined if there is none
function snapshotSource (satId) {
    return snapshotConfig ? snapshotConfig.sources.find( s => s.satIds.includes( satId)) : undefined;
}

function isSnapshotSat (satId) { return snapshotSource( satId) !== undefined; }

// the fraction of the points of `area` (corners and center) that are within the swath of overpass `oe`
function areaSwathCoverage (oe, area) {
    let track = oe.track;
    if (!track || track.length < 2) return undefined;

    let pts = [ [area.west, area.south], [area.west, area.north], [area.east, area.north], [area.east, area.south],
                [(area.west + area.east)/2, (area.south + area.north)/2] ];
    let n = 0;
    for (const [lon, lat] of pts) {
        if (distanceToTrack( track, Cesium.Cartesian3.fromDegrees( lon, lat)) <= oe.meanSwathWidth) n++;
    }
    return n / pts.length;
}

// min distance [m] of ECEF point p to the polyline of track points
function distanceToTrack (track, p) {
    let minDist = Number.MAX_VALUE;
    for (let i = 1; i < track.length; i++) {
        let a = track[i-1], b = track[i];
        let abx = b.x - a.x, aby = b.y - a.y, abz = b.z - a.z;
        let apx = p.x - a.x, apy = p.y - a.y, apz = p.z - a.z;
        let ab2 = abx*abx + aby*aby + abz*abz;
        let t = (ab2 > 0) ? Math.min( 1, Math.max( 0, (apx*abx + apy*aby + apz*abz) / ab2)) : 0;
        let dx = apx - t*abx, dy = apy - t*aby, dz = apz - t*abz;
        minDist = Math.min( minDist, Math.sqrt( dx*dx + dy*dy + dz*dz));
    }
    return minDist;
}

// action of the snapshot window: check the (currently) selected overpass and the capture area and send the capture
// request. The new snapshot is broadcast by the server, errors are only reported to us
async function captureSnapshot (path, filename, w) {
    let oe = selCompleted;
    if (!oe) return dialogs.alert("please select a completed overpass", "Snapshot");
    let src = snapshotSource( oe.satId);
    if (!src) return dialogs.alert(`no true color snapshots for ${satName(oe.satId)}`, "Snapshot");
    if (src.name === "sentinel3_olci" || src.name === "jpss_viirs") { // OLCI and VIIRS snapshots are read from the overpass mosaic
        let sensor = (src.name === "jpss_viirs") ? "VIIRS" : "OLCI";
        if (!oe.mosaic) return dialogs.alert(`no ${sensor} mosaic available (yet) for the ${satName(oe.satId)} overpass ${util.toLocalMDHMString(oe.end)}`, "Snapshot");
    } else if (!oe.mosaic && !oe.hsList) {  // both are computed from the tiles of the overpass
        return dialogs.alert(`no tiles available (yet) for the ${satName(oe.satId)} overpass ${util.toLocalMDHMString(oe.end)}`, "Snapshot");
    }

    let area = w.getArea();
    if (!area) return dialogs.alert("please select a capture area", "Snapshot");
    let [aw, ah] = geoRectSize( area);
    if (aw > src.maxSize || ah > src.maxSize) {
        return dialogs.alert(`capture area too large (max ${util.fmax_1.format(src.maxSize/1000)} km for ${satName(oe.satId)})`, "Snapshot");
    }

    let coverage = areaSwathCoverage( oe, area);
    if (coverage === undefined) return dialogs.alert("overpass track not loaded yet", "Snapshot");
    if (coverage == 0) return dialogs.alert("capture area is outside of the overpass swath", "Snapshot");
    if (coverage < 1) {
        if (!await dialogs.confirm("capture area is only partially within the overpass swath. Capture anyway?", "Snapshot")) return;
    }

    let req = { overpass: oe.fname, bbox: [area.west, area.south, area.east, area.north], path, filename };
    w.setActionMsg( "capturing..");
    try {
        let entry = await postJson( "./orbital-snapshot", req);
        snapshotTree.updateEntry( entry); // don't wait for the broadcast
        snapshotTree.selectFile(entry.file);
        w.close();
    } catch (e) {
        dialogs.alert( `snapshot failed: ${e.message}`, "Snapshot");
    } finally {
        w.clearActionMsg();
    }
}

async function postJson (url, data) {
    let response = await fetch( url, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(data) });
    if (!response.ok) throw new Error( `${response.status} ${await response.text()}`);
    return await response.json();
}

//--- snapshot windows

// an AnnotationImageWindow for snapshots with a (toggled) overlay of the overpass hotspot footprints. `wopts` are the
// window options of the SnapshotTree (rects, attributes, saveAction, closeAction, x, y)
class SnapshotImageWindow extends wnd.AnnotationImageWindow {
    constructor (entry, wopts) {
        let sc = snapshotConf();
        super( snapshotTitle( entry), null, () => { wopts.closeAction(); trackSnapshotPosition( entry, undefined); },
            snapshotUrl( entry), "",
            {
                trackAction: (pos) => trackSnapshotPosition( entry, pos),
                trackLabel: "show ground position",
                rects: wopts.rects,
                attributes: wopts.attributes,
                attributesPlaceholder: snapshotAttributesTemplate,
                attributesHeight: sc.attributesHeight,
                saveAction: wopts.saveAction,
                imageEnhancements: wopts.imageEnhancements,
                imageEnhanceAction: wopts.imageEnhanceAction,
                cutAction: wopts.cutAction,
                nextCutSuffix: wopts.nextCutSuffix,
            },
            sc.imageWidth || 800, sc.imageHeight || 700, wopts.x, wopts.y, 0, sc.maxScale || 4.0
        );

        // the hotspot overlay goes below the label rectangles (so that it does not interfere with labeling)
        this.hsOverlay = createHotspotOverlay( entry);
        this.cc.insertBefore( this.hsOverlay, this.overlay);
        this.showHotspots( ui.isCheckBoxSelected( "orbital.snapshot.draw_hs"));
    }

    imageRedrawn () {
        super.imageRedrawn();
        if (this.hsOverlay) {
            let r = this.canvasRect();
            Object.assign( this.hsOverlay.style, { left: `${r.left}px`, top: `${r.top}px`, width: `${r.width}px`, height: `${r.height}px` });
        }
    }

    showHotspots (cond) {
        this.hsOverlay.style.display = cond ? "block" : "none";
    }
}

const SVG_NS = "http://www.w3.org/2000/svg";

// an SVG element with the hotspot footprints in relative image coordinates (scaled with the image)
function createHotspotOverlay (entry) {
    let colors = snapshotConf().hotspotColors || ["#00ffff", "#ffa000", "#ffff00"];
    let svg = document.createElementNS( SVG_NS, "svg");
    svg.setAttribute( "viewBox", "0 0 1 1");
    svg.setAttribute( "preserveAspectRatio", "none");
    Object.assign( svg.style, { position: "absolute", pointerEvents: "none", left: "0px", top: "0px", width: "0px", height: "0px", overflow: "visible" });

    for (const h of (entry.hotspots || [])) {
        if (h.footprint && h.footprint.length > 2) {
            let poly = document.createElementNS( SVG_NS, "polygon");
            poly.setAttribute( "points", h.footprint.map( p => `${p[0]},${p[1]}`).join(" "));
            poly.setAttribute( "fill", "none");
            poly.setAttribute( "stroke", colors[h.conf] || colors[colors.length-1]);
            poly.setAttribute( "stroke-width", "1");
            poly.setAttribute( "vector-effect", "non-scaling-stroke");
            svg.appendChild( poly);
        }
    }
    return svg;
}

function snapshotUrl (entry) { return "./" + entry.url; }

function snapshotTitle (entry) {
    return `${snapshotName( entry)} (${entry.satName} ${util.toLocalMDHMString( entry.overpassEnd)})`;
}

function toggleDrawSnapshotHotspots (event) {
    let cond = ui.isCheckBoxSelected( "orbital.snapshot.draw_hs");
    snapshotTree.openWindows().forEach( w => w.showHotspots( cond));
}

// show the ground position of a tracked snapshot image point (pos.x,y are in [-1,1] relative to the image center, y up).
// Positions are bilinearly interpolated between the geographic image corners, which is accurate to a fraction of a
// pixel for the max snapshot size
function trackSnapshotPosition (entry, pos) {
    if (!pos || !entry.corners) {
        if (snapshotPosAsset) {
            snapshotPosAsset.show = false;
            odinCesium.requestRender();
        }
        return;
    }

    let u = (pos.x + 1) / 2;
    let v = (1 - pos.y) / 2;
    let [tl, tr, br, bl] = entry.corners;
    let lon = (1-u)*(1-v)*tl[0] + u*(1-v)*tr[0] + u*v*br[0] + (1-u)*v*bl[0];
    let lat = (1-u)*(1-v)*tl[1] + u*(1-v)*tr[1] + u*v*br[1] + (1-u)*v*bl[1];

    if (!snapshotPosAsset) {
        let clr = snapshotConf().positionColor || Cesium.Color.ORANGERED;
        snapshotPosAsset = new Cesium.Entity({
            point: { pixelSize: 8, color: clr, outlineColor: Cesium.Color.BLACK, outlineWidth: 1, heightReference: Cesium.HeightReference.CLAMP_TO_GROUND,
                     disableDepthTestDistance: Number.POSITIVE_INFINITY },
            label: { font: config.font, fillColor: clr, showBackground: true, backgroundColor: Cesium.Color.BLACK.withAlpha(0.5),
                     horizontalOrigin: Cesium.HorizontalOrigin.LEFT, pixelOffset: new Cesium.Cartesian2( 10, 0),
                     heightReference: Cesium.HeightReference.CLAMP_TO_GROUND, disableDepthTestDistance: Number.POSITIVE_INFINITY },
            selectable: false
        });
        dataSource.entities.add( snapshotPosAsset);
    }
    snapshotPosAsset.position = Cesium.Cartesian3.fromDegrees( lon, lat);
    snapshotPosAsset.label.text = `${util.formatFloat(lat,5)}, ${util.formatFloat(lon,5)}`;
    snapshotPosAsset.show = true;
    odinCesium.requestRender();
}

/* #endregion snapshots */
