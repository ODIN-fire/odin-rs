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
import { config } from "./odin_goesr_config.js";

import * as main from "../odin_server/main.js";
import * as util from "../odin_server/ui_util.js";
import * as ui from "../odin_server/ui.js";
import * as ws from "../odin_server/ws.js";
import * as odinCesium from "../odin_cesium/odin_cesium.js";

const MOD_PATH = "odin_goesr::goesr_service::GoesrService";

ws.addWsHandler(MOD_PATH, handleWsMessages);

const maskDesc = new Map();
maskDesc
    .set(10, "good_fire_pixel")
    .set(11, "saturated_fire_pixel")
    .set(12, "cloud_contaminated_fire_pixel")
    .set(13, "high_probability_fire_pixel")
    .set(14, "medium_probability_fire_pixel")
    .set(15, "low_probability_fire_pixel")
    .set(30, "temporally_filtered_good_fire_pixel")
    .set(31, "temporally_filtered_saturated_fire_pixel")
    .set(32, "temporally_filtered_cloud_contaminated_fire_pixel")
    .set(33, "temporally_filtered_high_probability_fire_pixel")
    .set(34, "temporally_filtered_medium_probability_fire_pixel")
    .set(35, "temporally_filtered_low_probability_fire_pixel");

function isGoodPixel(mask) {
    return mask == 10 || mask == 30;
}
function isSaturatedPixel(mask) {
    return mask == 11 || mask == 31;
}
function isCloudPixel(mask) {
    return mask == 12 || mask == 32;
}
function isHighPixel(mask) {
    return mask == 13 || mask == 33;
}
function isProbablePixel(mask) {
    return mask == 13 || mask == 14 || mask == 33 || mask == 34;
}

var satellites = [];
var satNames = new Map();

var dataSets = []; // complete list in ascending time (latest entries are appended)
var displayDataSets = []; // in reverse, latest on top
var selectedDataSet = undefined;
var selectedPeerDataSet = undefined;
var selectedHotspot = undefined;

// restorable selections
var lastSelDs = undefined;
var lastSelHs = undefined;
var lastSelPeerDs = undefined;

var pixelLevel = "all"; // high, probable, all
var latestOnly = true; // do we just show pixels reported in the last batch
var followLatest = config.followLatest;
var lockStep = config.lockStep;

var refDate = Number.MAX_INTEGER;

//--- display params we can change
var pointSize = config.pointSize;
var maxMissingMin = config.maxMissingMin;

//--- GeoColor time steps (rendered by the server as WMS layers, see odin_goesr::geo_clr)
var geoclrEntries = [];       // { product, date, layer } newest first
var geoclrShown = undefined;  // displayed entry
var geoclrLayer = undefined;  // Cesium.ImageryLayer of the displayed entry
var geoclrFollowLatest = config.geoclr.followLatest;
var geoclrOpacity = config.geoclr.opacity;
var isGoesrVisible = config.layer.show; // layer panel visibility (hotspots and GeoColor)
var geoclrView = undefined;
var geoclrText = undefined;
var isUpdatingGeoClr = false; // ignore selection changes while we replace list items

//--- GLM lightning (FED frames and flash batches published by the server as files, see odin_goesr::glm)
var glmSats = [];             // { satId, name, showFed, showFlashes, frames[], batches[], shownFrame, fedLayer, points, flashes[], loaded:Set }
var glmFrameView = undefined;
var glmSatView = undefined;
var glmText = undefined;
var glmFollowLatest = config.glm.followLatest;
var glmFedOpacity = config.glm.fedOpacity;
var glmFlashFadeMin = config.glm.flashFadeMin;
var isUpdatingGlm = false;
var glmFedLuts = { // per pixel value encoding of FED frames (see odin_goesr::glm)
    linear: buildFedLut( config.glm.fedColors, v => v),
    sqrt16: buildFedLut( config.glm.fedColors, v => (v/16) * (v/16)),
};

createIcon();
createWindow();
var dataSetView = initDataSetView();
var hotspotView = initHotspotView();
var historyView = initHistoryView();
var maskText = ui.getVarText("goesr.mask");
initGeoClrView();
initGlmViews();
setInterval( updateGlmFlashes, (config.glm.flashRefreshSec || 10) * 1000);

ui.setCheckBox("goesr.followLatest", followLatest);
ui.setCheckBox("goesr.lockStep", lockStep);
ui.selectRadio("goesr.level.all");
initSliders();

odinCesium.setEntitySelectionHandler(goesrSelection);
odinCesium.initLayerPanel("goesr", config, showGoesr);
console.log("odin_goesr initialized");

function createIcon() {
    return ui.Icon(
        "./asset/odin_goesr/geo-sat-icon.svg",
        (e) => ui.toggleWindow(e, "goesr"),
        "GOES-R satellites",
    );
}

function createWindow() {
    return ui.Window(
        "GOES-R Satellites",
        "goesr",
        "./asset/odin_goesr/geo-sat-icon.svg",
    )(
        ui.LayerPanel("goesr"),
        // one panel per product category (GeoColor imagery, hotspots, ..)
        ui.Panel("geocolor", true)(
            ui.RowContainer()(
                (geoclrText = ui.VarText(null, "goesr.geoclr.date", "10rem")),
                ui.HorizontalSpacer(1),
                ui.CheckBox("follow latest", toggleFollowLatestGeoClr, "goesr.geoclr.followLatest", geoclrFollowLatest),
            ),
            (geoclrView = ui.List("goesr.geoclr.entries", 5, selectGeoClrEntry)),
            ui.ListControls("goesr.geoclr.entries", null, null, null, null, clearGeoClrEntry),
        ),
        ui.Panel("lightning", false)(
            (glmSatView = ui.List("goesr.glm.sats", 3)),
            ui.RowContainer()(
                (glmText = ui.VarText(null, "goesr.glm.date", "10rem")),
                ui.HorizontalSpacer(1),
                ui.CheckBox("follow latest", toggleFollowLatestGlm, "goesr.glm.followLatest", glmFollowLatest),
            ),
            (glmFrameView = ui.List("goesr.glm.frames", 5, selectGlmFrame)),
            ui.ListControls("goesr.glm.frames", null, null, null, null, clearGlmFrame),
        ),
        ui.Panel("hotspots", true)(
            ui.RowContainer()(
                ui.CheckBox("lock step", toggleGoesrLockStep, "goesr.lockStep"),
                ui.CheckBox("follow latest", toggleFollowLatestGoesr, "goesr.followLatest"),
                ui.HorizontalSpacer(2),
                ui.CheckBox("G18", toggleShowGoesrSatellite, "goesr.G18"),
                ui.CheckBox("G19", toggleShowGoesrSatellite, "goesr.G19"),
            ),
            ui.List("goesr.dataSets", 6, selectGoesrDataSet),
            ui.ListControls("goesr.dataSets"),
            ui.List("goesr.hotspots", 8, selectGoesrHotspot, null, null, zoomToGoesrHotspot),
            ui.RowContainer()(
                ui.Radio("high", setGoesrPixelLevel, "goesr.level.high"),
                ui.Radio("probable", setGoesrPixelLevel, "goesr.level.probable"),
                ui.Radio("all", setGoesrPixelLevel, "goesr.level.all"),
            ),
            ui.List("goesr.history", 8, selectGoesrHistory),
            ui.VarText(null, "goesr.mask", 0, 0, { isFixed: true }),
        ),
        ui.Panel("display parameters", false)(
            ui.Slider("geocolor opacity", "goesr.geoclr.opacity", geoClrOpacityChanged, { min: 0, max: 1.0, step: 0.05, fmt: util.f_2, value: geoclrOpacity }),
            ui.Slider("lightning FED opacity", "goesr.glm.opacity", glmFedOpacityChanged, { min: 0, max: 1.0, step: 0.05, fmt: util.f_2, value: glmFedOpacity }),
            ui.Slider("lightning flash fade [min]", "goesr.glm.fade", glmFlashFadeChanged, { min: 1, max: 30, step: 1, fmt: util.f_0, value: glmFlashFadeMin }),
            ui.Slider("hotspot max missing [min]", "goesr.maxMissing", setGoesrMaxMissing),
            ui.Slider("hotspot size [pix]", "goesr.pointSize", setGoesrPointSize),
        ),
    );
}

function initDataSetView() {
    let view = ui.getList("goesr.dataSets");
    if (view) {
        ui.setListItemDisplayColumns(
            view,
            ["fit", "header"],
            [
                {
                    name: "sat",
                    tip: "name of satellite",
                    width: "3rem",
                    attrs: [],
                    map: (e) => e.sat.name,
                },
                {
                    name: "good",
                    tip: "number of good pixels",
                    width: "3rem",
                    attrs: ["fixed", "alignRight"],
                    map: (e) => e.nGood,
                },
                {
                    name: "high",
                    tip: "number of high probability fire pixels",
                    width: "3rem",
                    attrs: ["fixed", "alignRight"],
                    map: (e) => e.nHigh,
                },
                {
                    name: "med",
                    tip: "number of medium probability fire pixels",
                    width: "3rem",
                    attrs: ["fixed", "alignRight"],
                    map: (e) => e.nMedium,
                },
                {
                    name: "low",
                    tip: "number of low probability fire pixels",
                    width: "3rem",
                    attrs: ["fixed", "alignRight"],
                    map: (e) => e.nLow,
                },
                {
                    name: "date",
                    tip: "last report",
                    width: "8rem",
                    attrs: ["fixed", "alignRight"],
                    map: (e) => util.toLocalMDHMString(e.date),
                },
            ],
        );
    }
    return view;
}

function initHotspotView() {
    let view = ui.getList("goesr.hotspots");
    if (view) {
        ui.setListItemDisplayColumns(
            view,
            ["fit", "header"],
            [
                {
                    name: "class",
                    tip: "classification of fire pixel",
                    width: "3rem",
                    attrs: ["fixed", "alignRight"],
                    map: (e) => hotspotClass(e),
                },
                ui.listItemSpacerColumn(),
                {
                    name: "sat",
                    tip: "name of satellite",
                    width: "4rem",
                    attrs: [],
                    map: (e) => satNames[e.satId],
                },
                {
                    name: "lat",
                    width: "6rem",
                    attrs: ["fixed", "alignRight"],
                    map: (e) => util.f_4.format(e.position.lat),
                },
                {
                    name: "lon",
                    width: "6.5rem",
                    attrs: ["fixed", "alignRight"],
                    map: (e) => util.f_4.format(e.position.lon),
                },
            ],
        );
    }
    return view;
}

function initSliders() {
    let e = ui.getSlider("goesr.maxMissing");
    ui.setSliderRange(e, 0, 120, 10, util.f_0);
    ui.setSliderValue(e, maxMissingMin);

    e = ui.getSlider("goesr.pointSize");
    ui.setSliderRange(e, 0, 8, 1, util.f_0);
    ui.setSliderValue(e, pointSize);
}

function getSatelliteWithName(satName) {
    return satellites.find((sat) => sat.name == satName);
}

function getSatelliteWithId(satId) {
    return satellites.find((sat) => sat.satId == satId);
}

function getSatelliteIndex(satId) {
    for (let i = 0; i < satellites.length; i++) {
        if (satellites[i].satId == satId) return i;
    }
    return -1;
}

function hotspotClass(hs) {
    let missingMin = getMissingMin(hs);
    if (missingMin) {
        return `-${missingMin}m`;
    } else {
        switch (hs.probability) {
            case "high":
                return ui.createImage("goesr-asset/fire");
            case "medium":
                return "med";
            case "low":
                return "low";
            default:
                return "";
        }
    }
}

function initHistoryView() {
    let view = ui.getList("goesr.history");
    if (view) {
        ui.setListItemDisplayColumns(
            view,
            ["fit", "header"],
            [
                {
                    name: "dqf",
                    tip: "pixel quality flag []",
                    width: "2rem",
                    attrs: ["fixed", "alignRight"],
                    map: (e) => e.dqf,
                },
                {
                    name: "mask",
                    tip: "fire pixel classification code",
                    width: "3rem",
                    attrs: ["fixed", "alignRight"],
                    map: (e) => e.mask,
                },
                {
                    name: "bright",
                    tip: "pixel brightness [K]",
                    width: "4rem",
                    attrs: ["fixed", "alignRight"],
                    map: (e) => (isNaN(e.temp) ? "-" : Math.round(e.temp)),
                },
                {
                    name: "frp",
                    tip: "fire radiative power [MW]",
                    width: "4rem",
                    attrs: ["fixed", "alignRight"],
                    map: (e) => (isNaN(e.frp) ? "-" : Math.round(e.frp)),
                },
                {
                    name: "area",
                    tip: "surface area [ac]",
                    width: "4rem",
                    attrs: ["fixed", "alignRight"],
                    map: (e) =>
                        isNaN(e.area)
                            ? "-"
                            : Math.round(util.squareMetersToAcres(e.area)),
                },
                {
                    name: "time",
                    width: "5rem",
                    attrs: ["fixed", "alignRight"],
                    map: (e) => util.toLocalHMTimeString(e.date),
                },
            ],
        );
    }
    return view;
}

function selectGoesrDataSet(event) {
    let ds = event.detail.curSelection;
    if (ds) {
        selectedDataSet = ds;
        if (lockStep) selectedPeerDataSet = getPeerDataSet(selectedDataSet);
        refDate = ds.date;

        // if this is an interactive event and we selected something other than the first set then clear followLatest
        if (event.detail.src && ds != displayDataSets[0]) {
            followLatest = false;
            ui.setCheckBox("goesr.followLatest", false);
        }
    } else {
        selectedDataSet = undefined;
        selectedPeerDataSet = undefined;
        refDate = 0;
    }

    updateHotspots();
}

function getPeerDataSet(ds) {
    if (hasShowingPeer(ds.sat)) {
        let idx = dataSets.indexOf(ds);
        let ds1 = getPreceedingPeer(ds.satId, idx);
        let ds2 = getFollowingPeer(ds.satId, idx);

        if (ds1 && selectedDataSet.date - ds1.date < 180000) return ds1;
        else if (ds2 && ds2.date - selectedDataSet.date < 180000) return ds2;
        else return undefined;
    } else {
        return undefined;
    }
}

function hasShowingPeer(sat) {
    return satellites.find((s) => s.satId != sat.satId && s.show);
}

function getPreceedingPeer(satId, idx) {
    for (var i = idx - 1; i >= 0; i--) {
        if (dataSets[i].satId != satId) return dataSets[i];
    }
}

function getFollowingPeer(satId, idx) {
    for (var i = idx + 1; i < dataSets.length; i++) {
        if (dataSets[i].satId != satId) return dataSets[i];
    }
}

function updateHotspots() {
    if (selectedDataSet) {
        let hotspots = getHotspots();
        setEntities(hotspots);
        ui.setListItems(hotspotView, hotspots);
    } else {
        clearEntities();
        ui.clearList(hotspotView);
    }
    odinCesium.requestRender();
}

function getHotspots() {
    let list = selectedDataSet.hotspots;
    if (selectedPeerDataSet) list = list.concat(selectedPeerDataSet.hotspots);
    list = list.filter((hs) => filterPixel(hs));
    list = list.sort((a, b) => b.center - a.center); // spatial clustering (roughly east to west)
    return list;
}

// approximation of a cluster function
function sortHotspots(a, b) {
    let x = a.lat + a.lon;
    let y = b.lat + b.lon;
    return x < y ? -1 : 1;
}

function setEntities(hotspots) {
    //satellites.forEach( sat=> sat.dataSource.entities.removeAll());
    let now = Date.now();

    hotspots.forEach((hs) => {
        let satIdx = getSatelliteIndex(hs.satId);
        let dataSource = satellites[satIdx].dataSource;

        let e = dataSource.entities.getById(hs.center);
        if (e) {
            updateHotspotEntity(e, hs);
            e._timeStamp = now;
        } else {
            let e = createHotspotEntity(hs);
            e._timeStamp = now;
            dataSource.entities.add(e);
        }
    });

    // clean up obsolete entities
    satellites.forEach((sat) => {
        let ec = sat.dataSource.entities;
        util.filterIterator(ec.values, (e) => e._timeStamp != now).forEach(
            (e) => {
                if (e._hotspot) e._hotspot.entity = undefined; // remove backlink
                ec.remove(e);
            },
        );
    });

    odinCesium.requestRender();
}

function clearEntities() {
    satellites.forEach((sat) => {
        sat.dataSource.entities.values.forEach(
            (e) => (e._hotspot.entity = undefined),
        ); // remove backlinks
        sat.dataSource.entities.removeAll();
    });
}

// we only call this on same location entities, no need to update pos or polygon vertices
function updateHotspotEntity(e, hs) {
    let clr = color(hs);

    let point = e.point;
    point.pixelSize = pointSize;
    point.color = clr;
    point.outlineColor = outlineColor(hs);
    point.outlineWidth = outlineWidth(hs);

    let polygon = e.polygon;
    polygon.material = polygonMaterial(hs);
    polygon.outlineColor = clr;
    polygon.outlineWidth = outlineWidth(hs);

    e._hotspot = hs;
    hs.entity = e;
}

function createHotspotEntity(hs) {
    let clr = color(hs);

    let e = new Cesium.Entity({
        position: Cesium.Cartesian3.fromDegrees(
            hs.position.lon,
            hs.position.lat,
            hs.position.alt,
        ),
        point: {
            pixelSize: pointSize,
            color: clr,
            outlineColor: outlineColor(hs),
            outlineWidth: outlineWidth(hs),
            distanceDisplayCondition: config.pointDC,
            //disableDepthTestDistance: Number.NEGATIVE_INFINITY,
        },
        polygon: {
            hierarchy: polygon(hs),
            fill: true,
            material: polygonMaterial(hs),
            outline: false,
            outlineColor: clr,
            outlineWidth: outlineWidth(hs),
            distanceDisplayCondition: config.boundsDC,
            heightReference: Cesium.HeightReference.CLAMP_TO_GROUND,
            //heightReference: Cesium.HeightReference.RELATIVE_TO_GROUND,
            //zIndex: 1
        },
    });

    e._hotspot = hs;
    hs.entity = e; // watch out - backlink that could cause memory leak
    return e;
}

function color(hs) {
    let mask = hs.mask;
    if (isGoodPixel(mask) || isCloudPixel(mask) || isSaturatedPixel(mask))
        return config.goodColor;
    else if (isProbablePixel(mask)) return config.probableColor;
    else if (isSaturatedPixel(mask)) return config.saturatedColor;
    else if (isCloudPixel(mask)) return config.cloudColor;
    else return config.otherColor;
}

function polygonMaterial(hs) {
    // those should be translucent
    let mask = hs.mask;
    if (isGoodPixel(mask)) return config.goodFillColor;
    else if (isProbablePixel(mask)) return config.probableFillColor;
    else return config.otherFillColor;
}

function outlineColor(hs) {
    let mask = hs.mask;
    if (getMissingMin(hs)) {
        return config.missingColor;
    } else {
        if (isGoodPixel(mask)) return config.goodOutlineColor;
        else if (isCloudPixel(mask)) return config.cloudColor;
        else if (isSaturatedPixel(mask)) return config.saturatedColor;
        else if (isProbablePixel(mask)) return config.probableOutlineColor;
        else return config.otherColor;
    }
}

function getMissingMin(hs) {
    let diffMin = Math.round((refDate - hs.date) / 60000); // diff in minutes since last update
    return diffMin < 5 ? 0 : Math.round(diffMin / 5) * 5; // report in 5min steps (update interval)
}

function outlineWidth(hs) {
    if (isGoodPixel(hs.mask))
        return config.strongOutlineWidth; // make this more prominent
    else return config.outlineWidth;
}

function polygon(hs) {
    let bounds = hs.bounds;

    return Cesium.Cartesian3.fromDegreesArray([
        bounds.ne.lon,
        bounds.ne.lat,
        bounds.se.lon,
        bounds.se.lat,
        bounds.sw.lon,
        bounds.sw.lat,
        bounds.nw.lon,
        bounds.nw.lat,
    ]);
}

function getHotspotHistory(hs) {
    let center = hs.center;
    let hist = [];
    dataSets.forEach((ds) => {
        if (ds.sat.satId == hs.satId && ds.date <= hs.date) {
            ds.hotspots.forEach((h) => {
                if (h.center == center) hist.push(h);
            });
        }
    });
    return hist;
}

function toggleGoesrLatestOnly(event) {
    let cb = ui.getCheckBox(event.target);
    if (cb) {
        latestOnly = ui.isCheckBoxSelected(cb);
        updateHotspots();
    }
}

function goesrSelection() {
    let sel = odinCesium.getSelectedEntity();
    if (sel && sel._hotspot) {
        let hs = sel._hotspot;
        if (selectedHotspot != hs) {
            ui.setSelectedListItem(hotspotView, hs);
        }
    }
}

//--- data messages

function handleWsMessages(msgType, msg) {
    switch (msgType) {
        case "satellites":
            handleGoesrSatellites(msg);
            break;
        case "hotspots":
            handleGoesrDataSet(msg);
            break;
        case "geoclrSnapshot":
            handleGeoClrSnapshot(msg);
            break;
        case "geoclrUpdate":
            handleGeoClrUpdate(msg);
            break;
        case "glmSnapshot":
            handleGlmSnapshot(msg);
            break;
        case "glmFedFrame":
            handleGlmFedFrame(msg);
            break;
        case "glmFlashBatch":
            handleGlmFlashBatch(msg);
            break;
    }
}

function handleGoesrSatellites(sats) {
    satellites = sats;
    var idx = 0;
    sats.forEach((sat) => {
        ui.setCheckBox("goesr." + sat.name, sat.show);
        satNames[sat.satId] = sat.name;
        sat.satIdx = idx++;
        sat.dataSource = odinCesium.createDataSource("goesr-" + sat.name, config.layer.show);
        odinCesium.addDataSource(sat.dataSource);
    });
}

function handleGoesrDataSet(hotspots) {
    hotspots.sat = getSatelliteWithId(hotspots.satId);
    if (hotspots.sat) {
        util.sortIn(dataSets, hotspots, (a, b) => a.date >= b.date); // sort in order of arrival

        saveSelections();
        updateDataSets();

        let now = ui.getClockEpochMillis("time.utc"); // we don't want to do this during init of history

        if (followLatest && Math.abs(now - hotspots.date) < 300000) {
            // auto follow if within 5min (filter initial sets)
            ui.selectFirstListItem(dataSetView);
        } else {
            restoreSelections();
        }
    }
}

function saveSelections() {
    lastSelDs = selectedDataSet;
    lastSelPeerDs = selectedPeerDataSet;
    lastSelHs = selectedHotspot;
}

function restoreSelections() {
    if (lastSelDs) ui.setSelectedListItem(dataSetView, lastSelDs);
    if (lastSelHs) ui.selSelectedListItem(hotspotView, lastSelHs);
}

function withRestoredSelections(cond, f) {
    if (cond) saveSelections();
    f();
    if (cond) restoreSelections();
}

function updateDataSets() {
    displayDataSets = dataSets.filter((ds) => ds.sat.show).reverse(); // we should really use a list here
    ui.setListItems(dataSetView, displayDataSets);
}

function filterPixel(hs) {
    return (
        pixelLevel == "all" ||
        (pixelLevel == "high" && isHighPixel(hs.mask)) ||
        (pixelLevel == "probable" && isProbablePixel(hs.mask))
    );
}

function toggleShowGoesrSatellite(event) {
    let cb = ui.getCheckBox(event.target);
    if (cb) {
        let satName = ui.getCheckBoxLabel(cb);
        let se = getSatelliteWithName(satName);
        if (se) {
            se.show = !se.show;
            let restoreSel =
                selectedDataSet && selectedDataSet.satId != se.satId;
            if (restoreSel) saveSelections();

            updateDataSets();
            if (restoreSel && lastSelDs)
                ui.setSelectedListItem(dataSetView, lastSelDs);

            updateHotspots();
        }
    }
}

function showGoesr(cond) { // layer panel visibility
    isGoesrVisible = cond;
    // we don't want to change the hotspotEntry show, just make the assets disappear
    satellites.forEach((sat) => {
        sat.dataSource.show = cond;
    });
    if (geoclrLayer) geoclrLayer.show = cond; // the shown GeoColor time step stays selected
    glmSats.forEach( s => {
        if (s.fedLayer) s.fedLayer.show = cond;
        if (s.points) s.points.show = cond;
    });
    odinCesium.requestRender();
}

function setGoesrPixelLevel(event) {
    pixelLevel = ui.getRadioLabel(event.target); // high, probable, all
    clearEntities();
    updateHotspots();
}

function selectGoesrHotspot(event) {
    let hs = event.detail.curSelection;
    if (hs) {
        ui.setListItems(historyView, getHotspotHistory(hs));
    } else {
        ui.clearList(historyView);
    }
    ui.setVarText(maskText, null);
}

function selectGoesrHistory(event) {
    let hs = event.detail.curSelection;
    ui.setVarText(maskText, hs ? getMaskDescription(hs.mask) : null);
}

function getMaskDescription(mask) {
    let desc = maskDesc.get(mask);
    return desc ? desc : "";
}

function zoomToGoesrHotspot(event) {
    let lv = ui.getList(event);
    if (lv) {
        let hs = ui.getSelectedListItem(lv);
        if (hs) {
            let pos = hs.position;
            odinCesium.zoomTo(
                Cesium.Cartesian3.fromDegrees(
                    pos.lon,
                    pos.lat,
                    config.zoomHeight,
                ),
            );
            if (hs.entity) odinCesium.setSelectedEntity(hs.entity);
        }
    }
}

function setGoesrMaxMissing(event) {}

function setGoesrPointSize(event) {
    pointSize = ui.getSliderValue(event.target);
    satellites.forEach((sat) => {
        if (sat.dataSource) {
            sat.dataSource.entities.values.forEach((e) => {
                if (e.point) e.point.pixelSize = pointSize;
            });
        }
    });
    odinCesium.requestRender();
}

function toggleFollowLatestGoesr(event) {
    followLatest = ui.isCheckBoxSelected(event.target);
    if (followLatest && ui.getSelectedListItemIndex(dataSetView) != 0) {
        ui.selectFirstListItem(dataSetView);
    }
}

function toggleGoesrLockStep(event) {
    lockStep = ui.isCheckBoxSelected(event.target);
    updateHotspots();
}

/* #region GeoColor ************************************************************************************************/

// at most one time step is displayed. It is set with the "show" checkbox of an entry, by selecting an entry (incl.
// list controls) or by "follow latest" (which displays the newest one and follows new time steps). Showing or
// selecting anything but the newest time step resets "follow latest"

function initGeoClrView() {
    ui.setListItemDisplayColumns( geoclrView, ["fit", "header"], [
        { name: "show", tip: "show time step (resets 'follow latest' for older ones)", width: "2.5rem", attrs: [], map: e => ui.createCheckBox( e === geoclrShown, toggleShowGeoClrEntry) },
        { name: "product", tip: "satellite or mosaic", width: "5rem", attrs: [], map: e => e.product },
        { name: "scan time", width: "9rem", attrs: ["fixed", "alignRight"], map: e => util.toLocalMDHMSString( e.date) },
        ui.listItemSpacerColumn(0.5),
        { name: "age", tip: "age [min]", width: "3rem", attrs: ["fixed", "alignRight"], map: e => geoClrAge( e) },
    ]);
}

function geoClrAge (e) {
    let now = ui.getClockEpochMillis("time.utc");
    return now ? Math.round( (now - e.date) / 60000).toString() : "-";
}

// { entries: [{product,date,layer},..] } (newest first), sent for each (re-)connect
function handleGeoClrSnapshot (msg) {
    let shownLayer = geoclrShown ? geoclrShown.layer : undefined;
    geoclrEntries = msg.entries;
    setGeoClrItems();

    if (geoclrFollowLatest) showLatestGeoClr();
    else showGeoClrEntry( geoclrEntries.find( e => e.layer === shownLayer));
}

// { added: {product,date,layer}, removed: [layer,..] }
function handleGeoClrUpdate (msg) {
    geoclrEntries = geoclrEntries.filter( e => !msg.removed.includes( e.layer) && e.layer !== msg.added.layer);
    geoclrEntries.push( msg.added);
    geoclrEntries.sort( (a,b) => (b.date - a.date) || a.product.localeCompare( b.product));
    setGeoClrItems();

    if (geoclrFollowLatest) {
        showLatestGeoClr();
    } else if (geoclrShown) { // keep the displayed time step unless it was dropped (entry objects might be replaced)
        showGeoClrEntry( geoclrEntries.find( e => e.layer === geoclrShown.layer));
    }
}

// replace list items, preserving the selection (without triggering a display change)
function setGeoClrItems() {
    let sel = ui.getSelectedListItem( geoclrView);
    isUpdatingGeoClr = true;
    ui.setListItems( geoclrView, geoclrEntries);
    let e = sel ? geoclrEntries.find( e => e.layer === sel.layer) : undefined;
    if (e) ui.setSelectedListItem( geoclrView, e);
    isUpdatingGeoClr = false;
}

function showLatestGeoClr() {
    let e = geoclrEntries[0];
    isUpdatingGeoClr = true;
    if (e) ui.setSelectedListItem( geoclrView, e); else ui.clearSelectedListItem( geoclrView);
    isUpdatingGeoClr = false;
    showGeoClrEntry( e);
}

function setFollowLatestGeoClr (cond) {
    geoclrFollowLatest = cond;
    ui.setCheckBox( "goesr.geoclr.followLatest", cond);
}

// row selection and list controls: display the selected time step
function selectGeoClrEntry (event) {
    if (isUpdatingGeoClr) return;
    // ui.js also reports unchanged selections (e.g. when clicking the show checkbox of the selected row) - those must
    // not override the checkbox action
    if (event.detail && event.detail.curSelection === event.detail.prevSelection) return;
    let e = ui.getSelectedListItem( geoclrView);
    if (e) {
        if (e !== geoclrEntries[0]) setFollowLatestGeoClr( false);
        showGeoClrEntry( e);
    }
}

// list controls clear button: hide the displayed time step
function clearGeoClrEntry() {
    ui.clearSelectedListItem( geoclrView);
    setFollowLatestGeoClr( false);
    showGeoClrEntry( undefined);
}

function toggleShowGeoClrEntry (event) {
    let cb = ui.getCheckBox( event.target);
    let e = cb ? ui.getListItemOfElement( cb) : undefined;
    if (!e) return;
    if (ui.isCheckBoxSelected( cb)) {
        if (e !== geoclrEntries[0]) setFollowLatestGeoClr( false);
        showGeoClrEntry( e);
    } else {
        setFollowLatestGeoClr( false); // otherwise the next update would show it again
        showGeoClrEntry( undefined);
    }
}

// replace the displayed GeoColor layer. The old layer is only removed once the globe has loaded the tiles of the new
// one (no flicker)
function showGeoClrEntry (e) {
    if (e !== geoclrShown) {
        let prev = geoclrLayer;
        geoclrShown = e;
        geoclrLayer = undefined;

        if (e) {
            // a WMS GetMap URL template for EPSG:4326 tiles of 256 declared pixels (which determines the tile level
            // Cesium selects) but images with `oversample` times the resolution (which Cesium uses as textures)
            let px = 256 * (config.geoclr.oversample || 1);
            let provider = new Cesium.UrlTemplateImageryProvider({
                url: `${config.geoclr.wmsUrl}?service=WMS&version=1.1.1&request=GetMap&layers=${e.layer}&styles=&srs=EPSG:4326` +
                     `&format=image/png&transparent=true&width=${px}&height=${px}` +
                     `&bbox={westDegrees},{southDegrees},{eastDegrees},{northDegrees}`,
                tilingScheme: new Cesium.GeographicTilingScheme(),
                tileWidth: 256,
                tileHeight: 256,
                maximumLevel: config.geoclr.maximumLevel,
            });
            let layer = new Cesium.ImageryLayer( provider);
            layer.alpha = geoclrOpacity;
            layer.show = isGoesrVisible;
            geoclrLayer = layer;

            // the registered imagery layers have to be set first (they replace all existing layers and determine
            // the base map position). The layer might have been replaced in the meantime
            odinCesium.imageryReadyPromise.then( () => {
                if (geoclrLayer === layer) {
                    odinCesium.addImageryLayerAboveBase( layer); // replaces the base map but doesn't cover overlays and data layers
                    odinCesium.requestRender();
                }
            });
        }
        if (prev) {
            // keep showing the previous time step until the tiles of the new one are loaded (no flicker)
            if (geoclrLayer && isGoesrVisible) removeWhenLoaded( prev); else removeImageryLayer( prev);
        }
        odinCesium.requestRender();
    }

    ui.setVarText( geoclrText, e ? util.toLocalMDHMSString( e.date) + (geoclrFollowLatest ? " (latest)" : "") : "-");
    ui.updateListItems( geoclrView); // show checkboxes
}

function removeImageryLayer (layer) {
    if (odinCesium.viewer.imageryLayers.contains( layer)) odinCesium.viewer.imageryLayers.remove( layer, true);
    odinCesium.requestRender();
}

// remove an imagery layer once there are no more pending globe tile loads (or after a timeout)
function removeWhenLoaded (layer) {
    let globe = odinCesium.viewer.scene.globe;
    let remove = () => {
        globe.tileLoadProgressEvent.removeEventListener( onProgress);
        clearTimeout( timeout);
        removeImageryLayer( layer);
    };
    let onProgress = (n) => { if (n === 0) remove(); };
    let timeout = setTimeout( remove, 10000);
    globe.tileLoadProgressEvent.addEventListener( onProgress);
}

function toggleFollowLatestGeoClr (event) {
    geoclrFollowLatest = ui.isCheckBoxSelected( event.target);
    if (geoclrFollowLatest) showLatestGeoClr(); else showGeoClrEntry( geoclrShown);
}

function geoClrOpacityChanged (event) {
    geoclrOpacity = ui.getSliderValue( event.target);
    if (geoclrLayer) geoclrLayer.alpha = geoclrOpacity;
    odinCesium.requestRender();
}

/* #endregion GeoColor */

/* #region GLM lightning *******************************************************************************************/

// the server only broadcasts small notifications for new FED frames and flash batches. Their data files are only
// retrieved for satellites that have FED or flashes enabled in the lightning panel. At most one FED frame per
// satellite is displayed - either the newest one ("follow latest") or the frames closest to a selected frame time

function initGlmViews() {
    ui.setListItemDisplayColumns( glmSatView, ["fit", "header"], [
        { name: "sat", width: "3rem", attrs: [], map: s => s.name },
        { name: "FED", tip: "show flash extent density", width: "2.5rem", attrs: [], map: s => ui.createCheckBox( s.showFed, toggleGlmFed) },
        { name: "flash", tip: "show flashes", width: "2.5rem", attrs: [], map: s => ui.createCheckBox( s.showFlashes, toggleGlmFlashes) },
        ui.listItemSpacerColumn(0.5),
        { name: "FED time", tip: "time of displayed or (if none) latest FED frame", width: "8rem", attrs: ["fixed", "alignRight"], map: s => glmSatFedTime( s) },
        { name: "flashes", tip: "flashes within fade time (displayed or announced)", width: "4rem", attrs: ["fixed", "alignRight"], map: s => glmSatFlashCount( s) },
    ]);

    ui.setListItemDisplayColumns( glmFrameView, ["fit", "header"], [
        { name: "show", tip: "show frame (resets 'follow latest' for older ones)", width: "2.5rem", attrs: [], map: f => ui.createCheckBox( isShownGlmFrame( f), toggleShowGlmFrame) },
        { name: "sat", width: "3rem", attrs: [], map: f => f.sat },
        { name: "window end", width: "8rem", attrs: ["fixed", "alignRight"], map: f => util.toLocalMDHMString( f.date) },
        { name: "flashes", tip: "flashes in window", width: "4rem", attrs: ["fixed", "alignRight"], map: f => f.nFlashes },
        { name: "max", tip: "max flashes per cell in window", width: "3rem", attrs: ["fixed", "alignRight"], map: f => f.maxCount },
    ]);
}

function getGlmSat (satId, name) {
    let s = glmSats.find( s => s.satId === satId);
    if (!s && name) {
        s = {
            satId, name,
            showFed: config.glm.fedSats.includes( name),
            showFlashes: config.glm.flashSats.includes( name),
            frames: [],          // FED frame notifications, newest first
            batches: [],         // flash batch notifications, newest first
            shownFrame: undefined,
            fedLayer: undefined,
            points: undefined,   // Cesium.PointPrimitiveCollection
            flashes: [],         // { t, lat, lon, energy, area, dur, point }
            loaded: new Set(),   // flash batch files we already retrieved
        };
        glmSats.push( s);
        glmSats.sort( (a,b) => a.name.localeCompare( b.name));
    }
    return s;
}

// FED time column - the displayed frame or (if there is none) the latest available frame
function glmSatFedTime (s) {
    let f = s.shownFrame || s.frames[0];
    return f ? util.toLocalMDHMString( f.date) : "-";
}

// flashes column - the displayed flashes or (if not displayed) the flashes of the announced batches within fade time.
// This does not require to retrieve the batch files
function glmSatFlashCount (s) {
    if (s.showFlashes) return s.flashes.length;
    let tMin = glmNow() - glmFlashFadeMin * 60000;
    return s.batches.reduce( (acc, b) => (b.date >= tMin) ? acc + b.nFlashes : acc, 0);
}

function glmFileUrl (file) { return `${config.glm.url}/${file}`; }

// { satellites: [{satId,name}], fedFrames: [frame..], flashBatches: [batch..] } (oldest first), sent for each (re-)connect
function handleGlmSnapshot (msg) {
    msg.satellites.forEach( si => getGlmSat( si.satId, si.name));
    glmSats.forEach( s => { s.frames = []; s.batches = []; });
    msg.fedFrames.forEach( f => { let s = getGlmSat( f.satId, f.sat); if (s) s.frames.unshift( f); });
    msg.flashBatches.forEach( b => { let s = getGlmSat( b.satId, b.sat); if (s) s.batches.unshift( b); });

    ui.setListItems( glmSatView, glmSats);
    setGlmFrameItems();
    glmSats.forEach( s => {
        if (s.shownFrame && !s.frames.find( f => f.file === s.shownFrame.file)) showGlmFrame( s, undefined);
        if (s.showFlashes) loadGlmFlashBatches( s);
    });
    if (glmFollowLatest) showLatestGlmFrames();
}

// { added: frame, removed: [file..] }
function handleGlmFedFrame (msg) {
    let s = getGlmSat( msg.added.satId, msg.added.sat);
    if (!s) return;
    s.frames = s.frames.filter( f => !msg.removed.includes( f.file) && f.file !== msg.added.file);
    s.frames.unshift( msg.added);
    if (s.shownFrame && msg.removed.includes( s.shownFrame.file)) showGlmFrame( s, undefined);

    if (s.showFed) {
        setGlmFrameItems();
        if (glmFollowLatest) showLatestGlmFrames();
    }
    ui.updateListItems( glmSatView); // FED time is shown even if FED is not displayed
}

// { added: batch, removed: [file..] }
function handleGlmFlashBatch (msg) {
    let s = getGlmSat( msg.added.satId, msg.added.sat);
    if (!s) return;
    s.batches = s.batches.filter( b => !msg.removed.includes( b.file) && b.file !== msg.added.file);
    s.batches.unshift( msg.added);
    msg.removed.forEach( f => s.loaded.delete( f));
    if (s.showFlashes) loadGlmFlashBatches( s);
    else ui.updateListItems( glmSatView); // flash count is shown even if flashes are not displayed
}

//--- FED frames

// all frames of satellites with enabled FED, newest first
function setGlmFrameItems() {
    let frames = glmSats.filter( s => s.showFed).flatMap( s => s.frames);
    frames.sort( (a,b) => (b.date - a.date) || a.sat.localeCompare( b.sat));
    let sel = ui.getSelectedListItem( glmFrameView);
    isUpdatingGlm = true;
    ui.setListItems( glmFrameView, frames);
    let f = sel ? frames.find( f => f.file === sel.file) : undefined;
    if (f) ui.setSelectedListItem( glmFrameView, f);
    isUpdatingGlm = false;
}

function isShownGlmFrame (f) {
    let s = getGlmSat( f.satId);
    return s && s.shownFrame && s.shownFrame.file === f.file;
}

function showLatestGlmFrames() {
    glmSats.forEach( s => showGlmFrame( s, s.showFed ? s.frames[0] : undefined));
    updateGlmViews();
}

// show the frames of all enabled satellites that are closest to the given frame (lock step)
function showGlmFramesAt (frame) {
    glmSats.forEach( s => {
        if (s.showFed) {
            let best = undefined;
            s.frames.forEach( f => { if (!best || Math.abs( f.date - frame.date) < Math.abs( best.date - frame.date)) best = f; });
            showGlmFrame( s, best);
        }
    });
    updateGlmViews();
}

function updateGlmViews() {
    let shown = glmSats.map( s => s.shownFrame).filter( f => f);
    let date = shown.length ? Math.max( ...shown.map( f => f.date)) : undefined;
    ui.setVarText( glmText, date ? util.toLocalMDHMString( date) + (glmFollowLatest ? " (latest)" : "") : "-");
    ui.updateListItems( glmFrameView);
    ui.updateListItems( glmSatView);
}

function setFollowLatestGlm (cond) {
    glmFollowLatest = cond;
    ui.setCheckBox( "goesr.glm.followLatest", cond);
}

function toggleFollowLatestGlm (event) {
    glmFollowLatest = ui.isCheckBoxSelected( event.target);
    if (glmFollowLatest) showLatestGlmFrames(); else updateGlmViews();
}

function selectGlmFrame (event) {
    if (isUpdatingGlm) return;
    if (event.detail && event.detail.curSelection === event.detail.prevSelection) return;
    let f = ui.getSelectedListItem( glmFrameView);
    if (f) {
        let s = getGlmSat( f.satId);
        if (s && f !== s.frames[0]) setFollowLatestGlm( false);
        showGlmFramesAt( f);
    }
}

function clearGlmFrame() {
    ui.clearSelectedListItem( glmFrameView);
    setFollowLatestGlm( false);
    glmSats.forEach( s => showGlmFrame( s, undefined));
    updateGlmViews();
}

function toggleShowGlmFrame (event) {
    let cb = ui.getCheckBox( event.target);
    let f = cb ? ui.getListItemOfElement( cb) : undefined;
    let s = f ? getGlmSat( f.satId) : undefined;
    if (!s) return;
    if (ui.isCheckBoxSelected( cb)) {
        if (f !== s.frames[0]) setFollowLatestGlm( false);
        showGlmFrame( s, f);
    } else {
        setFollowLatestGlm( false);
        showGlmFrame( s, undefined);
    }
    updateGlmViews();
}

function toggleGlmFed (event) {
    let cb = ui.getCheckBox( event.target);
    let s = cb ? ui.getListItemOfElement( cb) : undefined;
    if (!s) return;
    s.showFed = ui.isCheckBoxSelected( cb);
    setGlmFrameItems();
    if (!s.showFed) showGlmFrame( s, undefined);
    else if (glmFollowLatest) showGlmFrame( s, s.frames[0]);
    else {
        let ref = glmSats.map( o => o.shownFrame).find( f => f);
        if (ref) showGlmFramesAt( ref); else showGlmFrame( s, s.frames[0]);
    }
    updateGlmViews();
}

// map 8bit encoded flash counts to RGBA
function buildFedLut (colors, decode) {
    let lut = new Uint8ClampedArray( 256 * 4); // 0 is transparent
    let cs = colors.map( ([v,c]) => [v, Cesium.Color.fromCssColorString( c)]).sort( (a,b) => a[0] - b[0]);
    for (let i = 1; i < 256; i++) {
        let c = undefined;
        let count = decode(i);
        cs.forEach( ([v,clr]) => { if (count >= v) c = clr; });
        if (c) {
            lut[i*4] = Math.round( c.red * 255);
            lut[i*4+1] = Math.round( c.green * 255);
            lut[i*4+2] = Math.round( c.blue * 255);
            lut[i*4+3] = Math.round( c.alpha * 255);
        }
    }
    return lut;
}

// max texture size we use for colorized FED images
function maxFedImageSize() {
    let max = config.glm.fedMaxImageSize || 4096;
    let gpuMax = Cesium.ContextLimits?.maximumTextureSize;
    return (gpuMax > 0) ? Math.min( max, gpuMax) : max;
}

// retrieve the greyscale PNG of a frame, crop it to the area with data, upsample the values with bilinear interpolation
// and colorize the result. Colorizing interpolated values gives smooth color boundaries without increasing the download
// size. The result (data URL and its rectangle) is cached in the frame for loops. Returns undefined if there is no data
async function getFedImageUrl (frame) {
    if (frame._dataUrl !== undefined) return frame._dataUrl;

    let img = new Image();
    img.src = glmFileUrl( frame.file);
    await img.decode();
    let [iw, ih] = [img.width, img.height];

    // find the bounds of non-zero cells
    let srcCanvas = document.createElement( "canvas");
    srcCanvas.width = iw;
    srcCanvas.height = ih;
    let srcCtx = srcCanvas.getContext( "2d", { willReadFrequently: true });
    srcCtx.drawImage( img, 0, 0);
    let src = srcCtx.getImageData( 0, 0, iw, ih).data;
    let x0 = iw, x1 = -1, y0 = ih, y1 = -1;
    for (let y = 0; y < ih; y++) {
        let row = y * iw * 4;
        for (let x = 0; x < iw; x++) {
            if (src[row + x*4] > 0) {
                if (x < x0) x0 = x;
                if (x > x1) x1 = x;
                if (y < y0) y0 = y;
                y1 = y;
            }
        }
    }
    if (x1 < 0) { // no data
        frame._dataUrl = null;
        return null;
    }

    let pad = 2; // zero cells around data so that interpolation fades out
    x0 = Math.max( 0, x0 - pad); x1 = Math.min( iw-1, x1 + pad);
    y0 = Math.max( 0, y0 - pad); y1 = Math.min( ih-1, y1 + pad);
    let [sw, sh] = [x1 - x0 + 1, y1 - y0 + 1];

    let maxSize = maxFedImageSize();
    let f = Math.max( 1, Math.min( config.glm.fedUpsample || 1, Math.floor( maxSize / sw), Math.floor( maxSize / sh)));
    let [dw, dh] = [sw * f, sh * f];

    let canvas = document.createElement( "canvas");
    canvas.width = dw;
    canvas.height = dh;
    let ctx = canvas.getContext( "2d", { willReadFrequently: true });
    ctx.imageSmoothingEnabled = (f > 1);
    ctx.imageSmoothingQuality = "low"; // bilinear - avoid overshoot of higher order filters
    ctx.drawImage( srcCanvas, x0, y0, sw, sh, 0, 0, dw, dh);

    let lut = glmFedLuts[frame.encoding] || glmFedLuts.linear;
    let imgData = ctx.getImageData( 0, 0, dw, dh);
    let d = imgData.data;
    for (let i = 0; i < d.length; i += 4) {
        let j = d[i] * 4; // grey value (r == g == b)
        d[i] = lut[j]; d[i+1] = lut[j+1]; d[i+2] = lut[j+2]; d[i+3] = lut[j+3];
    }
    ctx.putImageData( imgData, 0, 0);

    let [w, s, e, n] = frame.bbox;
    let dx = (e - w) / iw;
    let dy = (n - s) / ih;
    frame._rect = Cesium.Rectangle.fromDegrees( w + x0 * dx, n - (y1 + 1) * dy, w + (x1 + 1) * dx, n - y0 * dy);
    frame._dataUrl = canvas.toDataURL( "image/png");
    frame._width = dw;
    frame._height = dh;
    return frame._dataUrl;
}

// replace the displayed FED frame of a satellite
function showGlmFrame (s, frame) {
    if (s.shownFrame === frame) return;
    s.shownFrame = frame;

    if (!frame) {
        if (s.fedLayer) { removeImageryLayer( s.fedLayer); s.fedLayer = undefined; }
        return;
    }

    getFedImageUrl( frame).then( url => {
        if (s.shownFrame !== frame) return; // replaced in the meantime
        if (!url) { // frame without data
            if (s.fedLayer) { removeImageryLayer( s.fedLayer); s.fedLayer = undefined; odinCesium.requestRender(); }
            return;
        }
        let provider = new Cesium.SingleTileImageryProvider({
            url,
            rectangle: frame._rect,
            tileWidth: frame._width,
            tileHeight: frame._height,
        });
        let layer = new Cesium.ImageryLayer( provider, { alpha: glmFedOpacity, show: isGoesrVisible });

        odinCesium.imageryReadyPromise.then( () => {
            if (s.shownFrame !== frame) return;
            let prev = s.fedLayer;
            s.fedLayer = layer;
            addFedLayer( layer);
            if (prev) removeImageryLayer( prev);
            odinCesium.requestRender();
        });
    }).catch( err => console.log( "failed to load GLM FED frame " + frame.file + ": " + err));
}

// FED layers go above the base map and GeoColor (but below overlays)
function addFedLayer (layer) {
    odinCesium.addImageryLayerAboveBase( layer);
    let layers = odinCesium.viewer.imageryLayers;
    let idx = layers.indexOf( layer);
    glmSats.forEach( s => { if (s.fedLayer && s.fedLayer !== layer && layers.contains( s.fedLayer)) idx = Math.max( idx, layers.indexOf( s.fedLayer)); });
    if (geoclrLayer && layers.contains( geoclrLayer)) idx = Math.max( idx, layers.indexOf( geoclrLayer));
    if (idx > layers.indexOf( layer)) {
        layers.remove( layer, false);
        layers.add( layer, idx); // after removal this is the position above the highest one
    }
}

function glmFedOpacityChanged (event) {
    glmFedOpacity = ui.getSliderValue( event.target);
    glmSats.forEach( s => { if (s.fedLayer) s.fedLayer.alpha = glmFedOpacity; });
    odinCesium.requestRender();
}

//--- flashes

function toggleGlmFlashes (event) {
    let cb = ui.getCheckBox( event.target);
    let s = cb ? ui.getListItemOfElement( cb) : undefined;
    if (!s) return;
    s.showFlashes = ui.isCheckBoxSelected( cb);
    if (s.showFlashes) loadGlmFlashBatches( s); else clearGlmFlashes( s);
    ui.updateListItems( glmSatView);
}

function glmNow() {
    let now = ui.getClockEpochMillis( "time.utc");
    return now ? now : Date.now();
}

// retrieve all batches of a satellite we don't have yet and that are not completely faded
function loadGlmFlashBatches (s) {
    let cutoff = glmNow() - glmFlashFadeMin * 60000;
    s.batches.filter( b => b.date >= cutoff && !s.loaded.has( b.file)).forEach( b => {
        s.loaded.add( b.file);
        fetch( glmFileUrl( b.file))
            .then( resp => { if (!resp.ok) throw new Error( resp.status); return resp.json(); })
            .then( data => { if (s.showFlashes) addGlmFlashes( s, data.flashes); })
            .catch( err => { s.loaded.delete( b.file); console.log( "failed to load GLM flash batch " + b.file + ": " + err); });
    });
}

// flashes: [[time,lat,lon,energy,area,duration],..]
function addGlmFlashes (s, flashes) {
    if (!s.points) {
        s.points = new Cesium.PointPrimitiveCollection();
        s.points.show = isGoesrVisible;
        odinCesium.addPrimitive( s.points);
    }
    let now = glmNow();
    let fadeMs = glmFlashFadeMin * 60000;
    flashes.forEach( ([t, lat, lon, energy, area, dur]) => {
        if (now - t > fadeMs) return;
        let f = { t, lat, lon, energy, area, dur };
        f.point = s.points.add({
            position: Cesium.Cartesian3.fromDegrees( lon, lat),
            pixelSize: glmFlashSize( area),
            outlineWidth: config.glm.flashOutlineWidth,
            disableDepthTestDistance: Number.POSITIVE_INFINITY, // GLM positions are not terrain heights
        });
        setGlmFlashColors( f, now);
        s.flashes.push( f);
    });
    ui.updateListItems( glmSatView);
    odinCesium.requestRender();
}

function glmFlashSize (area) {
    let c = config.glm;
    let r = Math.min( 1.0, Math.sqrt( Math.max( 0, area) / c.flashMaxAreaKm2));
    return c.flashMinSize + (c.flashMaxSize - c.flashMinSize) * r;
}

function scaleColor (scale, v) {
    let c = scale[0][1];
    scale.forEach( ([t,clr]) => { if (v >= t) c = clr; });
    return c;
}

const glmColorCache = new Map();
function cssColor (css) {
    let c = glmColorCache.get( css);
    if (!c) { c = Cesium.Color.fromCssColorString( css); glmColorCache.set( css, c); }
    return c;
}

function glmFlashColor (by, f, ageMin) {
    if (by === "energy") return cssColor( scaleColor( config.glm.flashEnergyColors, f.energy));
    if (by === "age") return cssColor( scaleColor( config.glm.flashAgeColors, ageMin));
    return cssColor( config.glm.flashOutlineColor);
}

function setGlmFlashColors (f, now) {
    let c = config.glm;
    let ageMin = (now - f.t) / 60000;
    let alpha = c.flashFadeAlpha ? Math.max( c.flashMinAlpha, 1.0 - ageMin / glmFlashFadeMin) : 1.0;
    f.point.color = glmFlashColor( c.flashFillBy, f, ageMin).withAlpha( alpha);
    f.point.outlineColor = glmFlashColor( c.flashOutlineBy, f, ageMin).withAlpha( alpha);
}

// periodic age update - remove faded flashes
function updateGlmFlashes() {
    let now = glmNow();
    let fadeMs = glmFlashFadeMin * 60000;
    let changed = false;
    glmSats.forEach( s => {
        if (s.flashes.length) {
            s.flashes = s.flashes.filter( f => {
                if (now - f.t > fadeMs) { s.points.remove( f.point); changed = true; return false; }
                setGlmFlashColors( f, now);
                return true;
            });
            changed = true;
        }
    });
    if (changed) odinCesium.requestRender();
    ui.updateListItems( glmSatView); // also updates announced flash counts of satellites without displayed flashes
}

function clearGlmFlashes (s) {
    if (s.points) s.points.removeAll();
    s.flashes = [];
    s.loaded.clear();
    odinCesium.requestRender();
}

function glmFlashFadeChanged (event) {
    glmFlashFadeMin = ui.getSliderValue( event.target);
    glmSats.forEach( s => { if (s.showFlashes) loadGlmFlashBatches( s); }); // might need older batches now
    updateGlmFlashes();
}

/* #endregion GLM lightning */
