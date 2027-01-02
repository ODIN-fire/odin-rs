/**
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

// display of NEXRAD Level II products (odin_nexrad::service::NexradService). Each product time step of a station is
// a WMS layer of our server. Stations are imported on demand: the server sends the catalog of available stations
// ("init"), clients subscribe the stations they want ("available stations" panel, or a named region that replaces all
// subscriptions) and get their time steps ("subscriptions", "update"). Subscriptions are stored in localStorage and
// re-sent on (re-)connect. The server enforces subscription limits (rejected requests are reported as "error").
// Subscribed stations are shown on the map and listed in the window, the "show" checkbox of a station
// determines if it contributes to the display. The product tabs list the time steps of all shown stations (newest first)
// and each station displays at most one time step at a time. What is displayed is determined by a time cursor:
//  - "latest showing": the cursor is the newest time step of the shown stations (following new imports)
//  - stepping (list controls): the cursor is the selected time step
// For a cursor T each station displays its newest time step <= T that is not older than T - maxAge (display panel).
// Where stations overlap the layer of the station that is closest to the view center can be put on top (display panel),
// which together with maxAge approximates a mosaic of the shown stations. Users can still exclude stations explicitly
// Explicitly checking/unchecking a time step (manual mode) only changes the respective station.
// Ages (station and value lists, station info labels) are relative to the time cursor (or the newest displayed time
// step in manual mode)
// Alternatively the "overview" checkbox shows server computed mosaics (odin_nexrad::mosaic) as smoothed reflectivity
// band polygons instead of the station layers. The server computes mosaics for regions (connected groups of subscribed
// stations, "regions" message), each region has its own mosaic time steps ("mosaic" message), which replace the
// station time steps in the product tabs while in overview mode. Each region displays its newest mosaic <= the overview
// time (not older than maxAge), or its latest mosaic if "latest showing" is set. Selecting the overview enables all
// stations. Station views and ages refer to the station time steps of the displayed mosaics. Switching between modes
// keeps the time (if "latest showing" is not set)

import { config } from "./odin_nexrad_config.js";

import * as util from "../odin_server/ui_util.js";
import * as ui from "../odin_server/ui.js";
import * as dialogs from "../odin_server/ui_dialogs.js";
import * as ws from "../odin_server/ws.js";
import * as odinCesium from "../odin_cesium/odin_cesium.js";

const MOD_PATH = "odin_nexrad::service::NexradService";
const WID = "nexrad"; // window id
const SUBS_KEY = "odin_nexrad.subscriptions"; // localStorage key for { region, stations }

ws.addWsHandler( MOD_PATH, handleWsMessages);

/* #region data *****************************************************************************************************/

// available stations: id -> { id, name, kind, lat, lon, extent:[w,s,e,n], configured }
var catalog = new Map();
var serverInfo = {};   // init message: { regions:[{name,stations}], defaultRegion, maxSubscriptions, maxLargeSubscriptions, mosaic }
var currentRegion = undefined;  // name of the named region our subscriptions correspond to (if any)
var pendingRegion = undefined;  // name of the requested region (until we get the server response)
var catalogRegion = undefined;  // name of the region that filters the available stations list (undefined: all)
var isRejected = false;         // last request was rejected (don't store the resulting subscriptions)

// subscribed stations: id -> { id, name, kind, lat, lon, extent, products: { <product name>: [ entry,.. ] (newest first) }, entity, infoEntity }
// with entry: { station: <id>, product: <name>, date, layer }
var stations = new Map();
var selectedStation = undefined;
var activeProduct = config.product;

// station id -> { product, entry, layer: Cesium.ImageryLayer } of shown time steps
var shown = new Map();
// ids of stations the user has de-selected ("show" checkbox). Their time steps are kept but not displayed or queried
var disabledStations = new Set();

// time cursor: undefined in manual mode or if there are no time steps, otherwise epoch millis
var cursorTime = undefined;

var opacity = config.opacity;
var maxAge = config.maxAge; // [min] stations don't display time steps that are older than this at the time cursor
var isNearestOnTop = config.nearestOnTop; // order layers of overlapping stations by distance to view center
var isLayerVisible = config.layer.show; // layer panel visibility

// mosaic regions: region id -> { id, label, stations: [id,..], mosaics: { <product name>: [ mosaic,.. ] (newest first) } }
// with mosaic: { isMosaic: true, region, regionLabel, product, date, file, stations: [{id,date},..] }
var regions = new Map();
var isOverview = config.overview;
var overviewTime = undefined;   // explicit overview time (undefined if we show the latest mosaics or none)
var overviewShown = new Map();  // region id -> displayed mosaic (of the active product)
var overviewDs = new Map();     // region id -> Cesium.GeoJsonDataSource of the displayed mosaic
var overviewFile = new Map();   // region id -> file of the displayed (or loading) mosaic

var stationView = undefined;
var entryViews = {}; // product name -> list
var valueView = undefined;
var rainText = undefined;   // estimated rain rate of the selected valueView item
var accumText = undefined;  // estimated rain accumulation of the selected valueView item
var zrChoice = undefined;   // Z-R relationship for rain estimates
var pickPos = undefined;    // permanent value lookup position { lon, lat } (degrees), undefined if none
var pickEntity = undefined; // Cesium.Entity marking pickPos
var valueSeq = 0;           // sequence number of value lookups (results of superseded ones are ignored)
var valueTimer = undefined; // pending (coalesced) value lookup
var dbzCache = new Map();   // layer name -> Promise<dBZ|null> at pickPos (cleared when pickPos changes)
var overviewData = new Map(); // region id -> GeoJSON FeatureCollection of the displayed mosaic (for value lookup)
var cursorText = undefined;
var showLatestCb = undefined;
var overviewCb = undefined;
var pickBtn = undefined;
var catalogView = undefined;
var catalogInfoText = undefined;
var showCatalogCb = undefined;
var catalogFilter = (s) => true;
var isPicking = false;
var nexradWindow = undefined;

// volumetric reflectivity grids. These are shared between users - the server sends the list of available ones
// ({name, file, date, created, west, south, east, north, nx, ny, nz, z0, dz, sources, nValid, nObserved, maxDbz, ..})
var volumeConfig = Object.assign( { url: "nexrad/volume", showBox: true, boxColor: "#ffffffb0", boxWidth: 1.5, minDbz: 10, opacity: 0.8, stepSize: 1.0, colors: [[0,"#9ec8d8"],[30,"#f0e020"],[60,"#ff00ff"]] }, config.volume);
var volumes = [];                 // available volumes (newest first)
var shownVolumes = new Map();     // file -> { primitive, shader } of shown volumes
var loadingVolumes = new Set();   // files that are being retrieved
var volumeArea = undefined;       // main.GeoRect (degrees) selected for the next computation
var isVolumePending = false;      // computation requested, waiting for server response
var pendingVolume = undefined;    // placeholder list item of the pending computation { name, isPending: true }
var volumeMinDbz = volumeConfig.minDbz;
var volumeOpacity = volumeConfig.opacity;

// rain estimates from reflectivity with a Z-R relationship Z = a R^b (Z = 10^(dBZ/10) in mm^6/m^3, R in mm/h). The
// default is the WSR-88D convective relationship. Reflectivity above ZR_MAX_DBZ is capped since it is mostly caused by
// hail, which would result in unrealistic rates. Echoes below ZR_MIN_DBZ are not counted as rain (clear air returns,
// drizzle). Rates are instantaneous at the beam height, i.e. not necessarily the rate at the surface. Composite
// reflectivity is the column maximum, i.e. its estimates are upper bounds
const ZR_RELATIONS = [
    { label: "convective", a: 300, b: 1.4 },     // WSR-88D default
    { label: "Marshall-Palmer", a: 200, b: 1.6 }, // general stratiform
    { label: "tropical", a: 250, b: 1.2 },       // Rosenfeld tropical
    { label: "cool stratiform", a: 75, b: 2.0 }  // cool season stratiform (West)
];
const ZR_MAX_DBZ = 53;
const ZR_MIN_DBZ = 15;
const MM_PER_INCH = 25.4;
const ACCUM_MAX_GAP = 20 * 60000; // [ms] time step gaps above this are not integrated

const VOLUME_CUT_SIDES = ["west", "south", "east", "north", "top", "bottom"];
var volumeCutSide = "west";       // the side from which shown volumes are cut (display only)
var volumeCutPercent = 0;         // how much of the volume is cut away from that side [0-100]
var isShowVolumeBox = volumeConfig.showBox; // show wireframes of the (cut) bounding boxes of shown volumes
var volumeView = undefined;
var volumeComputeBtn = undefined;

var stationDataSource = odinCesium.createDataSource( "nexrad", config.layer.show);
var catalogDataSource = odinCesium.createDataSource( "nexrad-catalog", config.catalog.show);
var volumeBoxDataSource = odinCesium.createDataSource( "nexrad-volume-box", isShowVolumeBox);

/* #endregion data */

/* #region initialization *******************************************************************************************/

createIcon();
nexradWindow = createWindow();
initStationView();
config.products.forEach(p => initEntryView(p.name));
initValueView();
initCatalogView();
initVolumeView();
ui.setChoiceItems( WID + ".volume.cutSide", VOLUME_CUT_SIDES, VOLUME_CUT_SIDES.indexOf( volumeCutSide));
ui.setChoiceItems( zrChoice, ZR_RELATIONS, 0);

odinCesium.initLayerPanel( WID, config, showNexrad);
odinCesium.setEntitySelectionHandler( stationSelection);
odinCesium.registerMouseClickHandler( handleMouseClick);
odinCesium.registerKeyDownHandler( handleKeyDown);
odinCesium.viewerReadyPromise.then( viewer => viewer.camera.moveEnd.addEventListener( orderLayers));

console.log("odin_nexrad initialized");

function createIcon() {
    return ui.Icon("./asset/odin_nexrad/nexrad.svg", (e)=> ui.toggleWindow(e, WID), "NEXRAD weather radar");
}

function createWindow() {
    let tabs = config.products.map( p =>
        ui.Tab( p.label, p.name === activeProduct, `${WID}.tab.${p.name}`, () => selectProductTab( p.name))(
            (entryViews[p.name] = ui.List( `${WID}.entries.${p.name}`, 8, null))
        )
    );

    return ui.Window("NEXRAD Radar", WID, "./asset/odin_nexrad/nexrad.svg")(
        ui.LayerPanel(WID),
        ui.Panel("subscribed stations", true)(
            (stationView = ui.List(WID + ".stations", 6, selectStation, null, null, zoomToStation)),
            ui.RowContainer()(
                (cursorText = ui.VarText( null, WID + ".cursor", "7.5rem")),
                (showLatestCb = ui.CheckBox("latest showing", toggleShowLatest, WID + ".showLatest", config.showLatest)),
                ui.HorizontalSpacer(1),
                (overviewCb = ui.CheckBox("overview", toggleOverview, WID + ".overview", isOverview)),
                ui.HorizontalSpacer(1),
                ui.Button("release all", unsubscribeAll)
            ),
            ui.RowContainer("start")(
                ui.ColumnContainer("align_right")(
                    ui.TabbedContainer(WID + ".products")(...tabs),
                    // step the time cursor through the time steps of the active product tab.
                    // The list id is only required to initialize the controls, the actions use the active tab list
                    ui.ListControls( `${WID}.entries.${config.products[0].name}`,
                        () => stepEntry( ui.selectFirstListItem),
                        () => stepEntry( ui.selectPrevListItem),
                        () => stepEntry( ui.selectNextListItem),
                        () => stepEntry( ui.selectLastListItem),
                        clearEntry)
                ),
                ui.HorizontalSpacer(0.5),
                ui.ColumnContainer()(
                    ui.RowContainer()(
                        (pickBtn = ui.Button("pick", togglePickMode)),
                        ui.Button("∅", clearPick)
                    ),
                    (valueView = ui.List( WID + ".values", 6, selectValue)),
                    (rainText = ui.VarText( null, WID + ".rain", "9rem")),
                    (accumText = ui.VarText( null, WID + ".accum", "9rem")),
                    (zrChoice = ui.Choice( "Z-R", WID + ".zr", zrChanged, "9rem"))
                )
            )
        ),
        ui.Panel("volume", false, WID + ".volumePanel")(
            ui.GeoRectEntryGroup( WID + ".volume.area", {
                pick: (setValue) => odinCesium.enterGeoRect( setValue),
                keySuggestion: "rect/",
                onChange: (rect) => { volumeArea = rect; },
                zoom: zoomToVolumeArea
            }),
            ui.RowContainer()(
                (volumeComputeBtn = ui.Button("compute", computeVolume)),
                ui.HorizontalSpacer(1),
                ui.Button("save", saveSelectedVolume),
                ui.Button("remove", removeSelectedVolume),
                ui.HorizontalSpacer(1),
                ui.Button("hide all", hideAllVolumes),
                ui.HorizontalSpacer(1),
                ui.CheckBox("show box", toggleShowVolumeBox, WID + ".volume.showBox", isShowVolumeBox)
            ),
            (volumeView = ui.List( WID + ".volumes", 5, null, null, null, zoomToSelectedVolume))
        ),
        ui.Panel("available stations", false, WID + ".catalogPanel",
                 (showCatalogCb = ui.CheckBox("show", toggleShowCatalog, WID + ".showCatalog", config.catalog.show)))(
            ui.RowContainer()(
                ui.HorizontalSpacer(0.5),
                ui.Choice("region", WID + ".region", regionChanged, "8rem"),
                ui.HorizontalSpacer(1),
                (catalogInfoText = ui.VarText( null, WID + ".catalogInfo", "16rem"))
            ),
            ui.RowContainer()(
                ui.TextInput("filter", WID + ".filter", "9rem", { placeHolder: "id or name glob pattern", changeAction: catalogFilterChanged }),
                ui.HorizontalSpacer(1),
                ui.CheckBox("nexrad", catalogFilterChanged, WID + ".filter.nexrad", true),
                ui.CheckBox("tdwr", catalogFilterChanged, WID + ".filter.tdwr", true),
                ui.CheckBox("subscribed", catalogFilterChanged, WID + ".filter.subscribed", false)
            ),
            ui.RowContainer("end")(
                ui.Button("subscribe all", subscribeAllShown),
                (catalogView = ui.List( WID + ".catalog", 8, selectCatalogStation, null, null, zoomToCatalogStation))
            )
        ),
        ui.Panel("display", false)(
            ui.CheckBox("nearest station on top", toggleNearestOnTop, WID + ".nearestOnTop", isNearestOnTop),
            ui.Slider("max age [min]", WID + ".maxAge", maxAgeChanged, { min: 5, max: 60, step: 5, fmt: util.f_0, value: maxAge }),
            ui.Slider("surface opacity", WID + ".opacity", opacityChanged, { min: 0, max: 1.0, step: 0.05, fmt: util.f_2, value: opacity }),
            ui.Slider("volume opacity", WID + ".volume.opacity", volumeOpacityChanged, { min: 0, max: 1.0, step: 0.05, fmt: util.f_2, value: volumeOpacity }),
            ui.Slider("volume min dBZ", WID + ".volume.minDbz", volumeMinDbzChanged, { min: -10, max: 60, step: 1, fmt: util.f_0, value: volumeMinDbz }),
            ui.RowContainer()(
                ui.Choice("volume cut", WID + ".volume.cutSide", volumeCutSideChanged, "6rem"),
                ui.Slider("[%]", WID + ".volume.cutPercent", volumeCutPercentChanged, { min: 0, max: 100, step: 5, fmt: util.f_0, value: volumeCutPercent })
            )
        ),
    );
}

function initStationView() {
    ui.setListItemDisplayColumns( stationView, ["fit", "header"], [
        { name: "show", tip: "show station data", width: "2.5rem", attrs: [], map: s => ui.createCheckBox( isStationEnabled(s), toggleStationEnabled) },
        { name: "", tip: "displayed time step", width: "1.5rem", attrs: [], map: s => isDisplayed( s) ? kindAttrs( s.kind).symbol : "" },
        { name: "id", width: "3.5rem", attrs: [], map: s => s.id },
        { name: "name", width: "9rem", attrs: [], map: s => util.maxString( s.name, 26) },
        ui.listItemSpacerColumn(0.5),
        { name: "age", tip: "age of (displayed or available) time step at time cursor [min]", width: "2.5rem", attrs: ["fixed", "alignRight"], map: s => ageString( stationAgeEntry( s)) },
        ui.listItemSpacerColumn(0.5),
        { name: "latest", tip: "scan time of latest time step", width: "9rem", attrs: ["fixed", "alignRight"], map: s => latestDateString(s) }
    ]);
}

function initValueView() {
    ui.setListItemDisplayColumns( valueView, ["fit", "header"], [
        { name: "id", width: "3.5rem", attrs: [], map: v => v.id },
        ui.listItemSpacerColumn(0.5),
        { name: "age", tip: "age of time step at time cursor [min]", width: "2.5rem", attrs: ["fixed", "alignRight"], map: v => ageString( v.entry) },
        { name: "val", tip: "reflectivity value [dBZ]", width: "3.5rem", attrs: ["fixed", "alignRight"], map: v => v.value }
    ]);
}

function initEntryView (productName) {
    ui.setListItemDisplayColumns( entryViews[productName], ["fit", "header"], [
        { name: "show", tip: "show time step (resets 'latest showing')", width: "2.5rem", attrs: [], map: e => ui.createCheckBox( isShown(e), toggleShowEntry) },
        { name: "id", tip: "station (or region for overview mosaics)", width: "5rem", attrs: [], map: e => e.isMosaic ? util.maxString( e.regionLabel, 8) : e.station },
        ui.listItemSpacerColumn(0.5),
        { name: "scan time", width: "9rem", attrs: ["fixed", "alignRight"], map: e => util.toLocalMDHMSString( e.date) }
    ]);
}

function initCatalogView() {
    ui.setListItemDisplayColumns( catalogView, ["fit", "header"], [
        { name: "sub", tip: "subscribe station", width: "2.5rem", attrs: [], map: s => ui.createCheckBox( stations.has( s.id), toggleSubscription) },
        { name: "", tip: "radar type (WSR-88D or TDWR)", width: "1.5rem", attrs: [], map: s => kindAttrs( s.kind).symbol },
        { name: "id", width: "3.5rem", attrs: [], map: s => s.id },
        { name: "name", width: "12rem", attrs: [], map: s => util.maxString( s.name, 30) },
        { name: "", tip: "pre-subscribed (always imported, has history)", width: "1rem", attrs: [], map: s => s.configured ? "●" : "" }
    ]);
}

function initVolumeView() {
    ui.setListItemDisplayColumns( volumeView, ["fit", "header"], [
        { name: "show", tip: "show volume", width: "2.5rem", attrs: [], map: v => v.isPending ? "⏳" : ui.createCheckBox( isVolumeShown( v), toggleShowVolume) },
        { name: "name", width: "10rem", attrs: [], map: v => util.maxString( v.name, 24) },
        ui.listItemSpacerColumn(0.5),
        { name: "date", tip: "scan time of newest station volume", width: "9rem", attrs: ["fixed", "alignRight"], map: v => v.isPending ? "computing.." : util.toLocalMDHMSString( v.date) },
        { name: "stn", tip: "number of participating stations", width: "2rem", attrs: ["fixed", "alignRight"], map: v => v.isPending ? "" : v.sources.length },
        { name: "max", tip: "max reflectivity [dBZ]", width: "2.5rem", attrs: ["fixed", "alignRight"], map: v => v.isPending ? "" : (v.maxDbz === null || v.maxDbz === undefined) ? "-" : util.f_0.format( v.maxDbz) },
        ui.listItemSpacerColumn(0.5),
        { name: "store", tip: "permanent (∞: saved in data/) or transient (⏲: temp cache/)", width: "2.5rem", attrs: ["alignRight"], map: v => v.isPending ? "" : v.permanent ? "∞" : "⏲" }
    ]);
}

// display attributes of station kinds ("nexrad" or "tdwr")
function kindAttrs (kind) {
    return config.kinds[kind] || config.kinds.nexrad;
}

function latestDateString (s) {
    let latest = Object.values( s.products).map( es => es[0]).filter( e => e).map( e => e.date);
    return (latest.length > 0) ? util.toLocalMDHMSString( Math.max( ...latest)) : "-";
}

/* #endregion initialization */

/* #region stations *************************************************************************************************/

function createStationEntity (s) {
    let entity = new Cesium.Entity({
        id: `nexrad-${s.id}`,
        position: Cesium.Cartesian3.fromDegrees( s.lon, s.lat),
        point: {
            pixelSize: config.station.pointSize,
            color: hasData(s) ? config.station.color : config.station.noDataColor,
            outlineColor: config.station.outlineColor,
            outlineWidth: 1,
            heightReference: Cesium.HeightReference.CLAMP_TO_GROUND,
            disableDepthTestDistance: Number.POSITIVE_INFINITY
        },
        label: {
            text: s.id,
            font: config.station.labelFont,
            fillColor: config.station.labelColor,
            showBackground: true,
            backgroundColor: config.station.labelBackground,
            horizontalOrigin: Cesium.HorizontalOrigin.LEFT,
            verticalOrigin: Cesium.VerticalOrigin.CENTER,
            pixelOffset: config.station.labelOffset,
            distanceDisplayCondition: config.station.labelDC,
            heightReference: Cesium.HeightReference.CLAMP_TO_GROUND,
            disableDepthTestDistance: Number.POSITIVE_INFINITY
        }
    });
    entity._uiNexradStation = s; // backlink for selection
    stationDataSource.entities.add( entity);
    return entity;
}

// additional station info that is only shown when zoomed in (config.station.infoDC)
function createStationInfoEntity (s) {
    let entity = new Cesium.Entity({
        id: `nexrad-${s.id}-info`,
        position: Cesium.Cartesian3.fromDegrees( s.lon, s.lat),
        label: {
            text: stationInfoText( s),
            font: config.station.infoFont,
            fillColor: config.station.labelColor,
            showBackground: true,
            backgroundColor: config.station.labelBackground,
            horizontalOrigin: Cesium.HorizontalOrigin.LEFT,
            verticalOrigin: Cesium.VerticalOrigin.TOP,
            pixelOffset: config.station.infoOffset,
            distanceDisplayCondition: config.station.infoDC,
            heightReference: Cesium.HeightReference.CLAMP_TO_GROUND,
            disableDepthTestDistance: Number.POSITIVE_INFINITY
        }
    });
    stationDataSource.entities.add( entity);
    return entity;
}

function stationInfoText (s) {
    let lines = [];
    let v = isOverview ? overviewStationEntry( s) : shown.get( s.id);
    if (v) {
        let product = productLabel(v.product) + (isOverview ? " (overview)" : "");
        lines.push(product);
        lines.push(util.toLocalHMTimeString(v.entry.date));
        let age = ageString(v.entry);
        lines.push(age !== "-" ? age + 'm' : "-");
    }
    if (!isStationEnabled( s)) lines.push( "not shown");
    return lines.join("\n");
}

function productLabel (productName) {
    return (config.products.find( p => p.name === productName) || {}).label || productName;
}

function hasData (s) {
    return Object.values( s.products).some( es => es.length > 0);
}

function updateStationEntity (s) {
    if (s.entity) s.entity.point.color = hasData(s) ? config.station.color : config.station.noDataColor;
    if (s.infoEntity) s.infoEntity.label.text = stationInfoText( s);
}

function updateStationEntities() {
    for (let s of stations.values()) updateStationEntity( s);
}

// list selection: scroll the active entry view to the displayed (or newest) time step of the station
function selectStation (event) {
    selectedStation = ui.getSelectedListItem( stationView);
    if (selectedStation) {
        let v = shown.get( selectedStation.id);
        let e = (v && v.product === activeProduct) ? v.entry : (selectedStation.products[activeProduct] || [])[0];
        let ie = e ? ui.getElementOfListItem( entryViews[activeProduct], e) : null;
        if (ie) ie.scrollIntoView( {behavior: "smooth", block: "nearest"});
    }
}

// map -> list
function stationSelection() {
    let sel = odinCesium.getSelectedEntity();
    if (sel && sel._uiNexradStation && sel._uiNexradStation !== selectedStation) {
        ui.setSelectedListItem( stationView, sel._uiNexradStation);
    } else if (sel && sel._uiNexradCatalog && sel._uiNexradCatalog !== ui.getSelectedListItem( catalogView)) {
        ui.setSelectedListItem( catalogView, sel._uiNexradCatalog);
    }
}

function zoomToStation (event) {
    let s = ui.getSelectedListItem( stationView);
    if (s) {
        odinCesium.zoomTo( Cesium.Cartesian3.fromDegrees( s.lon, s.lat, 800000));
        if (s.entity) odinCesium.setSelectedEntity( s.entity);
    }
}

function isStationEnabled (s) {
    return !disabledStations.has( s.id);
}

// a station has a visible time step (shown and enabled, or used in the displayed mosaic)
function isDisplayed (s) {
    return isOverview ? overviewStationEntry( s) !== undefined : shown.has( s.id) && isStationEnabled( s);
}

// visibility of the station layer (if shown)
function isStationLayerVisible (id) {
    return isLayerVisible && !isOverview && !disabledStations.has( id);
}

function toggleStationEnabled (event) {
    let cb = ui.getCheckBox( event.target);
    if (cb) {
        let s = ui.getListItemOfElement( cb);
        if (s) {
            let isEnabled = ui.isCheckBoxSelected( cb);
            if (!isEnabled && isOverview) setOverview( false); // mosaics always include all stations
            setStationEnabled( s, isEnabled);
        }
    }
}

// de-selected stations keep their shown time step (if any, and still updated by the time cursor) as a hidden layer so
// that it re-appears once the station is selected again. Their time steps are removed from the entry views
function setStationEnabled (s, isEnabled) {
    if (isEnabled) disabledStations.delete( s.id); else disabledStations.add( s.id);

    let v = shown.get( s.id);
    if (v) v.layer.show = isStationLayerVisible( s.id);

    updateEntryViews();
    if (isShowLatest()) showLatestOfAll(); // the newest time step of the shown stations might have changed

    updateViews();
    odinCesium.requestRender();
}

// the entry views list the time steps of all shown stations or (in overview mode) the mosaics (newest first). This
// preserves the selection
function updateEntryViews() {
    config.products.forEach( p => {
        let list = entryViews[p.name];
        let sel = ui.getSelectedListItem( list);
        ui.setListItems( list, isOverview ? allMosaics( p.name) : mergedEntries( p.name));
        if (sel && ui.getElementOfListItem( list, sel)) ui.setSelectedListItem( list, sel);
    });
}

function mergedEntries (productName) {
    let es = [];
    for (let s of stations.values()) {
        if (isStationEnabled( s)) es.push( ...(s.products[productName] || []));
    }
    return es.sort( (a,b) => (b.date - a.date) || a.station.localeCompare( b.station));
}

function addStation (st) {
    let prev = stations.get( st.id);
    if (prev) removeStation( prev);

    let c = catalog.get( st.id) || st;
    let s = { id: c.id, name: c.name, kind: c.kind, lat: c.lat, lon: c.lon, extent: c.extent, products: {} };
    (st.products || []).forEach( p => {
        s.products[p.name] = p.entries.map( e => ({ station: s.id, product: p.name, date: e.date, layer: e.layer }));
    });
    s.entity = createStationEntity( s);
    s.infoEntity = createStationInfoEntity( s);
    stations.set( s.id, s);
    return s;
}

function removeStation (s) {
    hide( s);
    if (s.entity) stationDataSource.entities.remove( s.entity);
    if (s.infoEntity) stationDataSource.entities.remove( s.infoEntity);
    stations.delete( s.id);
    disabledStations.delete( s.id);
    if (selectedStation === s) selectedStation = undefined;
}

function removeAllStations() {
    for (let s of [...stations.values()]) removeStation( s);
}

/* #endregion stations */

/* #region subscriptions ********************************************************************************************/

// the stations of a named (configured) region
function regionStations (name) {
    let r = (serverInfo.regions || []).find( r => r.name === name);
    return r ? r.stations : undefined;
}

function isSameStationSet (a, b) {
    let sa = new Set( a);
    return sa.size === new Set( b).size && b.every( id => sa.has( id));
}

// the named region that matches the subscribed stations (preferring the requested one)
function matchingRegion() {
    let ids = [...stations.keys()];
    let names = [ pendingRegion, currentRegion, ...(serverInfo.regions || []).map( r => r.name) ].filter( n => n);
    return names.find( n => { let rs = regionStations( n); return rs && isSameStationSet( rs, ids); });
}

function loadStoredSubscriptions() {
    try {
        let v = JSON.parse( localStorage.getItem( SUBS_KEY));
        if (v && Array.isArray( v.stations)) return v;
    } catch (e) {}
    return undefined;
}

function storeSubscriptions() {
    try {
        localStorage.setItem( SUBS_KEY, JSON.stringify( { region: currentRegion || null, stations: [...stations.keys()].sort() }));
    } catch (e) {}
}

// the server does not keep subscriptions across connections, i.e. we send our stored subscriptions (or the default
// region / pre-subscribed stations) after each init. A stored named region uses its current (configured) stations
function sendInitialSubscriptions() {
    let stored = loadStoredSubscriptions();
    let region = stored ? stored.region : serverInfo.defaultRegion;
    let ids = stored ? stored.stations : (serverInfo.configured || []);
    if (region && regionStations( region)) ids = regionStations( region); else region = undefined;

    pendingRegion = region;
    ws.sendWsMessage( MOD_PATH, "subscribe", { stations: ids, replace: true });
}

function subscribe (ids, replace=false) {
    ws.sendWsMessage( MOD_PATH, "subscribe", { stations: ids, replace });
}

function unsubscribe (ids) {
    if (ids.length > 0) ws.sendWsMessage( MOD_PATH, "unsubscribe", { stations: ids });
}

function unsubscribeAll() {
    pendingRegion = undefined;
    unsubscribe( [...stations.keys()]);
}

// selecting a named region only filters the available stations list (use "subscribe all" to subscribe them)
function regionChanged (event) {
    let name = ui.getSelectedChoiceValue( ui.getChoice( event.target));
    let region = regionStations( name) ? name : undefined;
    if (region !== catalogRegion) {
        catalogRegion = region;
        catalogFilterChanged();
    }
}

function updateRegionChoice() {
    let names = (serverInfo.regions || []).map( r => r.name);
    if (catalogRegion && !names.includes( catalogRegion)) catalogRegion = undefined;
    let items = [ "-", ...names ];
    ui.setChoiceItems( WID + ".region", items, catalogRegion ? items.indexOf( catalogRegion) : 0);
}

// the stations that are currently shown in the available stations list
function shownCatalogStations() {
    return [...catalog.values()].filter( catalogFilter);
}

// subscribe all stations of the available stations list. To avoid overloading server and client this is only done if
// the list does not have more than config.catalog.maxSubscribeAll entries and the result does not exceed the server limit
function subscribeAllShown() {
    let shown = shownCatalogStations();
    let maxShown = config.catalog.maxSubscribeAll || 10;
    if (shown.length > maxShown) {
        dialogs.alert( `too many stations in the list (${shown.length}) - please narrow the filter or region to at most ${maxShown} stations`);
        return;
    }
    let ids = shown.map( s => s.id).filter( id => !stations.has( id));
    if (ids.length == 0) return;

    let max = serverInfo.maxLargeSubscriptions || serverInfo.maxSubscriptions;
    if (max && stations.size + ids.length > max) {
        dialogs.alert( `this would exceed the max number of NEXRAD station subscriptions (${max}, ${stations.size} subscribed)`);
        return;
    }
    subscribe( ids);
}

function toggleSubscription (event) {
    let cb = ui.getCheckBox( event.target);
    let s = cb ? ui.getListItemOfElement( cb) : undefined;
    if (s) {
        if (ui.isCheckBoxSelected( cb)) {
            let max = serverInfo.maxLargeSubscriptions || serverInfo.maxSubscriptions;
            if (max && stations.size >= max) {
                dialogs.alert( `max number of NEXRAD station subscriptions (${max}) reached`);
                ui.setCheckBox( cb, false);
            } else {
                subscribe( [s.id]);
            }
        } else {
            unsubscribe( [s.id]);
        }
    }
}

//--- available stations (catalog)

function isShowCatalog() {
    return ui.isCheckBoxSelected( showCatalogCb);
}

// the available stations are shown independently of the NEXRAD layer visibility (they are a selection aid)
function toggleShowCatalog (event) {
    if (event) event.stopPropagation(); // the checkbox is in the panel header - don't also expand/collapse the panel
    catalogDataSource.show = isShowCatalog();
    updateCatalogEntities();
}

function catalogFilterChanged (event) {
    let pattern = ui.getFieldValue( ui.getField( WID + ".filter"));
    let re = (pattern && pattern.trim().length > 0 && pattern.trim() != "*") ? util.glob2regexp( "*" + pattern.trim() + "*") : undefined;
    if (re) re = new RegExp( re.source, "i"); // case insensitive

    let nexrad = ui.isCheckBoxSelected( ui.getCheckBox( WID + ".filter.nexrad"));
    let tdwr = ui.isCheckBoxSelected( ui.getCheckBox( WID + ".filter.tdwr"));
    let subscribedOnly = ui.isCheckBoxSelected( ui.getCheckBox( WID + ".filter.subscribed"));

    let regionIds = catalogRegion ? new Set( regionStations( catalogRegion)) : undefined;

    catalogFilter = (s) => {
        if (regionIds && !regionIds.has( s.id)) return false;
        if (s.kind === "tdwr" ? !tdwr : !nexrad) return false;
        if (subscribedOnly && !stations.has( s.id)) return false;
        return !re || re.test( s.id) || re.test( s.name);
    };
    refreshCatalogDisplay();
}

function refreshCatalogDisplay() {
    let list = shownCatalogStations();
    let sel = ui.getSelectedListItem( catalogView);
    ui.setListItems( catalogView, list);
    if (sel && catalog.has( sel.id)) ui.setSelectedListItem( catalogView, catalog.get( sel.id));

    ui.setVarText( catalogInfoText, `${list.length} of ${catalog.size} shown, ${stations.size} subscribed`);
    updateCatalogEntities();
}

// map symbols of (filtered) available stations that are not subscribed (subscribed ones have their own entities)
function updateCatalogEntities() {
    catalogDataSource.entities.suspendEvents();
    catalogDataSource.entities.removeAll();
    if (isShowCatalog()) {
        for (let s of catalog.values()) {
            if (!stations.has( s.id) && catalogFilter( s)) catalogDataSource.entities.add( createCatalogEntity( s));
        }
    }
    catalogDataSource.entities.resumeEvents();
    odinCesium.requestRender();
}

function createCatalogEntity (s) {
    let ka = kindAttrs( s.kind);
    let entity = new Cesium.Entity({
        id: `nexrad-cat-${s.id}`,
        position: Cesium.Cartesian3.fromDegrees( s.lon, s.lat),
        point: {
            pixelSize: config.catalog.pointSize,
            color: ka.color,
            outlineColor: config.catalog.outlineColor,
            outlineWidth: 1,
            heightReference: Cesium.HeightReference.CLAMP_TO_GROUND,
            disableDepthTestDistance: Number.POSITIVE_INFINITY
        },
        label: {
            text: s.id,
            font: config.catalog.labelFont,
            fillColor: ka.color,
            showBackground: true,
            backgroundColor: config.station.labelBackground,
            horizontalOrigin: Cesium.HorizontalOrigin.LEFT,
            verticalOrigin: Cesium.VerticalOrigin.CENTER,
            pixelOffset: config.station.labelOffset,
            distanceDisplayCondition: config.catalog.labelDC,
            heightReference: Cesium.HeightReference.CLAMP_TO_GROUND,
            disableDepthTestDistance: Number.POSITIVE_INFINITY
        }
    });
    entity._uiNexradCatalog = s; // backlink for selection
    return entity;
}

function selectCatalogStation (event) {
    let s = event.detail.curSelection;
    if (s) {
        let e = stations.has( s.id) ? stations.get( s.id).entity : catalogDataSource.entities.getById( `nexrad-cat-${s.id}`);
        if (e) odinCesium.setSelectedEntity( e);
    }
}

function zoomToCatalogStation (event) {
    let s = ui.getSelectedListItem( catalogView);
    if (s) odinCesium.zoomTo( Cesium.Cartesian3.fromDegrees( s.lon, s.lat, 800000));
}

/* #endregion subscriptions */

/* #region time step display ****************************************************************************************/

function selectProductTab (productName) {
    activeProduct = productName;
    if (isOverview) {
        if (isShowLatest()) showLatestMosaics(); else showMosaicsAt( overviewTime);
    }
    if (isShowLatest()) showLatestOfAll();
    else if (cursorTime !== undefined) showTimeSlice( cursorTime);
}

function isShowLatest() {
    return ui.isCheckBoxSelected( showLatestCb);
}

// this applies to both station time steps and mosaics (the mode we don't display keeps up to date)
function toggleShowLatest (event) {
    if (isShowLatest()) {
        Object.values( entryViews).forEach( list => ui.clearSelectedListItem( list));
        showLatestOfAll();
        if (isOverview) showLatestMosaics();
    } else {
        cursorTime = undefined;
        hideAll();
        if (isOverview) showMosaicsAt( undefined);
        updateCursor();
    }
}

// set the time cursor to the newest time step of the active product of all shown stations
function showLatestOfAll() {
    let latest = mergedEntries( activeProduct)[0];
    if (latest) showTimeSlice( latest.date); else { cursorTime = undefined; hideAll(); updateCursor(); }
}

// display the newest time step <= t (and not older than config.maxAge) of the active product for each station
function showTimeSlice (t) {
    cursorTime = t;
    for (let s of stations.values()) {
        let e = entryAt( s, activeProduct, t);
        if (e) show( s, activeProduct, e); else hide( s);
    }
    updateCursor();
}

// newest time step of a station product at time t (undefined if there is none or it is older than maxAge)
function entryAt (s, productName, t) {
    let e = (s.products[productName] || []).find( e => e.date <= t);
    return (e && (t - e.date) <= maxAge * 60000) ? e : undefined;
}

function isShown (e) {
    if (e.isMosaic) return overviewShown.get( e.region) === e;
    let v = shown.get( e.station);
    return v ? v.entry === e : false;
}

// manual mode: only change the display of the station of the entry
function toggleShowEntry (event) {
    let cb = ui.getCheckBox( event.target);
    let e = cb ? ui.getListItemOfElement( cb) : null;
    if (e && e.isMosaic) { // checking moves the overview time, unchecking only hides the region
        ui.setCheckBox( showLatestCb, false);
        if (ui.isCheckBoxSelected(cb)) {
            showMosaicsAt( e.date);
        } else {
            let r = regions.get( e.region);
            if (r) setRegionMosaic( r, undefined);
            updateCursor();
        }
        return;
    }
    let s = e ? stations.get( e.station) : null;
    if (s) {
        ui.setCheckBox( showLatestCb, false); // explicit selection resets "show latest" (other stations keep their time steps)
        cursorTime = undefined;
        if (ui.isCheckBoxSelected(cb)) show( s, e.product, e); else hide( s);
        updateCursor();
    }
}

// list controls: move the time cursor to the time step selected by `selectFn` in the active product tab
function stepEntry (selectFn) {
    let list = entryViews[activeProduct];
    if (!list) return;

    // if nothing is selected yet start from the current time cursor or displayed mosaic (if any)
    if (!ui.getSelectedListItem( list)) {
        let e = isOverview ? newestShownMosaic()
                : (cursorTime !== undefined) ? mergedEntries( activeProduct).find( e => e.date <= cursorTime) : undefined;
        if (e) ui.setSelectedListItem( list, e);
    }

    selectFn( list);
    let e = ui.getSelectedListItem( list);
    if (e) {
        ui.setCheckBox( showLatestCb, false); // explicit selection resets "latest showing"
        if (e.isMosaic) showMosaicsAt( e.date); else showTimeSlice( e.date);
    }
}

// list controls: clear the time step selection and hide all time steps
function clearEntry() {
    Object.values( entryViews).forEach( list => ui.clearSelectedListItem( list));
    ui.setCheckBox( showLatestCb, false);
    cursorTime = undefined;
    hideAll();
    if (isOverview) showMosaicsAt( undefined);
    updateCursor();
}

// the reference time for ages: the time cursor, or the newest displayed time step in manual mode
function referenceTime() {
    if (isOverview) {
        if (overviewTime !== undefined) return overviewTime;
        let m = newestShownMosaic();
        return m ? m.date : undefined;
    }
    if (cursorTime !== undefined) return cursorTime;
    let dates = [...shown.values()].map( v => v.entry.date);
    return dates.length > 0 ? Math.max( ...dates) : undefined;
}

// the entry of a station for which we report the age: the displayed one, or the one that would be displayed at the
// time cursor (if the station is not shown)
function stationAgeEntry (s) {
    if (isOverview) { let v = overviewStationEntry( s); return v ? v.entry : undefined; }
    let v = shown.get( s.id);
    if (v) return v.entry;
    return (cursorTime !== undefined) ? (s.products[activeProduct] || []).find( e => e.date <= cursorTime) : undefined;
}

function ageString (e) {
    let t = referenceTime();
    return (e && t !== undefined) ? Math.round( (t - e.date) / 60000).toString() : "-";
}

function updateCursor() {
    let text;
    if (isOverview) {
        let t = referenceTime();
        text = (t !== undefined) ? util.toLocalMDHMSString(t) : "";
    } else if (cursorTime !== undefined) {
        text = util.toLocalMDHMSString( cursorTime);
    } else {
        text = (shown.size > 0) ? "manual" : "";
    }
    ui.setVarText( cursorText, text);
    updateViews();
}

// replace the shown time step of a station (if any)
async function show (s, productName, e) {
    let prev = shown.get( s.id);
    if (prev && prev.entry === e) return;

    let viewer = await odinCesium.viewerReadyPromise;
    let layer = new Cesium.ImageryLayer( wmsProvider( s, e.layer), {
        magnificationFilter: Cesium.TextureMagnificationFilter.NEAREST, // codes can't be interpolated
        minificationFilter: Cesium.TextureMinificationFilter.NEAREST
    });
    layer.alpha = opacity;
    layer.show = isStationLayerVisible( s.id);
    viewer.imageryLayers.add( layer);

    prev = shown.get( s.id); // might have changed while waiting
    shown.set( s.id, { product: productName, entry: e, layer });
    if (prev) viewer.imageryLayers.remove( prev.layer, true);
    orderLayers(); // new layers are added on top

    updateViews();
    odinCesium.requestRender();
}

function hide (s) {
    let v = shown.get( s.id);
    if (v) {
        odinCesium.viewer.imageryLayers.remove( v.layer, true);
        shown.delete( s.id);
        updateViews();
        odinCesium.requestRender();
    }
}

function hideAll() {
    for (let s of stations.values()) hide( s);
}

function wmsProvider (s, layerName) {
    let opts = {
        url: "nexrad/wms",
        layers: layerName,
        parameters: { format: "image/png", transparent: true },
        maximumLevel: config.maximumLevel,
        enablePickFeatures: true, // used for value lookup (WMS GetFeatureInfo)
        getFeatureInfoFormats: [ new Cesium.GetFeatureInfoFormat( "json", "application/json") ]
    };
    if (s.extent) opts.rectangle = Cesium.Rectangle.fromDegrees( ...s.extent); // don't request tiles outside of the station range
    return new Cesium.WebMapServiceImageryProvider( opts);
}

function updateViews() {
    ui.updateListItems( stationView);
    Object.values( entryViews).forEach( v => ui.updateListItems( v));
    ui.updateListItems( valueView); // ages might have changed
    updateStationEntities();
    scheduleValueUpdate(); // displayed time steps might have changed
}

function toggleNearestOnTop (event) {
    isNearestOnTop = ui.isCheckBoxSelected( event.target);
    orderLayers();
}

function maxAgeChanged (event) {
    maxAge = ui.getSliderValue( event.target);
    if (isShowLatest()) showLatestOfAll();
    else if (cursorTime !== undefined) showTimeSlice( cursorTime);
}

// if isNearestOnTop, order the shown layers so that the station closest to the view center is on top. This is called
// after camera moves and when layers are added. Note that we only re-stack (raise) our own layers if their order has
// changed, which does not require tile requests
function orderLayers() {
    if (!isNearestOnTop || shown.size < 2) return;
    let viewer = odinCesium.viewer;
    let center = viewCenter( viewer);
    if (!center) return;

    let layers = viewer.imageryLayers;
    let entries = [...shown.entries()].map( ([id,v]) => {
        let s = stations.get( id);
        let d = s ? Cesium.Cartesian3.distance( center, Cesium.Cartesian3.fromDegrees( s.lon, s.lat)) : Number.MAX_VALUE;
        return { layer: v.layer, d, idx: layers.indexOf( v.layer) };
    });
    let current = [...entries].sort( (a,b) => a.idx - b.idx);  // bottom to top
    let desired = [...entries].sort( (a,b) => b.d - a.d);      // farthest at bottom, nearest on top

    if (desired.some( (e,i) => e !== current[i])) {
        desired.forEach( e => layers.raiseToTop( e.layer));
        odinCesium.requestRender();
    }
}

// ellipsoid point at the center of the canvas, or below the camera if the center does not hit the globe
function viewCenter (viewer) {
    let canvas = viewer.scene.canvas;
    let p = viewer.camera.pickEllipsoid( new Cesium.Cartesian2( canvas.clientWidth / 2, canvas.clientHeight / 2));
    if (!p) {
        let c = viewer.camera.positionCartographic;
        p = Cesium.Cartesian3.fromRadians( c.longitude, c.latitude);
    }
    return p;
}

function opacityChanged (event) {
    opacity = ui.getSliderValue( event.target);
    for (let v of shown.values()) v.layer.alpha = opacity;
    for (let ds of overviewDs.values()) setOverviewColors( ds);
    odinCesium.requestRender();
}

function showNexrad (cond) { // layer panel
    isLayerVisible = cond;
    stationDataSource.show = cond;
    for (let [id,v] of shown.entries()) v.layer.show = isStationLayerVisible( id);
    for (let ds of overviewDs.values()) ds.show = cond;
    odinCesium.requestRender();
}

/* #endregion time step display */

/* #region overview *************************************************************************************************/

function toggleOverview (event) {
    setOverview( ui.isCheckBoxSelected( overviewCb));
}

// switch between station layers and server mosaics of the active product. Station layers are kept (hidden). Turning
// the overview on enables all stations (mosaics include them) and shows the latest mosaics (if "latest showing" is set)
// or the ones at the current time. Turning it off shows the station time steps at the time of the displayed mosaics
// (if "latest showing" is not set)
function setOverview (cond) {
    if (cond === isOverview) return;
    let t = isShowLatest() ? undefined : referenceTime();
    isOverview = cond;
    ui.setCheckBox( overviewCb, cond);
    Object.values( entryViews).forEach( list => ui.clearSelectedListItem( list));

    if (cond) {
        for (let id of [...disabledStations]) { let s = stations.get( id); if (s) setStationEnabled( s, true); }
        if (isShowLatest()) showLatestMosaics(); else showMosaicsAt( t);
    } else {
        if (!isShowLatest() && t !== undefined) showTimeSlice( t);
        overviewTime = undefined;
        overviewShown.clear();
        hideAllOverviews();
    }
    for (let [id,v] of shown.entries()) v.layer.show = isStationLayerVisible( id);

    updateEntryViews();
    exitPickMode();
    scheduleValueUpdate();
    updateCursor();
    odinCesium.requestRender();
}

// the mosaics of a product of all regions (newest first)
function allMosaics (productName) {
    let ms = [];
    for (let r of regions.values()) ms.push( ...(r.mosaics[productName] || []));
    return ms.sort( (a,b) => (b.date - a.date) || a.regionLabel.localeCompare( b.regionLabel));
}

// the newest mosaic of a region product with a date <= t that is not older than maxAge (undefined if none)
function regionMosaicAt (r, productName, t) {
    let m = (r.mosaics[productName] || []).find( m => m.date <= t);
    return (m && (t - m.date) <= maxAge * 60000) ? m : undefined;
}

function newestShownMosaic() {
    let ms = [...overviewShown.values()];
    return ms.length > 0 ? ms.reduce( (a,b) => (b.date > a.date) ? b : a) : undefined;
}

// each region shows its latest mosaic
function showLatestMosaics() {
    overviewTime = undefined;
    for (let r of regions.values()) setRegionMosaic( r, (r.mosaics[activeProduct] || [])[0]);
    scheduleValueUpdate();
    updateCursor();
}

// each region shows its mosaic at time t (undefined hides all mosaics)
function showMosaicsAt (t) {
    overviewTime = t;
    for (let r of regions.values()) setRegionMosaic( r, (t !== undefined) ? regionMosaicAt( r, activeProduct, t) : undefined);
    scheduleValueUpdate();
    updateCursor();
}

// set the displayed mosaic of a region (undefined hides it)
function setRegionMosaic (r, m) {
    if (m) overviewShown.set( r.id, m); else overviewShown.delete( r.id);
    if (m && isOverview) loadOverview( r.id, m); else hideOverview( r.id);
}

// the station time step that is used in the displayed mosaic of its region: { product, entry }
function overviewStationEntry (s) {
    if (!s) return undefined;
    for (let m of overviewShown.values()) {
        let ms = m.stations.find( x => x.id === s.id);
        if (ms) {
            let e = (s.products[m.product] || []).find( e => e.date === ms.date);
            return { product: m.product, entry: e || { station: s.id, product: m.product, date: ms.date } };
        }
    }
    return undefined;
}

// load the GeoJSON of a region mosaic if it is not displayed (or loading) yet. The previous data source of the region
// is only removed once the new one is loaded (no flicker)
async function loadOverview (rid, m) {
    if (m.file === overviewFile.get( rid)) return;

    overviewFile.set( rid, m.file);
    try {
        // mosaics can be replaced by ones with the same date (and file), i.e. we always revalidate
        let response = await fetch( `${config.overviewUrl}/${m.file}`, { cache: "no-cache" });
        if (!response.ok) throw new Error( response.statusText);
        let data = await response.json();
        let ds = await Cesium.GeoJsonDataSource.load( data, { clampToGround: true });
        if (!isOverview || overviewFile.get( rid) !== m.file) return; // superseded while loading

        setOverviewColors( ds);
        ds.show = isLayerVisible;
        let prev = overviewDs.get( rid);
        overviewDs.set( rid, ds);
        overviewData.set( rid, data);
        await odinCesium.addDataSource( ds);
        if (prev) odinCesium.removeDataSource( prev);
        console.log("NEXRAD overview", m.file, ":", ds.entities.values.length, "polygons");
    } catch (err) {
        console.log("failed to load NEXRAD overview", m.file, err);
        if (overviewFile.get( rid) === m.file) overviewFile.delete( rid);
    }
    updateViews();
    odinCesium.requestRender();
}

function hideOverview (rid) {
    overviewData.delete( rid);
    let ds = overviewDs.get( rid);
    if (ds) odinCesium.removeDataSource( ds);
    overviewDs.delete( rid);
    overviewFile.delete( rid);
    odinCesium.requestRender();
}

function hideAllOverviews() {
    for (let rid of [...overviewDs.keys(), ...overviewFile.keys()]) hideOverview( rid);
}

// fill color of a band: the configured color with the highest dBZ <= the lower band bound, or the server default color
function bandColor (e) {
    let lo = e.properties && e.properties.lo ? e.properties.lo.getValue() : undefined;
    let cc = (lo !== undefined) ? (config.overviewColors || []).filter( c => c[0] <= lo).pop() : undefined;
    if (cc) return cc[1];
    return e.properties && e.properties.color ? e.properties.color.getValue() : "#00ff00";
}

// band polygons are clamped to ground (no height)
function setOverviewColors (ds) {
    for (let e of ds.entities.values) {
        if (e.polygon) {
            e.polygon.material = new Cesium.ColorMaterialProperty( Cesium.Color.fromCssColorString( bandColor( e)).withAlpha( opacity));
            e.polygon.outline = false;
        }
    }
}

// value lookup in overview mode: the reflectivity bands of the displayed mosaics at `pos` (regions don't overlap, but
// their mosaics can since mosaics cover the station ranges)
function overviewValuesAt (pos) {
    let values = [];
    for (let [rid,data] of overviewData.entries()) {
        let f = (data.features || []).find( f => f.properties && geometryContains( f.geometry, pos.lon, pos.lat));
        if (f) {
            let lo = f.properties.lo;
            let hi = f.properties.hi;
            let hasHi = (hi !== null && hi !== undefined);
            let r = regions.get( rid);
            values.push( { id: r ? util.maxString( r.label, 8) : "ovw", entry: overviewShown.get( rid), value: hasHi ? `${lo}-${hi}` : `>${lo}`,
                           product: activeProduct, dbz: lo, dbzHi: hasHi ? hi : null, isBand: true });
        }
    }
    if (values.length == 0) values.push( { id: "ovw", entry: undefined, value: "-", dbz: null });
    return values;
}

// GeoJSON (Multi)Polygon contains point (degrees). Rings are [[lon,lat],..], the first ring of a polygon is the outer one
function geometryContains (g, x, y) {
    if (!g) return false;
    let polys = (g.type === "Polygon") ? [g.coordinates] : (g.type === "MultiPolygon") ? g.coordinates : [];
    return polys.some( rings => rings.length > 0 && ringContains( rings[0], x, y) && !rings.slice(1).some( r => ringContains( r, x, y)));
}

function ringContains (ring, x, y) {
    let inside = false;
    for (let i = 0, j = ring.length - 1; i < ring.length; j = i++) {
        let [xi, yi] = ring[i], [xj, yj] = ring[j];
        if (((yi > y) !== (yj > y)) && (x < (xj - xi) * (y - yi) / (yj - yi) + xi)) inside = !inside;
    }
    return inside;
}

/* #endregion overview */

/* #region value lookup *********************************************************************************************/

function togglePickMode() {
    if (isPicking) {
        exitPickMode();
    } else if (isOverview ? overviewDs.size > 0 : displayedLayers().size > 0) {
        isPicking = true;
        ui.setElementColors( pickBtn, ui.getRootVar("--selected-data-color"), ui.getRootVar("--selection-background"));
        odinCesium.setCursor("crosshair");
    }
}

// Cesium.ImageryLayer -> { id, product, entry, layer } of shown time steps of enabled stations
function displayedLayers() {
    return new Map( [...shown.entries()].filter( ([id,v]) => !disabledStations.has( id)).map( ([id,v]) => [v.layer, { id, ...v }]));
}

function exitPickMode() {
    if (isPicking) {
        isPicking = false;
        ui.resetElementColors( pickBtn);
        odinCesium.setDefaultCursor();
    }
}

function handleKeyDown (event) {
    if (isPicking && event.key === "Escape") {
        exitPickMode();
    }
}

function handleMouseClick (event) {
    if (isPicking || (event.shiftKey && ui.isTopWindow( nexradWindow))) {
        exitPickMode(); // picks are single shot
        let pos = globePosition( event.clientX, event.clientY);
        if (pos) setPickPos( pos);
    }
}

// geographic position { lon, lat } (degrees) of a screen position on the globe (undefined if there is none)
function globePosition (x, y) {
    let viewer = odinCesium.viewer;
    let ray = viewer.camera.getPickRay( new Cesium.Cartesian2(x, y));
    let p = ray ? viewer.scene.globe.pick( ray, viewer.scene) : undefined;
    if (!p) return undefined;
    let c = Cesium.Cartographic.fromCartesian( p);
    return { lon: Cesium.Math.toDegrees( c.longitude), lat: Cesium.Math.toDegrees( c.latitude) };
}

// the pick position is permanent, i.e. its values are looked up again whenever the display changes
function setPickPos (pos) {
    pickPos = pos;
    dbzCache.clear();
    setPickEntity( pos);
    ui.clearSelectedListItem( valueView);
    updateValues();
}

function clearPick() {
    exitPickMode();
    pickPos = undefined;
    dbzCache.clear();
    setPickEntity( undefined);
    valueSeq++; // ignore pending lookups
    clearValues();
}

function setPickEntity (pos) {
    if (pickEntity) { odinCesium.viewer.entities.remove( pickEntity); pickEntity = undefined; }
    if (pos) {
        pickEntity = odinCesium.viewer.entities.add( {
            id: "nexrad.pick",
            position: Cesium.Cartesian3.fromDegrees( pos.lon, pos.lat),
            point: {
                pixelSize: 7,
                color: Cesium.Color.WHITE,
                outlineColor: Cesium.Color.BLACK,
                outlineWidth: 2,
                heightReference: Cesium.HeightReference.CLAMP_TO_GROUND,
                disableDepthTestDistance: Number.POSITIVE_INFINITY
            }
        });
    }
    odinCesium.requestRender();
}

// coalesce lookups of several display changes (e.g. time slices of all stations)
function scheduleValueUpdate() {
    if (pickPos && !valueTimer) valueTimer = setTimeout( () => { valueTimer = undefined; updateValues(); }, 200);
}

// value lookup of the displayed time steps (shown, of enabled stations) or mosaics at the pick position
async function updateValues() {
    if (!pickPos) return;
    let seq = ++valueSeq;
    let values = isOverview ? overviewValuesAt( pickPos) : await stationValuesAt( pickPos);
    if (seq === valueSeq) setValues( values);
}

async function stationValuesAt (pos) {
    let queries = [...shown.entries()]
        .filter( ([id,v]) => !disabledStations.has( id) && stationCovers( stations.get( id), pos))
        .map( async ([id,v]) => {
            let dbz = await dbzAt( v.entry.layer, pos);
            return { id, entry: v.entry, value: (dbz === null) ? "-" : util.f_1.format( dbz), product: v.product, dbz };
        });
    return Promise.all( queries);
}

function stationCovers (s, pos) {
    if (!s) return false;
    if (!s.extent) return true;
    let [w, south, e, n] = s.extent;
    return pos.lon >= w && pos.lon <= e && pos.lat >= south && pos.lat <= n;
}

// reflectivity [dBZ] of a layer at `pos` (null for nodata) through WMS GetFeatureInfo, which does not depend on
// rendering parameters (opacity) or on the view (the pick position can be outside of it). Values are cached per pick position
function dbzAt (layer, pos) {
    let p = dbzCache.get( layer);
    if (!p) {
        p = fetchDbz( layer, pos);
        dbzCache.set( layer, p);
    }
    return p;
}

async function fetchDbz (layer, pos) {
    const d = 1e-5; // a single pixel centered on pos
    let params = new URLSearchParams( {
        SERVICE: "WMS", VERSION: "1.1.1", REQUEST: "GetFeatureInfo", LAYERS: layer, QUERY_LAYERS: layer, STYLES: "",
        SRS: "EPSG:4326", BBOX: `${pos.lon - d},${pos.lat - d},${pos.lon + d},${pos.lat + d}`, WIDTH: 1, HEIGHT: 1, X: 0, Y: 0,
        FORMAT: "image/png", TRANSPARENT: "true", INFO_FORMAT: "application/json"
    });
    try {
        let response = await fetch( `nexrad/wms?${params}`);
        if (!response.ok) throw new Error( response.statusText);
        let fc = await response.json();
        let f = (fc.features || [])[0];
        let dbz = f && f.properties ? getDbz( f.properties.name) : NaN;
        return isNaN( dbz) ? null : dbz;
    } catch (err) {
        console.log("NEXRAD value lookup failed: ", layer, err);
        dbzCache.delete( layer); // retry with the next lookup
        return null;
    }
}

// the numeric reflectivity [dBZ] of a GetFeatureInfo value name (e.g. "35.5 dBZ"), NaN for nodata
function getDbz (propName) {
    return (propName === "nodata") ? NaN : parseFloat( propName.split(' ')[0]);
}

// keeps the selected station/region (if it still has a value), otherwise selects the first value
function setValues (values) {
    let sel = ui.getSelectedListItem( valueView);
    ui.setListItems( valueView, values);
    let next = (sel && values.find( v => v.id === sel.id)) || values[0];
    if (next) ui.setSelectedListItem( valueView, next); else clearRainTexts(); // selection shows the rain estimates
}

function clearValues() {
    ui.clearList(valueView);
    clearRainTexts();
}

// list selection: show the estimated rain rate and accumulation of the selected reflectivity value
function selectValue (event) {
    let v = ui.getSelectedListItem( valueView);
    if (v) showRain( v); else clearRainTexts();
}

function zrChanged (event) {
    let v = ui.getSelectedListItem( valueView);
    if (v) showRain( v);
}

function clearRainTexts() {
    ui.setVarText( rainText, "");
    ui.setVarText( accumText, "");
}

/* #endregion value lookup */

/* #region rain rate ************************************************************************************************/

function zrRelation() {
    return ui.getSelectedChoiceValue( zrChoice) || ZR_RELATIONS[0];
}

// rain rate [mm/h] of reflectivity value `dbz`
function rainRate (dbz, zr) {
    if (dbz === null || dbz < ZR_MIN_DBZ) return 0;
    let z = Math.pow( 10, Math.min( dbz, ZR_MAX_DBZ) / 10);
    return Math.pow( z / zr.a, 1 / zr.b);
}

function rateString (dbz, zr) {
    return ((dbz > ZR_MAX_DBZ) ? "≥" : "") + util.f_1.format( rainRate( dbz, zr));
}

// show the rate of the selected value and the accumulation over the time steps of its station up to the selected one
function showRain (v) {
    if (v.dbz === null || v.dbz === undefined) { clearRainTexts(); return; }
    let zr = zrRelation();
    let bound = (v.product === "cref") ? "≤" : ""; // column maximum

    if (v.dbzHi !== null && v.dbzHi !== undefined) { // overview band
        ui.setVarText( rainText, `${bound}${rateString( v.dbz, zr)}-${rateString( v.dbzHi, zr)} mm/h`);
    } else {
        let gt = v.isBand ? ">" : bound;
        let inh = util.f_2.format( rainRate( v.dbz, zr) / MM_PER_INCH);
        ui.setVarText( rainText, `${gt}${rateString( v.dbz, zr)} mm/h (${inh} in/h)`);
    }

    if (v.isBand || !v.entry) {
        ui.setVarText( accumText, ""); // mosaic bands are too coarse to integrate
    } else {
        showAccumulation( v, zr, bound);
    }
}

async function showAccumulation (v, zr, bound) {
    let s = stations.get( v.id);
    let entries = (s ? (s.products[v.product] || []) : []).filter( e => e.date <= v.entry.date).reverse(); // oldest first
    if (entries.length < 2) { ui.setVarText( accumText, ""); return; }

    let seq = valueSeq;
    let dbzs = await Promise.all( entries.map( e => dbzAt( e.layer, pickPos)));
    if (seq !== valueSeq || ui.getSelectedListItem( valueView) !== v) return; // superseded

    let mm = 0, ms = 0;
    for (let i = 1; i < entries.length; i++) { // trapezoidal integration of the rates between time steps
        let dt = entries[i].date - entries[i-1].date;
        if (dt > 0 && dt <= ACCUM_MAX_GAP) {
            mm += 0.5 * (rainRate( dbzs[i-1], zr) + rainRate( dbzs[i], zr)) * dt / 3600000;
            ms += dt;
        }
    }
    let min = Math.round( ms / 60000);
    ui.setVarText( accumText, (ms > 0) ? `Σ ${bound}${util.f_1.format( mm)} mm (${util.f_2.format( mm / MM_PER_INCH)} in) ${min}min` : "");
}

/* #endregion rain rate */

/* #region volume ***************************************************************************************************/

// volumetric reflectivity grids are computed by the server (odin_nexrad::volume) for a user defined area from the
// newest volumes of all stations in range (at the time cursor if we don't follow the latest time steps). The grid
// is retrieved as gzip compressed u8 codes (0: not observed, 1: no echo, >1: Level II reflectivity code) in
// lon (fastest), lat, height order and displayed as Cesium VoxelPrimitive with an ellipsoid shape

const VOL_NO_DATA_DBZ = -1000.0;  // display values for the no-data / below-threshold codes (always below minDbz)
const VOL_BELOW_THRESHOLD_DBZ = -999.0;

async function computeVolume() {
    if (!serverInfo.volume) { dialogs.alert("NEXRAD volumes are not available on this server"); return; }
    let area = volumeArea;
    if (!area) { dialogs.alert("please enter or pick a volume area first"); return; }
    if (isVolumePending) return;

    let name = await dialogs.prompt( "name of the volume snapshot:", "", "NEXRAD Volume");
    if (name === null) return; // cancelled
    name = name.trim();
    if (!name) { dialogs.alert("volume snapshots require a name"); return; }

    let date = (isShowLatest() || cursorTime === undefined) ? undefined : cursorTime;
    let msg = { name, bbox: [area.west, area.south, area.east, area.north] };
    if (date !== undefined) msg.date = date;

    setVolumePending( true, name);
    ws.sendWsMessage( MOD_PATH, "computeVolume", msg);
}

// pending computations are shown as a placeholder item at the top of the volume list
function setVolumePending (isPending, name=undefined) {
    let wasPending = isVolumePending;
    isVolumePending = isPending;
    pendingVolume = isPending ? { name, isPending: true } : undefined;
    if (volumeComputeBtn) ui.setButtonDisabled( volumeComputeBtn, isPending);
    if (isPending || wasPending) updateVolumeList();
}

function updateVolumeList() {
    ui.setListItems( volumeView, pendingVolume ? [pendingVolume, ...volumes] : volumes);
}

function isVolumeShown (v) {
    return shownVolumes.has( v.file) || loadingVolumes.has( v.file); // loading counts as shown (it was requested)
}

// update the list item of a volume file. List items are replaced by each "volumes" message, i.e. we have to look up
// the current one
function updateVolumeItem (file) {
    let v = volumes.find( v => v.file === file);
    if (v) ui.updateListItem( volumeView, v);
}

// { volumes: [..] } - the (shared) list of available volumes, newest first. Volumes that are not available anymore
// (purged on the server) are removed
function handleVolumes (msg) {
    volumes = msg.volumes;
    let files = new Set( volumes.map( v => v.file));
    for (let file of [...shownVolumes.keys()]) {
        if (!files.has( file)) removeVolumePrimitive( file);
    }
    updateVolumeList();
}

// the volume we requested - show it
function handleVolume (msg) {
    let v = volumes.find( v => v.file === msg.file);
    if (!v) { // in case the list update did not arrive yet
        v = msg;
        volumes = [msg, ...volumes];
    }
    setVolumePending( false); // this also updates the list
    showVolume( v);
}

async function showVolume (v) {
    if (shownVolumes.has( v.file) || loadingVolumes.has( v.file)) return;
    loadingVolumes.add( v.file);
    try {
        let response = await fetch( `${volumeConfig.url}/${v.file}`);
        if (!response.ok) throw new Error( `failed to load volume ${v.file}: ${response.status}`);
        let codes = new Uint8Array( await response.arrayBuffer());
        let n = v.nx * v.ny * v.nz;
        if (codes.length != n) throw new Error( `invalid volume size ${codes.length} (expected ${n})`);

        if (loadingVolumes.has( v.file)) { // not hidden in the meantime
            addVolumePrimitive( v, codesToDbz( codes));
        }
    } catch (e) {
        console.error( e);
        dialogs.alert( `failed to load NEXRAD volume ${v.name}`);
    }
    loadingVolumes.delete( v.file);
    updateVolumeItem( v.file);
}

function hideVolume (v) {
    loadingVolumes.delete( v.file);
    removeVolumePrimitive( v.file);
    updateVolumeItem( v.file);
}

// make the selected (transient) volume permanent - the server moves it from cache/ to data/ and sends the updated list
function saveSelectedVolume() {
    let v = ui.getSelectedListItem( volumeView);
    if (!v || v.isPending) { dialogs.alert("please select a volume first"); return; }
    if (v.permanent) { dialogs.alert(`volume ${v.name} is already saved`); return; }
    ws.sendWsMessage( MOD_PATH, "saveVolume", { file: v.file });
}

// remove the selected volume (transient or permanent) - this affects all users
async function removeSelectedVolume() {
    let v = ui.getSelectedListItem( volumeView);
    if (!v || v.isPending) { dialogs.alert("please select a volume first"); return; }
    let kind = v.permanent ? "permanent" : "transient";
    if (await dialogs.confirm( `remove ${kind} volume ${v.name} for all users?`, "Remove NEXRAD Volume", "Remove")) {
        hideVolume( v);
        ws.sendWsMessage( MOD_PATH, "removeVolume", { file: v.file });
    }
}

function hideAllVolumes() {
    loadingVolumes.clear();
    for (let file of [...shownVolumes.keys()]) removeVolumePrimitive( file);
    updateVolumeList();
}

function codesToDbz (codes) {
    let data = new Float32Array( codes.length);
    for (let i = 0; i < codes.length; i++) {
        let c = codes[i];
        data[i] = (c == 0) ? VOL_NO_DATA_DBZ : (c == 1) ? VOL_BELOW_THRESHOLD_DBZ : (c - 66) / 2;
    }
    return data;
}

function addVolumePrimitive (v, data) {
    let provider = createVolumeProvider( v, data);
    let shader = createVolumeShader();
    let primitive = new Cesium.VoxelPrimitive( { provider: provider, customShader: shader });
    primitive.stepSize = volumeConfig.stepSize;

    let sv = { primitive, shader, v, box: createVolumeBox() };
    setVolumeCut( sv);
    odinCesium.viewer.scene.primitives.add( primitive);
    shownVolumes.set( v.file, sv);
    odinCesium.requestRender();
}

// a single tile VoxelProvider for the ellipsoid shape (bounds are lon/lat in radians and height in meters)
function createVolumeProvider (msg, data) {
    return {
        shape: Cesium.VoxelShapeType.ELLIPSOID,
        minBounds: new Cesium.Cartesian3( Cesium.Math.toRadians( msg.west), Cesium.Math.toRadians( msg.south), msg.z0),
        maxBounds: new Cesium.Cartesian3( Cesium.Math.toRadians( msg.east), Cesium.Math.toRadians( msg.north), msg.z0 + msg.nz * msg.dz),
        dimensions: new Cesium.Cartesian3( msg.nx, msg.ny, msg.nz),
        names: ["dbz"],
        types: [Cesium.MetadataType.SCALAR],
        componentTypes: [Cesium.MetadataComponentType.FLOAT32],
        minimumValues: [[VOL_NO_DATA_DBZ]],
        maximumValues: [[95.0]],
        shapeTransform: Cesium.Matrix4.fromScale( Cesium.Ellipsoid.WGS84.radii), // real ellipsoid (not a sphere)
        globalTransform: Cesium.Matrix4.IDENTITY,
        availableLevels: 1,
        maximumTileCount: 1,

        requestData: function (options) {
            if (options && options.tileLevel >= 1) return Promise.reject("no volume tiles beyond level 0");
            return Promise.resolve( Cesium.VoxelContent.fromMetadataArray( [data]));
        }
    };
}

// the GLSL color ramp function for the configured dBZ color stops
function glslColorRamp() {
    let stops = volumeConfig.colors.map( ([dbz,clr]) => [dbz, Cesium.Color.fromCssColorString( clr)]);
    let f = (x) => x.toFixed(4);
    let vec = (c) => `vec3(${f(c.red)},${f(c.green)},${f(c.blue)})`;

    let s = "vec3 dbzColor (float dbz) {\n";
    s += `  if (dbz <= ${f(stops[0][0])}) return ${vec(stops[0][1])};\n`;
    for (let i = 1; i < stops.length; i++) {
        let [d0,c0] = stops[i-1];
        let [d1,c1] = stops[i];
        s += `  if (dbz <= ${f(d1)}) return mix(${vec(c0)}, ${vec(c1)}, (dbz - ${f(d0)}) / ${f(d1 - d0)});\n`;
    }
    s += `  return ${vec(stops[stops.length-1][1])};\n}\n`;
    return s;
}

function createVolumeShader() {
    return new Cesium.CustomShader({
        uniforms: {
            u_minDbz: { type: Cesium.UniformType.FLOAT, value: volumeMinDbz },
            u_opacity: { type: Cesium.UniformType.FLOAT, value: volumeOpacity },
        },
        fragmentShaderText: glslColorRamp() + `
            void fragmentMain (FragmentInput fsInput, inout czm_modelMaterial material) {
                float dbz = fsInput.metadata.dbz;
                if (dbz < u_minDbz) { // includes not observed and no-echo cells
                    material.alpha = 0.0;
                } else {
                    material.diffuse = dbzColor( dbz);
                    material.alpha = u_opacity * clamp( 0.15 + (dbz - u_minDbz) / 40.0, 0.0, 1.0);
                }
            }`
    });
}

function removeVolumePrimitive (file) {
    let sv = shownVolumes.get( file);
    if (sv) {
        odinCesium.viewer.scene.primitives.remove( sv.primitive); // this also destroys it
        sv.box.forEach( e => volumeBoxDataSource.entities.remove( e));
        shownVolumes.delete( file);
        odinCesium.requestRender();
    }
}

function toggleShowVolume (event) {
    let cb = ui.getCheckBox( event.target);
    if (cb) {
        let v = ui.getListItemOfElement( cb);
        if (v) {
            if (ui.isCheckBoxSelected( cb)) showVolume( v); else hideVolume( v);
        }
    }
}

function volumeMinDbzChanged (event) {
    volumeMinDbz = ui.getSliderValue( event.target);
    setVolumeUniform( "u_minDbz", volumeMinDbz);
}

function volumeOpacityChanged (event) {
    volumeOpacity = ui.getSliderValue( event.target);
    setVolumeUniform( "u_opacity", volumeOpacity);
}

function setVolumeUniform (name, value) {
    if (shownVolumes.size > 0) {
        shownVolumes.forEach( sv => sv.shader.setUniform( name, value));
        odinCesium.requestRender();
    }
}

// cut away volumeCutPercent of the volume from volumeCutSide. This only sets the clipping bounds of the primitive
// (in shape coordinates: lon/lat in radians, height in meters), i.e. the grid data is not re-loaded. The box wireframe
// follows the clipping bounds
function setVolumeCut (sv) {
    let v = sv.v;
    let toRad = Cesium.Math.toRadians;
    let min = new Cesium.Cartesian3( toRad( v.west), toRad( v.south), v.z0);
    let max = new Cesium.Cartesian3( toRad( v.east), toRad( v.north), v.z0 + v.nz * v.dz);
    let p = volumeCutPercent / 100;

    switch (volumeCutSide) {
        case "west":   min.x += p * (max.x - min.x); break;
        case "east":   max.x -= p * (max.x - min.x); break;
        case "south":  min.y += p * (max.y - min.y); break;
        case "north":  max.y -= p * (max.y - min.y); break;
        case "bottom": min.z += p * (max.z - min.z); break;
        case "top":    max.z -= p * (max.z - min.z); break;
    }
    sv.primitive.minClippingBounds = min;
    sv.primitive.maxClippingBounds = max;
    setVolumeBoxPositions( sv.box, min, max);
}

// the 12 edge polylines of a volume box wireframe: 4 bottom, 4 top (rhumb lines, i.e. following the constant lat/lon
// grid lines of the volume) and 4 vertical edges. Note that Cesium renders voxels after all other primitives (VOXELS
// pass, without depth test), i.e. the voxels are always blended over the box - we can't change that order
function createVolumeBox() {
    let material = Cesium.Color.fromCssColorString( volumeConfig.boxColor);
    let edges = [];
    for (let i = 0; i < 12; i++) {
        edges.push( volumeBoxDataSource.entities.add({
            polyline: {
                positions: [],
                width: volumeConfig.boxWidth,
                material: material,
                arcType: (i < 8) ? Cesium.ArcType.RHUMB : Cesium.ArcType.NONE
            }
        }));
    }
    return edges;
}

// min/max are (lon,lat [rad], height [m]) bounds
function setVolumeBoxPositions (box, min, max) {
    let corner = (x, y, z) => Cesium.Cartesian3.fromRadians( x, y, z);
    let ring = (z) => [ corner( min.x, min.y, z), corner( max.x, min.y, z), corner( max.x, max.y, z), corner( min.x, max.y, z) ];
    let bottom = ring( min.z);
    let top = ring( max.z);
    for (let i = 0; i < 4; i++) {
        let j = (i + 1) % 4;
        box[i].polyline.positions = [bottom[i], bottom[j]];
        box[i + 4].polyline.positions = [top[i], top[j]];
        box[i + 8].polyline.positions = [bottom[i], top[i]];
    }
}

function updateVolumeCuts() {
    if (shownVolumes.size > 0) {
        shownVolumes.forEach( sv => setVolumeCut( sv));
        odinCesium.requestRender();
    }
}

function toggleShowVolumeBox (event) {
    isShowVolumeBox = ui.isCheckBoxSelected( event.target);
    volumeBoxDataSource.show = isShowVolumeBox;
    odinCesium.requestRender();
}

function volumeCutSideChanged (event) {
    let side = ui.getSelectedChoiceValue( ui.getChoice( event.target));
    if (side && side !== volumeCutSide) {
        volumeCutSide = side;
        updateVolumeCuts();
    }
}

function volumeCutPercentChanged (event) {
    volumeCutPercent = ui.getSliderValue( event.target);
    updateVolumeCuts();
}

function zoomToSelectedVolume() {
    let v = ui.getSelectedListItem( volumeView);
    if (v && !v.isPending) zoomToVolumeArea( v);
}

function zoomToVolumeArea (area) {
    if (area) {
        let rect = Cesium.Rectangle.fromDegrees( area.west, area.south, area.east, area.north);
        odinCesium.zoomTo( odinCesium.viewer.camera.getRectangleCameraCoordinates( rect));
    }
}

/* #endregion volume */

/* #region websocket messages ***************************************************************************************/

function handleWsMessages (msgType, msg) {
    switch (msgType) {
        case "init": handleInit( msg); break;
        case "subscriptions": handleSubscriptions( msg); break;
        case "update": handleUpdate( msg); break;
        case "regions": handleRegions( msg); break;
        case "mosaic": handleMosaic( msg); break;
        case "volume": handleVolume( msg); break;
        case "volumes": handleVolumes( msg); break;
        case "error": handleError( msg); break;
    }
}

// { products, stations: [{id,name,kind,lat,lon,extent,configured},..], configured: [id,..], regions: [{name,stations},..],
//   defaultRegion, maxSubscriptions, maxLargeSubscriptions, mosaic } - we get this for each (re-)connect. The server
// does not have subscriptions for a new connection, i.e. we start over and send our subscriptions
function handleInit (msg) {
    serverInfo = msg;
    catalog = new Map();
    msg.stations.forEach( s => catalog.set( s.id, s));

    removeAllStations();
    regions = new Map();
    overviewShown.clear();
    hideAllOverviews();
    if (!msg.mosaic && isOverview) setOverview( false);
    setVolumePending( false);
    if (!msg.volume) handleVolumes( { volumes: [] }); // otherwise the server sends the list after the init message

    currentRegion = undefined;
    updateRegionChoice();
    ui.setListItems( stationView, []);
    updateEntryViews();
    catalogFilterChanged(); // regions might have changed
    updateCursor();

    sendInitialSubscriptions();
}

// { stations: [{id,..,products:[{name,entries:[{date,layer},..]},..]},..], all: [id,..] } - reply to subscribe and
// unsubscribe requests: the newly subscribed stations with their time steps and the ids of all subscribed stations
function handleSubscriptions (msg) {
    let selectedId = selectedStation ? selectedStation.id : undefined;
    let all = new Set( msg.all);

    for (let s of [...stations.values()]) { if (!all.has( s.id)) removeStation( s); }
    msg.stations.forEach( st => addStation( st));
    for (let id of all) { // should not happen, but don't lose subscriptions
        if (!stations.has( id) && catalog.has( id)) addStation( catalog.get( id));
    }

    currentRegion = matchingRegion();
    pendingRegion = undefined;
    if (!isRejected) storeSubscriptions();
    isRejected = false;

    ui.setListItems( stationView, [...stations.values()].sort( (a,b) => a.id.localeCompare( b.id)));
    let s = stations.get( selectedId);
    if (s) ui.setSelectedListItem( stationView, s);
    updateEntryViews();
    refreshCatalogDisplay();

    if (isShowLatest()) showLatestOfAll();
    else if (cursorTime !== undefined) showTimeSlice( cursorTime);
    else updateCursor();
    odinCesium.requestRender();
}

// { station, added: [{product,date,layer},..], removed: [layer,..] }
function handleUpdate (msg) {
    let s = stations.get( msg.station);
    if (!s) return;

    for (let p in s.products) s.products[p] = s.products[p].filter( e => !msg.removed.includes( e.layer));
    msg.added.forEach( a => {
        let es = s.products[a.product] || (s.products[a.product] = []);
        es.push( { station: s.id, product: a.product, date: a.date, layer: a.layer });
        es.sort( (a,b) => b.date - a.date); // newest first
    });
    updateEntryViews();

    let v = shown.get( s.id);
    if (isShowLatest()) {
        showLatestOfAll(); // the new time step might move the cursor
    } else if (v && msg.removed.includes( v.entry.layer)) {
        hide( s);
    }

    updateViews();
    odinCesium.requestRender();
}

// { regions: [{id,label,stations,mosaics:[mosaic,..]},..] } - the mosaic regions of our subscribed stations (sent when
// they change). Regions that are not in the list anymore are dropped
function handleRegions (msg) {
    let prev = regions;
    regions = new Map();
    msg.regions.forEach( mr => {
        let r = { id: mr.id, label: mr.label, stations: mr.stations, mosaics: {} };
        (mr.mosaics || []).forEach( m => addMosaic( r, m));
        regions.set( r.id, r);
    });
    for (let rid of prev.keys()) {
        if (!regions.has( rid)) { overviewShown.delete( rid); hideOverview( rid); }
    }

    if (isOverview) {
        if (isShowLatest()) showLatestMosaics();
        else if (overviewTime !== undefined) showMosaicsAt( overviewTime);
    }
    updateEntryViews();
    updateCursor();
}

// { region, product, date, file, stations: [{id,date},..], removed: [date,..] } - a new mosaic of a region and the dates
// of the ones it replaced. A mosaic with the same date as a previous one replaces it (and its file). We only load the
// GeoJSON if it is displayed
function handleMosaic (msg) {
    let r = regions.get( msg.region);
    if (!r) return;

    let prevShown = overviewShown.get( r.id);
    let m = addMosaic( r, msg);

    if (isOverview && m.product === activeProduct) {
        let next = isShowLatest() ? (r.mosaics[activeProduct] || [])[0]
                 : (overviewTime !== undefined) ? regionMosaicAt( r, activeProduct, overviewTime) : undefined;
        if (next && prevShown && next.date === prevShown.date) overviewFile.delete( r.id); // force reload of replaced file
        if (next || (prevShown && msg.removed.includes( prevShown.date))) setRegionMosaic( r, next);
        updateCursor();
    }
    updateEntryViews();
    updateViews();
}

// add a mosaic to the (newest first) list of its region product, replacing one with the same date and dropping removed ones
function addMosaic (r, msg) {
    let m = { isMosaic: true, region: r.id, regionLabel: r.label, product: msg.product, date: msg.date, file: msg.file, stations: msg.stations };
    let removed = msg.removed || [];
    let list = (r.mosaics[m.product] || []).filter( x => x.date !== m.date && !removed.includes( x.date));
    list.push( m);
    list.sort( (a,b) => b.date - a.date);
    r.mosaics[m.product] = list;
    return m;
}

// { msg } - rejected requests (e.g. subscription limits). The server also sends our unchanged subscriptions
function handleError (msg) {
    console.warn("NEXRAD server error: ", msg.msg);
    if (isVolumePending) setVolumePending( false);
    isRejected = true;
    pendingRegion = undefined;
    dialogs.alert( msg.msg);
}

/* #endregion websocket messages */
