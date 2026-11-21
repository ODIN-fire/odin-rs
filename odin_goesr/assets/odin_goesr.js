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

createIcon();
createWindow();
var dataSetView = initDataSetView();
var hotspotView = initHotspotView();
var historyView = initHistoryView();
var maskText = ui.getVarText("goesr.mask");
initGeoClrView();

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
