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

// client module for odin_lookout: explicitly subscribed cameras (list, globe entities, images, viewpoint tracking and
// on-demand viewsheds) and on-demand queries of available (catalog) cameras within an area

import { config } from "./odin_lookout_config.js";

import * as main from "../odin_server/main.js";
import * as util from "../odin_server/ui_util.js";
import * as data from "../odin_server/ui_data.js";
import * as ui from "../odin_server/ui.js";
import * as dialogs from "../odin_server/ui_dialogs.js";
import * as wnd from "../odin_server/ui_windows.js";
import * as ws from "../odin_server/ws.js";
import * as odinCesium from "../odin_cesium/odin_cesium.js";

const MOD_PATH = "odin_lookout::lookout_service::LookoutService";

const SUBS_KEY = "odin_lookout.subscriptions";   // localStorage key for dynamic subscriptions
const UNSUBS_KEY = "odin_lookout.unsubscribed";  // localStorage key for unsubscribed pre-configured cameras

ws.addWsHandler( MOD_PATH, handleWsMessages);

/* #region types ***************************************************************************************/

const KIND_SYMBOLS = { ptz: "⚪︎", static: "◻︎", airborne: "△", ground: "◇" }; // ⚪︎○◻︎△◇  ⚫︎●,◼︎,▲,◆,

function isMobileKind (kind) { return kind == "airborne" || kind == "ground"; }

// display attributes (symbols, distance display conditions) for camera kind (fall back to ptz for unknown kinds)
function kindAttrs (kind) { return config.kinds[kind] || config.kinds.ptz; }

class CameraAssets {
    constructor(symbol, fov) {
        this.symbol = symbol;
        this.fov = fov;
    }
}

// the client side representation of a subscribed camera. Note that cameras can move, i.e. position can change
class CameraEntry {
    constructor (camera) {
        this.key = camera.key;    // "<source>/<id>"
        this.source = camera.source;
        this.id = camera.id;
        this.kind = camera.kind;
        this.name = camera.name;
        this.label = camera.name;
        this.provider = camera.provider;
        this.configured = camera.configured || false;
        this.online = camera.online;

        this.position = camera.position; // { lon, lat, alt }
        this.pos = toCartesian3( camera.pos);
        this.maxFov = camera.maxFov;
        this.setLocalAttributes( camera);

        this.data = data.CircularBuffer.fromArray( camera.data ? camera.data : [], config.maxHistory);
        this.vsh = { status: undefined, url: undefined, show: false, dataSource: undefined, loadedUrl: undefined };

        this.assets = new CameraAssets( this.createSymbolEntity(), null);
    }

    setLocalAttributes (camera) {
        this.heightAboveGround = (camera.heightAboveGround !== undefined) ? camera.heightAboveGround : 10;
        this.tiltOffset = camera.tiltOffset || 0;
    }

    latestData () {
        return (this.data.length == 0) ? null : this.data.last();
    }

    latestDateString() {
        let d = this.latestData();
        return d ? util.toLocalMDHMSString(d.date) : "-";
    }

    color () {
        if (!this.online) return config.offlineColor;
        if (isMobileKind(this.kind)) return config.mobileColor;
        if (this.kind == "static") return config.staticColor;
        return config.color;
    }

    createSymbolEntity () {
        let clr = this.color();
        let d = this.latestData();
        let azimut = d ? d.azimut : 0;
        let ka = kindAttrs( this.kind);

        let entity = new Cesium.Entity({
            id: "lookout:" + this.key,
            position: this.pos,
            billboard: {
                image: ka.symbol,
                distanceDisplayCondition: ka.billboardDC,
                color: clr,
                heightReference: isMobileKind(this.kind) ? Cesium.HeightReference.NONE : Cesium.HeightReference.CLAMP_TO_GROUND,
                disableDepthTestDistance: Number.MAX_SAFE_INTEGER,
                alignedAxis: Cesium.Cartesian3.UNIT_Z,
                rotation: util.toRadians( 360 - azimut)
            },
            label: {
                text: this.label,
                horizontalOrigin: Cesium.HorizontalOrigin.LEFT,
                verticalOrigin: Cesium.VerticalOrigin.TOP,
                font: config.labelFont,
                fillColor: clr,
                showBackground: true,
                backgroundColor: config.labelBackground,
                backgroundPadding: new Cesium.Cartesian2( 3,3),
                pixelOffset: config.labelOffset,
                distanceDisplayCondition: ka.labelDC,
                heightReference: isMobileKind(this.kind) ? Cesium.HeightReference.NONE : Cesium.HeightReference.CLAMP_TO_GROUND,
                disableDepthTestDistance: Number.MAX_SAFE_INTEGER,
            },
            point: {
                pixelSize: config.pointSize,
                color: clr,
                outlineColor: config.pointOutlineColor,
                outlineWidth: config.pointOutlineWidth,
                distanceDisplayCondition: ka.pointDC,
            }
        });
        entity._uiCameraEntry = this; // backlink for selection

        cameraDataSource.entities.add(entity);
        return entity;
    }

    addFovEntity (d) {
        this.removeFovEntity(); // there can only be one
        if (!d.fovAngle) return null;

        let pos = this.pos;
        let pi2 = Math.PI/2;
        let hprFov = new Cesium.HeadingPitchRoll( util.toRadians( d.azimut) - pi2, 0, 0);
        let a2 = d.fovAngle / 2.0;
        let dist = d.fovDist || config.viewTrack.maxDist;

        let entity = new Cesium.Entity({
            position: pos,
            orientation: Cesium.Transforms.headingPitchRollQuaternion( pos, hprFov),
            ellipsoid: {
                radii: new Cesium.Cartesian3( dist, dist, dist),
                innerRadii: new Cesium.Cartesian3(10.0, 10.0, 10.0),
                minimumClock: util.toRadians(-a2),
                maximumClock: util.toRadians(a2),
                minimumCone: pi2,
                maximumCone: pi2,
                material: config.fov.color,
                outline: true,
                outlineColor: config.fov.outlineColor,
                outlineWidth: 1,
                distanceDisplayCondition: config.fov.dc,
                zIndex: 1,
            }
        });

        this.assets.fov = entity;
        this.fovData = d;
        cameraDataSource.entities.add(entity);
        return entity;
    }

    removeFovEntity () {
        if (this.assets.fov) {
            cameraDataSource.entities.remove(this.assets.fov);
            this.assets.fov = null;
        }
        this.fovData = null;
    }

    removeAssets () {
        this.removeFovEntity();
        if (this.assets.symbol) cameraDataSource.entities.remove( this.assets.symbol);
        this.assets.symbol = null;
        removeViewshedDataSource( this);
    }

    // camera has not been updated for more than config.maxAlertAge seconds
    isInactive () {
        let d = this.latestData();
        return (!d || (Date.now() - d.date) > config.maxAlertAge * 1000);
    }

    removeSymbolEntityLabel () {
        if (this.assets.symbol) this.assets.symbol.label = null;
    }

    replaceSymbolEntityLabel (newLabel) {
        if (this.assets.symbol && this.assets.symbol.label) this.assets.symbol.label.text = newLabel;
    }

    // merge a camera object from a subscription or update message (data contains only new states for updates)
    update (camera) {
        if (camera.data) camera.data.forEach( d => this.data.push(d));
        this.maxFov = camera.maxFov;
        this.setLocalAttributes( camera);

        if (camera.online !== this.online) {
            this.online = camera.online;
            this.updateSymbolColor();
        }

        if (camera.name && camera.name !== this.name) {
            this.name = camera.name;
            this.label = camera.name;
            this.replaceSymbolEntityLabel( this.label);
        }

        if (!samePosition( this.position, camera.position)) { // camera has moved
            this.position = camera.position;
            this.pos = toCartesian3( camera.pos);
            if (this.assets.symbol) this.assets.symbol.position = this.pos;
            this.removeFovEntity(); // no longer valid
        }

        let d = this.latestData();
        if (d && this.assets.symbol) {
            this.assets.symbol.billboard.rotation = util.toRadians( 360 - d.azimut);
        }
    }

    updateSymbolColor () {
        let s = this.assets.symbol;
        if (s) {
            let clr = this.color();
            s.billboard.color = clr;
            s.point.color = clr;
            if (s.label) s.label.fillColor = clr;
        }
    }
}

function toCartesian3 (p) {
    return new Cesium.Cartesian3( p.x, p.y, p.z);
}

function samePosition (p1, p2) {
    return p2 && (p1.lon == p2.lon) && (p1.lat == p2.lat) && (p1.alt == p2.alt);
}

/* #endregion types */

/* #region initialization ******************************************************************************/

var cameraEntries = new Map(); // key -> CameraEntry (subscribed cameras)
var catalog = new Map();       // key -> catalog info of last camera query
var catalogTotal = 0;          // number of available cameras in area (might be more than catalog.size)

var dynamicSubs = loadKeySet( SUBS_KEY);   // keys of cameras we subscribed to (persisted)
var unsubscribed = loadKeySet( UNSUBS_KEY); // keys of pre-configured cameras we unsubscribed (persisted)

var cameraView = undefined;
var selectedCameraEntry = null;
var dataView = undefined;
var snapshotTree = undefined; // tree of stored snapshots (`$ODIN_ROOT/data/odin_lookout/snapshot/..`)
var catalogView = undefined;
var catalogInfoText = undefined;
var showCatalogCb = undefined;

var showLatestCb = undefined;
var latestImage = undefined; // { ce, data, window, pending } of the image window that is automatically shown in "show latest" mode
var showFovCb = undefined;
var latestFovEntry = undefined;

var area = undefined;        // GeoRect of catalog query area
var areaAsset = undefined;
var catalogFilter = () => true;
var namePattern = undefined;  // glob pattern of the "filter" field (to look up cameras from the whole catalog if there is no area)
var queriedPattern = undefined; // the namePattern of the last area-less catalog query
var serverInfo = { maxSubscriptions: undefined, hasDem: false };

const TRACK_WIDTHS = [1, 1.5, 2, 3, 4, 5];
const RANGE_WIDTHS = [2, 3, 4, 6, 8, 10];
const VSH_ALPHAS = [0.1, 0.2, 0.25, 0.3, 0.4, 0.5, 0.6];

var render = {
    trackColor: config.viewTrack.color,
    trackWidth: config.viewTrack.width,
    rangeColor: config.viewTrack.rangeColor,
    rangeWidth: config.viewTrack.rangeWidth,
    vshColor: config.vsh.color,
    vshAlpha: config.vsh.alpha
};

createIcon();
createWindow();

var cameraDataSource = odinCesium.createDataSource("lookout", config.layer.show);
var catalogDataSource = odinCesium.createDataSource("lookout-catalog", false);

initCameraView();
initDataView();
snapshotTree.setColumns();
initCatalogView();
initLayerParameters();

odinCesium.setEntitySelectionHandler( entitySelection);
odinCesium.initLayerPanel("lookout", config, showLookout);

setInterval( () => ui.updateListItems( cameraView), 60000); // update inactive status of cameras
console.log("odin_lookout initialized");

/* #endregion initialization */

function createIcon() {
    return ui.Icon("./asset/odin_lookout/lookout.svg", (e)=> ui.toggleWindow(e,'lookout'), "lookout cameras");
}

// initial expanded state of panel `name` (configured in `config.panels`)
function panelExpanded (name, defaultValue) {
    let v = config.panels ? config.panels[name] : undefined;
    return (v === undefined) ? defaultValue : v;
}

function createWindow() {
    return ui.Window("Lookout Cameras", "lookout", "./asset/odin_lookout/lookout.svg")(
        ui.LayerPanel("lookout"),

        ui.Panel("subscribed cameras", panelExpanded("subscribedCameras", true)) (
            (cameraView = ui.List("lookout.cameras", 10, selectCameraEntry, null, null, zoomToCamera)),
            ui.RowContainer()(
                ui.Button("release", unsubscribeSelected),
                ui.Button("zoom", zoomToSelectedCamera),
                ui.HorizontalSpacer(1),
                ui.Button("clear", clearShownAssets),
                ui.Button("release all", unsubscribeAll)
            )
        ),
        ui.Panel("data", panelExpanded("data", true))(
            (dataView = ui.List( "lookout.data", 6, null, null, null, dataViewDoubleClicked)),
            ui.RowContainer("start")(
                (showLatestCb = ui.CheckBox("show latest", toggleShowLatest, "lookout.showLatest", false)),
                ui.HorizontalSpacer(1),
                (showFovCb = ui.CheckBox("show fov", toggleShowFovMode, "lookout.showFov", false))
            )
        ),
        ui.Panel("snapshots", panelExpanded("snapshots", false))(
            (snapshotTree = createSnapshotTree()).element
        ),
        ui.Panel("available cameras", false, "lookout.catalogPanel",
                 (showCatalogCb = ui.CheckBox("show", toggleShowCatalog, "lookout.showCatalog", false)))(
            ui.GeoRectEntryGroup("lookout.bounds", {
                width: "16rem",
                pick: (setValue) => odinCesium.enterGeoRect( setValue),
                extraButtons: [ { label: "view", action: viewRect } ],
                keySuggestion: "rect/",
                onChange: (rect) => { if (rect) setArea(rect); else clearArea(); },
                zoom: zoomToArea
            }),
            ui.RowContainer()(
                ui.TextInput("filter", "lookout.filter", "12rem", { placeHolder: "name or key glob pattern", changeAction: catalogFilterChanged }),
                ui.HorizontalSpacer(0.5),
                ui.CheckBox("ptz", catalogFilterChanged, "lookout.filter.ptz", true),
                ui.CheckBox("static", catalogFilterChanged, "lookout.filter.static", true),
                ui.CheckBox("mobile", catalogFilterChanged, "lookout.filter.mobile", true),
                ui.CheckBox("online", catalogFilterChanged, "lookout.filter.online", false)
            ),
            (catalogView = ui.List("lookout.catalog", 10, selectCatalogInfo, null, null, zoomToCatalogInfo)),
            ui.RowContainer()(
                (catalogInfoText = ui.VarText("", "lookout.catalog-info")),
                ui.HorizontalSpacer(0.5),
                ui.Button("sub all", subscribeListed),
                ui.Button("release all", unsubscribeListed)
            )
        ),
        ui.Panel("layer parameters", false)(
            ui.RowContainer()(
                ui.Label("track", null, "4rem"),
                ui.ColorField("color", "lookout.track.color", true, "2rem", { changeAction: trackColorChanged }),
                ui.Choice("width", "lookout.track.width", trackWidthChanged, "3rem"),
                ui.HorizontalSpacer(0.5),
                ui.ColorField("range", "lookout.range.color", true, "2rem", { changeAction: rangeColorChanged }),
                ui.Choice("width", "lookout.range.width", rangeWidthChanged, "3rem")
            ),
            ui.RowContainer()(
                ui.Label("viewshed", null, "4rem"),
                ui.ColorField("color", "lookout.vsh.color", true, "2rem", { changeAction: vshColorChanged }),
                ui.Choice("alpha", "lookout.vsh.alpha", vshAlphaChanged, "3rem")
            ),
            ui.Button("reset", resetLayerParameters)
        )
    );
}

/* #region subscriptions ********************************************************************************/

function loadKeySet (storageKey) {
    try {
        let s = localStorage.getItem( storageKey);
        return new Set( s ? JSON.parse(s) : []);
    } catch (e) {
        return new Set();
    }
}

function storeKeySet (storageKey, set) {
    try { localStorage.setItem( storageKey, JSON.stringify([...set])); } catch (e) {}
}

function subscribe (keys) {
    if (keys.length > 0) {
        keys.forEach( k => { unsubscribed.delete(k); dynamicSubs.add(k); });
        storeKeySet( SUBS_KEY, dynamicSubs);
        storeKeySet( UNSUBS_KEY, unsubscribed);
        ws.sendWsMessage( MOD_PATH, "subscribe", { keys });
    }
}

function unsubscribe (keys) {
    if (keys.length > 0) {
        for (let key of keys) {
            let ce = cameraEntries.get( key);
            if (ce) {
                if (ce.configured) unsubscribed.add( key);
                if (Object.is( ce, selectedCameraEntry)) clearSelectedCamera();
                ce.removeAssets();
                cameraEntries.delete( key);
            }
            dynamicSubs.delete( key);
        }
        storeKeySet( SUBS_KEY, dynamicSubs);
        storeKeySet( UNSUBS_KEY, unsubscribed);
        ws.sendWsMessage( MOD_PATH, "unsubscribe", { keys });

        setCameraViewItems();
        refreshCatalogDisplay(); // subscription marks
        odinCesium.requestRender();
    }
}

function isSubscribed (key) {
    return cameraEntries.has( key);
}

function unsubscribeSelected() {
    if (selectedCameraEntry) unsubscribe( [selectedCameraEntry.key]);
}

// unsubscribe all currently subscribed cameras (configured cameras stay unsubscribed for this browser, as with "release")
function unsubscribeAll() {
    unsubscribe( [...cameraEntries.keys()]);
}

// release all shown assets of subscribed cameras (image windows incl. "show latest", fov entities, viewsheds and view
// tracks) without changing subscriptions
function clearShownAssets() {
    setShowLatest( false);
    closeExplicitImages();
    clearViewTrack();

    for (const ce of cameraEntries.values()) {
        ce.removeFovEntity();
        if (ce.vsh.show) {
            ce.vsh.show = false;
            if (ce.vsh.dataSource) ce.vsh.dataSource.show = false;
            ws.sendWsMessage( MOD_PATH, "releaseViewshed", { key: ce.key });
        }
    }
    latestFovEntry = undefined;

    ui.updateListItems( cameraView);
    ui.updateListItems( dataView);
    odinCesium.requestRender();
}

function clearSelectedCamera() {
    closeLatestImage();
    selectedCameraEntry = null;
    ui.clearList( dataView);
}

/* #endregion subscriptions */

/* #region layer parameters *****************************************************************************/

function initLayerParameters() {
    ui.setField( ui.getField("lookout.track.color"), render.trackColor.toCssHexString());
    ui.setChoiceItems( "lookout.track.width", TRACK_WIDTHS, closestIndex( TRACK_WIDTHS, render.trackWidth));
    ui.setField( ui.getField("lookout.range.color"), render.rangeColor.toCssHexString());
    ui.setChoiceItems( "lookout.range.width", RANGE_WIDTHS, closestIndex( RANGE_WIDTHS, render.rangeWidth));
    ui.setField( ui.getField("lookout.vsh.color"), render.vshColor.toCssHexString());
    ui.setChoiceItems( "lookout.vsh.alpha", VSH_ALPHAS, closestIndex( VSH_ALPHAS, render.vshAlpha));
}

function resetLayerParameters() {
    render.trackColor = config.viewTrack.color;
    render.trackWidth = config.viewTrack.width;
    render.rangeColor = config.viewTrack.rangeColor;
    render.rangeWidth = config.viewTrack.rangeWidth;
    render.vshColor = config.vsh.color;
    render.vshAlpha = config.vsh.alpha;

    initLayerParameters();
    updateViewTrackRendering();
    updateViewshedRendering();
}

function closestIndex (values, v) {
    let idx = 0;
    values.forEach( (x,i) => { if (Math.abs(x - v) < Math.abs(values[idx] - v)) idx = i; });
    return idx;
}

function selectedChoiceNumber (event) {
    return Number( ui.getSelectedChoiceValue( ui.getChoice(event.target)));
}

function trackColorChanged (event) {
    let clrSpec = event.target.value;
    if (clrSpec) { render.trackColor = Cesium.Color.fromCssColorString(clrSpec); updateViewTrackRendering(); }
}

function trackWidthChanged (event) {
    render.trackWidth = selectedChoiceNumber(event);
    updateViewTrackRendering();
}

function rangeColorChanged (event) {
    let clrSpec = event.target.value;
    if (clrSpec) { render.rangeColor = Cesium.Color.fromCssColorString(clrSpec); updateViewTrackRendering(); }
}

function rangeWidthChanged (event) {
    render.rangeWidth = selectedChoiceNumber(event);
    updateViewTrackRendering();
}

function vshColorChanged (event) {
    let clrSpec = event.target.value;
    if (clrSpec) { render.vshColor = Cesium.Color.fromCssColorString(clrSpec); updateViewshedRendering(); }
}

function vshAlphaChanged (event) {
    render.vshAlpha = selectedChoiceNumber(event);
    updateViewshedRendering();
}

function vshMaterial() {
    return render.vshColor.withAlpha( render.vshAlpha);
}

function updateViewshedRendering() {
    let material = vshMaterial();
    for (const ce of cameraEntries.values()) {
        let ds = ce.vsh.dataSource;
        if (ds) {
            for (const e of ds.entities.values) {
                if (e.polygon) e.polygon.material = material;
            }
        }
    }
    odinCesium.requestRender();
}

/* #endregion layer parameters */

/* #region subscribed camera list ***********************************************************************/

function initCameraView() {
    let view = ui.getList("lookout.cameras");
    if (view) {
        ui.setListItemDisplayColumns(view, ["fit", "header"], [
            { name: "", tip: "camera type", width: "1.5rem", attrs: [], map: e => KIND_SYMBOLS[e.kind] || "?" },
            { name: "name", width: "13.5rem", attrs: ["alignLeft"], map: e => util.maxString( e.name, 24) },
            ui.listItemSpacerColumn(0.5),
            { name: "vsh", tip: "show viewshed (computed on demand)", width: "2.2rem", attrs: [], map: e => viewshedColumn(e) },
            { name: "stat", tip: "offline or not updated within max alert age", width: "1.8rem", attrs:["alignRight"], map: e => !e.online ? "⊘" : (e.isInactive() ? "🔺" : "✓") },
            { name: "data", tip: "number of data points", width: "2.5rem", attrs: ["fixed", "alignRight"], map: e => e.data.length },
            ui.listItemSpacerColumn(1.0),
            { name: "last report", width: "8.5rem", attrs: ["fixed", "alignRight"], map: e => e.latestDateString() }
        ]);
    }
}

function viewshedColumn (ce) {
    if (ce.vsh.status == "computing") return "⏳";
    return ui.createCheckBox( ce.vsh.show, toggleShowViewshed);
}

function initDataView() {
    let view = ui.getList("lookout.data");
    if (view) {
        ui.setListItemDisplayColumns(view, ["fit", "header"], [
            { name: "", tip: "fire/smoke detection", width: "1.5rem", attrs: [], map: e => e.alert ? config.annotation.alertSymbol : "" },
            { name: "show", tip: "show image", width: "3rem", attrs: [], map: e => ui.createCheckBox(e.window || e.loading, toggleShowImage) },
            { name: "fov", tip: "show fov", width: "3rem", attrs: [], map: e => ui.createCheckBox(isFovShown(e), toggleShowFov) },
            ui.listItemSpacerColumn(0.5),
            { name: "dir", tip: "camera direction", width: "2.5rem", attrs: ["fixed", "alignRight"], map: e => util.f_0.format( e.azimut) },
            { name: "zoom", tip: "zoom factor (magnification, only for PTZ cameras)", width: "3rem", attrs: ["fixed", "alignRight"], map: e => (e.zoom !== undefined) ? util.f_1.format( e.zoom) : "-" },
            { name: "fov", tip: "horizontal field of view", width: "3rem", attrs: ["fixed", "alignRight"], map: e => e.fovAngle ? util.f_1.format( e.fovAngle) : "-" },
            ui.listItemSpacerColumn(0.5),
            { name: "ann", tip: "annotations: label rectangles (◳) and/or attributes (✎)", width: "2.5rem", attrs: [], map: e => annotationColumn(e) },
            { name: "date", width: "9rem", attrs: ["fixed", "alignRight"], map: e => util.toLocalMDHMSString(e.date) }
        ]);
    }
}

function setCameraViewItems() {
    let cameraList = [...cameraEntries.values()].sort( sortByName);
    ui.setListItems( cameraView, cameraList);
    if (selectedCameraEntry) ui.setSelectedListItem( cameraView, selectedCameraEntry);
}

function sortByName (a,b) {
    if (a.name < b.name) return -1;
    else if (a.name > b.name) return 1;
    else return 0;
}

function deDuplicateCameraEntries() {
    for (let ce of cameraEntries.values()) ce.isGroup = false;

    for (let ce of cameraEntries.values()) {
        if (!ce.isGroup && !isMobileKind(ce.kind)) {
            let ces = Array.from(cameraEntries.values()).filter( (o) => samePos(ce.pos,o.pos)).sort( sortByName);
            if (ces.length > 1) {
                let lbl = ces[0].name;
                let last = lbl.charAt( lbl.length-1);
                ces[0].replaceSymbolEntityLabel(((last > "0" && last <= "9") ? lbl.substring(0,lbl.length-1).trim() : lbl));
                ces[0].isGroup = true;
                for (let i=1; i<ces.length; i++) {
                    ces[i].removeSymbolEntityLabel();
                    ces[i].isGroup = true;
                }
            }
        }
    }
}

function samePos (pos1, pos2) {
    return (pos1.x == pos2.x) && (pos1.y == pos2.y) && (pos1.z == pos2.z);
}

function selectCameraEntry(event) {
    let ce = event.detail.curSelection;
    if (ce) {
        selectedCameraEntry = ce;
        ui.setListItems( dataView, ce.data.toReversed());
        showLatestImage();
    }
}

function zoomToCamera (event) {
    let lv = ui.getList(event);
    if (lv) {
        let ce = ui.getSelectedListItem(lv);
        if (ce) zoomToEntry( ce);
    }
}

function zoomToSelectedCamera() {
    if (selectedCameraEntry) zoomToEntry( selectedCameraEntry);
}

function zoomToEntry (ce) {
    let p = ce.position;
    let height = isMobileKind(ce.kind) ? Math.max( (p.alt || 0) + 5000, config.zoomHeight) : config.zoomHeight;
    odinCesium.zoomTo( Cesium.Cartographic.toCartesian( Cesium.Cartographic.fromDegrees( p.lon, p.lat, height)));
    if (ce.assets.symbol) odinCesium.setSelectedEntity( ce.assets.symbol);
}

// globe -> lists
function entitySelection() {
    let sel = odinCesium.getSelectedEntity();
    if (sel) {
        if (sel._uiCameraEntry) {
            if (!Object.is( sel._uiCameraEntry, selectedCameraEntry)) ui.setSelectedListItem( cameraView, sel._uiCameraEntry);
        } else if (sel._uiCatalogInfo) {
            ui.setSelectedListItem( catalogView, sel._uiCatalogInfo);
        }
    }
}

function showLookout (cond) {
    cameraDataSource.show = cond;
    catalogDataSource.show = cond && isShowCatalog();
    updateViewshedVisibility();
    odinCesium.requestRender();
}

/* #endregion subscribed camera list */

/* #region images ***************************************************************************************/

function imageUri (d) {
    return "./lookout-data/" + d.image;
}

async function toggleShowImage(event) {
    let cb = ui.getCheckBox(event.target);
    if (cb) {
        let d = ui.getListItemOfElement(cb);
        if (d) {
            if (d.window) { // the close action resets d.window. Closing modified windows has to be confirmed
                if (!(await d.window.close())) ui.updateListItems( dataView); // not closed - restore checkbox
            } else if (d.loading) { // unchecked while loading annotations
                d.loading = false;
                ui.setCheckBox(cb, false);
            } else if (d.image) {
                showImage( d, event.clientX + 10, event.clientY + 10);
            } else {
                ui.setCheckBox(cb, false);
            }
        }
    }
}

// dataView double click is a shortcut for checking the "show" checkbox of the clicked item (or raising its window if already shown)
function dataViewDoubleClicked(event) {
    if (ui.getCheckBox(event.target)) return; // clicks on the checkbox itself are handled by toggleShowImage

    let d = ui.getListItemOfElement(event.target);
    if (d) {
        if (d.window) {
            d.window.raise();
        } else if (d.image && !d.loading) {
            showImage( d, event.clientX + 10, event.clientY + 10);
            ui.updateListItems( dataView); // show loading state in checkbox
        }
    }
}

// open an AnnotationImageWindow for data item d (which has an image and no window yet)
function showImage (d, x, y) {
    if (isShowLatest()) setShowLatest(false); // explicit image selection disables "show latest" mode

    let ce = selectedCameraEntry;
    d.loading = true;
    setTimeout( async () => { // otherwise the mouseUp will put the focus back on dataView
        let ann = await loadAnnotations( d);
        if (!d.loading) return; // unchecked while loading
        d.loading = false;
        let w = createImageWindow( ce, d, ann,
            () => { d.window = null; ui.updateListItems( dataView); clearViewTrack(); }, // list items might have been re-created
            x, y,
            (pos) => trackViewpoint( ce, d, pos),
            (data) => saveAnnotation( ce, d, data));
        d.window = w;
        ui.updateListItems( dataView); // list items might have been re-created while loading
    }, 0);
}

function isShowLatest() {
    return ui.isCheckBoxSelected( showLatestCb);
}

function setShowLatest (cond) {
    ui.setCheckBox( showLatestCb, cond);
    if (!cond) closeLatestImage();
}

function toggleShowLatest (event) {
    let cb = ui.getCheckBox(event.target);
    if (cb) {
        if (ui.isCheckBoxSelected(cb)) {
            closeExplicitImages( true); // keep windows with unsaved changes
            showLatestImage();
        } else {
            closeLatestImage();
        }
    }
}

async function showLatestImage() {
    await showLatestImageWindow();
    updateLatestFov();
}

// show the latest image of the selected camera. The current "show latest" window is re-used if it has no unsaved
// changes (labels, attributes), otherwise it is detached (becomes the explicit window of its image so that the user
// can continue to edit it) and a new window is spawned below it
async function showLatestImageWindow() {
    if (!isShowLatest() || !selectedCameraEntry) return;

    let ce = selectedCameraEntry;
    let d = ce.latestData();
    if (!d || !d.image) return;
    if (latestImage && (Object.is( latestImage.data, d) || Object.is( latestImage.pending, d))) return; // already showing/loading
    if (latestImage && !latestImage.window) return; // window is still being created (it catches up once it is shown)

    let edited = undefined; // the detached window that is currently edited
    if (latestImage && latestImage.window.isModified()) edited = detachLatestImage();

    if (latestImage) { // re-use window
        let li = latestImage;
        li.pending = d;
        let ann = await loadAnnotations( d);
        if (!Object.is( latestImage, li) || !Object.is( li.pending, d)) return; // closed or superseded while loading
        li.pending = undefined;

        if (li.window.isModified()) { // user started to edit while we were loading
            detachLatestImage();
            return showLatestImageWindow();
        }

        let w = li.window;
        w.setImage( imageUri(d), imageTitle(ce, d));
        w.setRects( ann.rects);
        w.setAttributes( ann.attributes);
        li.ce = ce;
        li.data = d;

    } else { // spawn new window
        let x, y;
        let r = ui.getWindowRect("lookout");
        if (r) { x = r.right + 10; y = r.top; }

        let li = { ce, data: undefined, window: undefined, pending: d }; // li.ce/data change when the window is re-used
        latestImage = li;
        let ann = await loadAnnotations( d);
        if (!Object.is( latestImage, li)) return; // "show latest" turned off while loading

        let w = createImageWindow( ce, d, ann, () => imageWindowClosed( li), x, y,
            (pos) => trackViewpoint( li.ce, li.data, pos),
            (data) => saveAnnotation( li.ce, li.data, data),
            edited);
        li.window = w;
        li.data = d;
        li.pending = undefined;

        if (!Object.is( ce.latestData(), d)) showLatestImage(); // new data arrived while loading
    }
}

// the current "show latest" window has unsaved changes and should not be re-used or closed automatically - turn it
// into the explicit window of its image. Returns the detached window
function detachLatestImage() {
    let li = latestImage;
    latestImage = undefined;
    li.detached = true; // li.ce/data don't change anymore
    if (li.data) li.data.window = li.window;
    ui.updateListItems( dataView);
    return li.window;
}

// create an annotation image window for camera data `d` with loaded annotations `ann` ({rects, attributes}). If `below`
// is set the new window is shown below it
function createImageWindow (ce, d, ann, closeAction, x, y, trackAction, saveAction, below=undefined) {
    let ca = config.annotation;
    return new wnd.AnnotationImageWindow(
        imageTitle(ce, d), null, closeAction, imageUri(d), "",
        {
            trackAction,
            rects: ann.rects,
            attributes: ann.attributes,
            attributesPlaceholder: attributesTemplate,
            attributesHeight: ca.attributesHeight,
            saveAction,
            cutAction: (req) => showSnapshotWindow( d.image, req), // cuts of cached images are stored as dataset snapshots
            showBelow: below
        },
        config.imageWidth, config.imageHeight, x, y
    );
}

// close the "show latest" window unless it has unsaved changes, in which case it is detached (kept open)
function closeLatestImage() {
    if (latestImage) {
        let w = latestImage.window;
        if (w && w.isModified()) {
            detachLatestImage();
        } else {
            latestImage = undefined;
            if (w) w.close(); // might still be loading
        }
        updateLatestFov();
    }
}

// close action of windows that were created as "show latest" windows (they might have been detached since)
function imageWindowClosed (li) {
    clearViewTrack();
    if (li.data && Object.is( li.data.window, li.window)) li.data.window = null; // detached
    if (Object.is( latestImage, li)) {
        latestImage = undefined;
        ui.setCheckBox( showLatestCb, false);
        updateLatestFov();
    }
    ui.updateListItems( dataView);
}

// close explicit image windows. If `keepModified` is set windows with unsaved changes stay open, otherwise closing them
// has to be confirmed (one at a time). The close actions of the windows reset the respective `d.window`
async function closeExplicitImages (keepModified=false) {
    let windows = [];
    for (let ce of cameraEntries.values()) {
        ce.data.forEach( (d) => { if (d.window && !(keepModified && d.window.isModified())) windows.push( d.window); });
    }
    for (let w of windows) await w.close();
    ui.updateListItems( dataView);
}

function imageTitle (ce, d) {
    if (ce) return `${ce.label} -- ${util.toLocalMDHMSString(d.date)} -- ${d.azimut}°`;
}

/* #region annotations ***********************************************************************************/

// label rectangles of images are stored on the server alongside the (cached) image as <img-basename>.txt (YOLO format),
// attributes as <img-basename>.yaml. Saving an annotation first stores it in the cache (which is broadcast to all
// clients) and then opens (or raises) the snapshot window through which the user can copy the image together with its
// annotation files to a server side dataset (`snapshot/<dataset-path>/<filename>.*`). The snapshot window is non-modal
// and refers to the last saved image, i.e. it can be kept open while annotating several images

var attributesTemplate = undefined; // placeholder text for attributes (loaded from config.annotation.attributesTemplate)
var snapshotPaths = { root: "snapshot", maxDepth: 2, paths: [] }; // dataset paths of the server ("paths" message)
var snapshotWindow = undefined; // the SnapshotWindow to copy annotated images to datasets
var snapshotImage = undefined;  // the image (camera data `image` reference) the snapshot window refers to
var snapshotCut = undefined;    // the cut request ({rect, suffix, data}, see ui_windows.SaveableImg) of snapshotImage
loadAttributesTemplate();

async function loadAttributesTemplate() {
    let url = config.annotation.attributesTemplate;
    if (url) {
        try {
            let response = await fetch( url);
            if (!response.ok) throw new Error(`HTTP ${response.status}`);
            attributesTemplate = await response.text();
        } catch (e) {
            console.warn(`cannot load attributes template ${url}: ${e}`);
        }
    }
}

function annotationColumn (d) {
    let ca = config.annotation;
    return (d.labels ? ca.labelsSymbol : "") + (d.attributes ? ca.attributesSymbol : "");
}

// "<source>/<file>.jpg" -> "<source>/<file>"
function imageBasePath (image) {
    let i = image.lastIndexOf(".");
    return (i > image.lastIndexOf("/")) ? image.substring(0, i) : image;
}

// the file name of an image (without source dir)
function imageFileName (image) {
    return image.substring( image.lastIndexOf("/") + 1);
}

// the file name of an image without source dir and extension
function imageStem (image) {
    return imageFileName( imageBasePath( image));
}

// load existing annotations of camera data `d`. Resolves to { rects, attributes } (undefined if there are none)
async function loadAnnotations (d) {
    let ann = { rects: undefined, attributes: undefined };
    if (d.image && (d.labels || d.attributes)) {
        let base = "./lookout-data/" + imageBasePath( d.image);
        let getText = async (url) => {
            try {
                let response = await fetch( url, { cache: "no-cache" });
                return response.ok ? await response.text() : undefined;
            } catch (e) { return undefined; }
        };
        let [labels, attributes] = await Promise.all([
            d.labels ? getText( base + ".txt") : undefined,
            d.attributes ? getText( base + ".yaml") : undefined
        ]);
        if (labels) ann.rects = wnd.parseYoloLabels( labels);
        ann.attributes = attributes;
    }
    return ann;
}

async function postJson (url, data) {
    let response = await fetch( url, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(data) });
    if (!response.ok) throw new Error( `${response.status} ${await response.text()}`);
    return await response.json();
}

// save action of image windows: store annotations in the server cache, then optionally copy the image with its
// annotation files to a dataset
async function saveAnnotation (ce, d, data) {
    if (!d || !d.image) return false;
    try {
        let res = await postJson( "./lookout-annotation", { image: d.image, rects: data.rects || [], attributes: data.attributes || "" });
        setAnnotationStatus( res.image, res.labels, res.attributes); // don't wait for the broadcast
    } catch (e) {
        dialogs.alert( `failed to store annotation: ${e.message}`);
        return false; // window keeps its modified state
    }

    showSnapshotWindow( d.image);
}

//--- snapshot window (copy annotated images or cuts of them to datasets)

// open or raise the snapshot window for `image`. Without copying the annotation is only kept in the cache. If `cut` is
// set (the cut request of an image window, see ui_windows.SaveableImg) only the cut area is stored (with the annotation
// of the window at the time of the cut), the suggested filename is the image stem plus the cut suffix
function showSnapshotWindow (image, cut=undefined) {
    // title and action label differ between copy and cut windows (closing resets snapshotCut)
    if (snapshotWindow && snapshotWindow.isOpen() && (!!snapshotCut !== !!cut)) snapshotWindow.close();
    snapshotImage = image;
    snapshotCut = cut;
    let filename = imageStem( image) + (cut ? cut.suffix : "");

    if (snapshotWindow && snapshotWindow.isOpen()) {
        snapshotWindow.setFilename( filename);
        snapshotWindow.raise();
    } else {
        snapshotWindow = new wnd.SnapshotWindow( cut ? "Cut to Dataset" : "Copy to Dataset", "lookout.snapshot", {
            root: snapshotPaths.root,
            paths: snapshotPaths.paths,
            maxDepth: snapshotPaths.maxDepth,
            filename,
            actionLabel: cut ? "store cut" : "copy",
            action: copySnapshot,
            addPath: (path) => wnd.addSnapshotPath( MOD_PATH, snapshotPaths.root, path),
            removePath: (path) => snapshotTree.requestRemovePath( path),
            countFiles: (path) => snapshotTree.countFiles( path),
            validateFilename: (path, filename) => snapshotTree.hasFile( `${path}/${filename}`) ? "file exists" : null,
            closeAction: () => { snapshotWindow = undefined; snapshotCut = undefined; }
        });
    }
}

// action of the snapshot window: copy the image with its annotation files (or store the cut area of it with the
// annotation of the cut request). Existing snapshots are never replaced (other users might have annotated them), the
// server rejects them with 409. Stored cuts are opened in their own window
async function copySnapshot (path, filename, w) {
    if (!snapshotImage) return;
    let c = snapshotCut;
    let req = { image: snapshotImage, path, filename };
    if (c) req.cut = { rect: c.rect, rects: c.data.rects, attributes: c.data.attributes };

    w.setActionMsg( c ? "storing cut.." : "copying..");
    try {
        let entry = await postJson( "./lookout-snapshot", req);
        console.log( c ? "stored cut in dataset: " : "copied annotated image to dataset: ", entry.file);
        snapshotTree.updateEntry( entry); // don't wait for the broadcast
        snapshotTree.selectFile(entry.file);
        let r = ui.getWindowRect("lookout.snapshot");
        w.close();
        if (c) snapshotTree.openImageWindow( entry, r ? r.left : undefined, r ? r.top : undefined);
    } catch (e) {
        dialogs.alert( `failed to ${c ? "store cut" : "copy to dataset"}: ${e.message}`, c ? "Cut to Dataset" : "Copy to Dataset");
    } finally {
        w.clearActionMsg();
    }
}

// dataset paths of the server (sent on connection and when paths are added)
function handlePathsMsg (msg) {
    snapshotPaths = { root: msg.root, maxDepth: msg.maxDepth, paths: msg.paths || [] };
    snapshotTree.setPaths( msg);
    if (snapshotWindow) snapshotWindow.setPaths( snapshotPaths.paths, snapshotPaths.maxDepth);
}

// update annotation status of all camera data with `image`
function setAnnotationStatus (image, labels, attributes) {
    let changed = false;
    for (const ce of cameraEntries.values()) {
        ce.data.forEach( (d) => {
            if (d.image === image && (!!d.labels !== labels || !!d.attributes !== attributes)) {
                d.labels = labels;
                d.attributes = attributes;
                changed = true;
            }
        });
    }
    if (changed) ui.updateListItems( dataView);
}

// broadcast by the server if annotations of an image have been changed (by any client)
function handleAnnotationMsg (msg) {
    setAnnotationStatus( msg.image, msg.labels, msg.attributes);
}

/* #endregion annotations */

/* #region stored snapshots *****************************************************************************/

// the "snapshots" panel shows the tree of dataset paths and stored snapshot images (`$ODIN_ROOT/data/odin_lookout/
// snapshot/<dataset-path>/<filename>.*`), see `ui_windows.SnapshotTree`. Double clicking a snapshot opens an
// AnnotationImageWindow on it (saving changes the annotation files of the stored snapshot, not the cache), double
// clicking a directory opens its attributes window (`<dir>/_dir.yaml`). Snapshots and dataset paths can be removed
// with the context menu of the tree

function createSnapshotTree() {
    return new wnd.SnapshotTree( "lookout.snapshots", {
        service: MOD_PATH,
        mapName: mapSnapshotNodeName,
        width: "32rem",
        rows: config.snapshotRows || 8,
        annotationUrl: "./lookout-snapshot-annotation",
        removeUrl: "./lookout-snapshot-remove",
        enhanceUrl: "./lookout-snapshot-enhance",
        cutUrl: "./lookout-snapshot-cut",
        labelsSymbol: config.annotation.labelsSymbol,
        attributesSymbol: config.annotation.attributesSymbol,
        dirAttributesTemplate: config.annotation.dirAttributesTemplate,
        dirAttributesHeight: config.annotation.attributesHeight,
        onChange: () => { if (snapshotWindow) snapshotWindow.update(); }, // filename might exist now
        createImageWindow: (entry, wopts) => new wnd.AnnotationImageWindow( // no viewpoint tracking (no camera info)
            entry.file, null, wopts.closeAction, "./" + entry.url, "",
            {
                rects: wopts.rects,
                attributes: wopts.attributes,
                attributesPlaceholder: attributesTemplate,
                attributesHeight: config.annotation.attributesHeight,
                saveAction: wopts.saveAction,
                imageEnhancements: wopts.imageEnhancements,
                imageEnhanceAction: wopts.imageEnhanceAction,
                cutAction: wopts.cutAction,
                nextCutSuffix: wopts.nextCutSuffix
            },
            config.imageWidth, config.imageHeight, wopts.x, wopts.y
        )
    });
}

const DTG_RE = /(.+__)(\d\d\d\d-\d\d-\d\d)-(\d\d)(\d\d)(\d\d)(__.+)/;
const DEG_RE = /(.+__)(\d{1,3})deg(__.+)?/;

// this assumes a <camera>__<dtg>__<zoom>__<azimuth>.* filename
// note that users might chose other filenames so this should make an effort to not interfere
// it especially should leave dir names untouched (other than swapping the group separator)
function mapSnapshotNodeName(s) {
    s = s.replace(DTG_RE, "$1$2 $3:$4:$5$6");
    s = s.replace(DEG_RE, "$1$2°$3");
    return s.replaceAll("__", "・");
}

/* #endregion stored snapshots */

function isShowFov() {
    return ui.isCheckBoxSelected( showFovCb);
}

function toggleShowFovMode (event) {
    updateLatestFov();
}

function updateLatestFov() {
    let ce = (isShowFov() && latestImage && latestImage.data) ? latestImage.ce : undefined;

    if (latestFovEntry && !Object.is( latestFovEntry, ce)) {
        latestFovEntry.removeFovEntity();
        latestFovEntry = undefined;
    }
    if (ce) {
        if (!Object.is( ce.fovData, latestImage.data)) ce.addFovEntity( latestImage.data);
        latestFovEntry = ce;
    }

    ui.updateListItems( dataView);
    odinCesium.requestRender();
}

function isFovShown (d) {
    return selectedCameraEntry ? Object.is( selectedCameraEntry.fovData, d) : false;
}

function toggleShowFov (event) {
    let cb = ui.getCheckBox(event.target);
    if (cb) {
        let d = ui.getListItemOfElement(cb);
        if (d && selectedCameraEntry) {
            if (ui.isCheckBoxSelected(cb)) {
                selectedCameraEntry.addFovEntity(d);
            } else {
                selectedCameraEntry.removeFovEntity();
            }
            ui.updateListItems( dataView);
        }
        odinCesium.requestRender();
    }
}

/* #endregion images */

/* #region viewsheds ************************************************************************************/

// viewsheds are computed on demand by the server. The first time a "vsh" checkbox is checked we send a requestViewshed,
// and the server responds (immediately or once computed) with viewshed status messages. Unchecking sends a
// releaseViewshed, which stops re-computations for mobile cameras

function toggleShowViewshed (event) {
    let cb = ui.getCheckBox(event.target);
    if (cb) {
        let ce = ui.getListItemOfElement(cb);
        if (ce) {
            let show = ui.isCheckBoxSelected(cb);
            ce.vsh.show = show;
            if (show) {
                if (ce.vsh.status == "available" && ce.vsh.url && (!isMobileKind(ce.kind) || ce.vsh.url == ce.vsh.loadedUrl)) {
                    showViewshedDataSource( ce);
                }
                ws.sendWsMessage( MOD_PATH, "requestViewshed", { key: ce.key }); // server sends current status
            } else {
                if (ce.vsh.dataSource) ce.vsh.dataSource.show = false;
                ws.sendWsMessage( MOD_PATH, "releaseViewshed", { key: ce.key });
                odinCesium.requestRender();
            }
        }
    }
}

function handleViewshedMsg (msg) {
    let ce = cameraEntries.get( msg.key);
    if (ce) {
        ce.vsh.status = msg.status;
        if (msg.status == "available") {
            ce.vsh.url = msg.url;
            if (ce.vsh.show) showViewshedDataSource( ce);
        } else if (msg.status == "unavailable") {
            console.log(`no viewshed for ${msg.key}: ${msg.reason}`);
            ce.vsh.show = false;
        }
        ui.updateListItem( cameraView, ce);
    }
}

async function showViewshedDataSource (ce) {
    let vsh = ce.vsh;
    if (vsh.dataSource && vsh.loadedUrl == vsh.url) {
        vsh.dataSource.show = vsh.show && cameraDataSource.show;
        odinCesium.requestRender();
        return;
    }

    let url = vsh.url;
    try {
        let response = await fetch( "./" + url);
        if (!response.ok) throw new Error(`HTTP ${response.status}`);
        let geojson = await response.json();

        let ds = await Cesium.GeoJsonDataSource.load( geojson, { clampToGround: true }); // no polygon height (terrain draped)
        for (const e of ds.entities.values) {
            if (e.polygon) {
                e.polygon.material = vshMaterial();
                e.polygon.outline = false;
            }
        }

        if (!cameraEntries.has( ce.key) || vsh.url != url) return; // outdated
        removeViewshedDataSource( ce);
        vsh.dataSource = ds;
        vsh.loadedUrl = url;
        ds.show = vsh.show && cameraDataSource.show;
        odinCesium.addDataSource( ds);
        odinCesium.requestRender();

    } catch (e) {
        console.log(`failed to load viewshed ${url}: ${e}`);
        vsh.show = false;
        ui.updateListItem( cameraView, ce);
    }
}

function removeViewshedDataSource (ce) {
    if (ce.vsh.dataSource) {
        odinCesium.viewer.dataSources.remove( ce.vsh.dataSource, true);
        ce.vsh.dataSource = undefined;
        ce.vsh.loadedUrl = undefined;
    }
}

function updateViewshedVisibility() {
    for (const ce of cameraEntries.values()) {
        if (ce.vsh.dataSource) ce.vsh.dataSource.show = ce.vsh.show && cameraDataSource.show;
    }
}

/* #endregion viewsheds */

/* #region available cameras (catalog) ******************************************************************/

function initCatalogView() {
    let view = ui.getList("lookout.catalog");
    if (view) {
        ui.setListItemDisplayColumns(view, ["fit", "header"], [
            { name: "sub", tip: "subscribe camera", width: "2.2rem", attrs: [], map: e => ui.createCheckBox( isSubscribed(e.key), toggleSubscription) },
            { name: "", tip: "camera type", width: "1.5rem", attrs: [], map: e => KIND_SYMBOLS[e.kind] || "?" },
            { name: "name", width: "15rem", attrs: ["alignLeft"], map: e => util.maxString( e.name, 26) },
            { name: "provider", width: "6rem", attrs: ["alignLeft", "small"], map: e => util.maxString( e.provider || "", 10) },
            { name: "stat", tip: "online status", width: "1.8rem", attrs: ["alignRight"], map: e => e.online ? "✓" : "⊘" }
        ]);
    }
}

function isShowCatalog() {
    return ui.isCheckBoxSelected( showCatalogCb);
}

function toggleShowCatalog (event) {
    if (event) event.stopPropagation(); // the checkbox is in the panel header - don't also expand/collapse the panel
    if (isShowCatalog()) {
        catalogDataSource.show = cameraDataSource.show;
        queryCatalog();
    } else {
        queriedPattern = undefined;
        ws.sendWsMessage( MOD_PATH, "unwatchCameras", {});
        catalog.clear();
        catalogTotal = 0;
        refreshCatalogDisplay();
        catalogDataSource.show = false;
        odinCesium.requestRender();
    }
}

// query (and watch for changes of) available cameras in the current area. Without area we look up the cameras of the
// whole catalog that match the name/key pattern of the "filter" field. We don't query without area and pattern since
// the global catalog can contain many thousands of cameras
function queryCatalog() {
    if (!isShowCatalog()) return;

    if (area) {
        queriedPattern = undefined;
        ui.setVarText( catalogInfoText, "querying..");
        ws.sendWsMessage( MOD_PATH, "queryCameras", { bbox: area, watch: true });
    } else if (namePattern) {
        queriedPattern = namePattern;
        ui.setVarText( catalogInfoText, "querying..");
        ws.sendWsMessage( MOD_PATH, "queryCameras", { pattern: namePattern, watch: true });
    } else {
        queriedPattern = undefined;
        ws.sendWsMessage( MOD_PATH, "unwatchCameras", {});
        catalog.clear();
        catalogTotal = 0;
        refreshCatalogDisplay();
        ui.setVarText( catalogInfoText, "select area or enter name filter");
    }
}

function handleCamerasMsg (msg) {
    catalog.clear();
    msg.cameras.forEach( c => catalog.set( c.key, c));
    catalogTotal = msg.total;
    refreshCatalogDisplay();
}

function handleCatalogChangesMsg (msg) {
    if (!isShowCatalog()) return;
    msg.added.forEach( c => { catalog.set( c.key, c); catalogTotal++; });
    msg.changed.forEach( c => catalog.set( c.key, c));
    msg.removed.forEach( key => { if (catalog.delete( key)) catalogTotal--; });
    refreshCatalogDisplay();
}

function filteredCatalog() {
    return [...catalog.values()].filter( catalogFilter).sort( sortByName);
}

function refreshCatalogDisplay() {
    let list = filteredCatalog();
    let sel = ui.getSelectedListItem( catalogView);

    ui.setListItems( catalogView, list.slice( 0, config.catalog.maxListed));
    if (sel && catalog.has( sel.key)) ui.setSelectedListItem( catalogView, catalog.get( sel.key));

    let shown = Math.min( list.length, config.catalog.maxListed);
    let info = (catalog.size > 0 || catalogTotal > 0) ? `${shown} of ${list.length} matching, ${catalogTotal} ${area ? "in area" : "with name"}` : "";
    if (catalogTotal > catalog.size) info += ` (query limited to ${catalog.size})`;
    ui.setVarText( catalogInfoText, info);

    updateCatalogEntities( list);
}

function updateCatalogEntities (list) {
    catalogDataSource.entities.suspendEvents();
    catalogDataSource.entities.removeAll();
    if (isShowCatalog()) {
        let n = Math.min( list.length, config.catalog.maxShown);
        for (let i=0; i<n; i++) {
            let c = list[i];
            let clr = isSubscribed(c.key) ? config.catalog.subscribedColor : (c.online ? config.catalog.color : config.catalog.offlineColor);
            let ka = kindAttrs( c.kind);
            // NOTE - the point must not be clamped to ground: Cesium renders clamped points as billboards, and since an
            // EntityCluster only has one billboard per entity the point would replace our billboard (incl. its DC)
            let e = new Cesium.Entity({
                id: "lookout-catalog:" + c.key,
                position: Cesium.Cartesian3.fromDegrees( c.lon, c.lat, c.alt || 0),
                billboard: {
                    image: ka.available,
                    color: clr,
                    distanceDisplayCondition: ka.billboardDC,
                    heightReference: Cesium.HeightReference.CLAMP_TO_GROUND,
                    disableDepthTestDistance: Number.POSITIVE_INFINITY
                },
                point: {
                    pixelSize: config.catalog.pointSize,
                    color: clr,
                    outlineColor: config.catalog.outlineColor,
                    outlineWidth: 1,
                    distanceDisplayCondition: ka.pointDC,
                    disableDepthTestDistance: Number.POSITIVE_INFINITY
                },
                description: `${c.name} (${c.key}, ${c.kind}${c.provider ? ", " + c.provider : ""})`
            });
            e._uiCatalogInfo = c;
            catalogDataSource.entities.add( e);
        }
    }
    catalogDataSource.entities.resumeEvents();
    odinCesium.requestRender();
}

function toggleSubscription (event) {
    let cb = ui.getCheckBox(event.target);
    if (cb) {
        let info = ui.getListItemOfElement(cb);
        if (info) {
            if (ui.isCheckBoxSelected(cb)) {
                if (serverInfo.maxSubscriptions && cameraEntries.size >= serverInfo.maxSubscriptions) {
                    dialogs.alert(`max number of subscriptions (${serverInfo.maxSubscriptions}) reached`);
                    ui.setCheckBox( cb, false);
                } else {
                    subscribe( [info.key]);
                }
            } else {
                unsubscribe( [info.key]);
            }
        }
    }
}

// the catalog cameras that are currently listed (matching the filter)
function listedCatalogInfos() {
    return filteredCatalog().slice( 0, config.catalog.maxListed);
}

// subscribe all listed cameras. This is atomic - if it would exceed the max number of subscriptions nothing is subscribed
function subscribeListed() {
    let keys = listedCatalogInfos().map( c => c.key).filter( k => !isSubscribed(k));
    if (keys.length == 0) return;

    if (serverInfo.maxSubscriptions && cameraEntries.size + keys.length > serverInfo.maxSubscriptions) {
        dialogs.alert(`subscribing ${keys.length} listed cameras would exceed max number of subscriptions (${serverInfo.maxSubscriptions}, ${cameraEntries.size} in use)`);
    } else {
        subscribe( keys);
    }
}

// release subscriptions of all listed cameras (other subscriptions are kept)
function unsubscribeListed() {
    unsubscribe( listedCatalogInfos().map( c => c.key).filter( isSubscribed));
}

function selectCatalogInfo (event) {
    let info = event.detail.curSelection;
    if (info) {
        let e = catalogDataSource.entities.getById( "lookout-catalog:" + info.key);
        if (e) odinCesium.setSelectedEntity( e);
    }
}

function zoomToCatalogInfo (event) {
    let info = ui.getSelectedListItem( catalogView);
    if (info) {
        odinCesium.zoomTo( Cesium.Cartographic.toCartesian( Cesium.Cartographic.fromDegrees( info.lon, info.lat, config.zoomHeight)));
    }
}

//--- catalog filter (glob pattern on name and key, camera types, online status). With an area this filters the
// cameras of the area query, without area the pattern is used to look up cameras from the whole catalog

function catalogFilterChanged (event) {
    let pattern = ui.getFieldValue( ui.getField("lookout.filter"));
    pattern = pattern ? pattern.trim() : "";
    namePattern = (pattern.length > 0 && pattern != "*") ? "*" + pattern + "*" : undefined; // substring match
    let re = undefined;
    if (namePattern) {
        try {
            re = new RegExp( util.glob2regexp( namePattern).source, "i"); // case insensitive
        } catch (e) {
            ui.setVarText( catalogInfoText, `invalid filter pattern '${pattern}'`);
            return; // keep the current filter and catalog
        }
    }

    let ptz = ui.isCheckBoxSelected( ui.getCheckBox("lookout.filter.ptz"));
    let stat = ui.isCheckBoxSelected( ui.getCheckBox("lookout.filter.static"));
    let mobile = ui.isCheckBoxSelected( ui.getCheckBox("lookout.filter.mobile"));
    let onlineOnly = ui.isCheckBoxSelected( ui.getCheckBox("lookout.filter.online"));

    catalogFilter = (c) => {
        if (c.kind == "ptz" && !ptz) return false;
        if (c.kind == "static" && !stat) return false;
        if (isMobileKind(c.kind) && !mobile) return false;
        if (onlineOnly && !c.online) return false;
        return !re || re.test( c.name) || re.test( c.key);
    };

    if (!area && namePattern != queriedPattern) { // name lookup from whole catalog
        if (namePattern && !isShowCatalog()) { // like setting an area this implies we want to see available cameras
            ui.setCheckBox( showCatalogCb, true);
            catalogDataSource.show = cameraDataSource.show;
        }
        queryCatalog();
    } else {
        refreshCatalogDisplay();
    }
}

//--- area selection (interactive, from text input, current view or shared GeoRect items)

function clearArea() {
    area = undefined;
    if (areaAsset) {
        odinCesium.removeEntity(areaAsset);
        areaAsset = undefined;
    }
    catalog.clear();
    catalogTotal = 0;
    refreshCatalogDisplay();
    queryCatalog(); // name lookup if there is a filter pattern, otherwise just unwatch
}

// the GeoRect of the current view (if the globe is visible)
function viewRect () {
    let r = odinCesium.viewer.camera.computeViewRectangle( odinCesium.viewer.scene.globe.ellipsoid);
    return r ? new main.GeoRect( util.toDegrees(r.west), util.toDegrees(r.south), util.toDegrees(r.east), util.toDegrees(r.north)) : null;
}

function setArea (rect) {
    area = { west: rect.west, south: rect.south, east: rect.east, north: rect.north };
    ui.setGeoEntryValue("lookout.bounds", area); // in case it was set programmatically

    if (areaAsset) odinCesium.removeEntity(areaAsset);
    areaAsset = new Cesium.Entity({
        polyline: {
            positions: odinCesium.cartesian3ArrayFromDegreesRect(rect),
            clampToGround: true,
            width: 1,
            material: config.catalog.color
        },
        selectable: false
    });
    odinCesium.addEntity(areaAsset);

    if (!isShowCatalog()) { // setting an area implies we want to see available cameras
        ui.setCheckBox( showCatalogCb, true);
        catalogDataSource.show = cameraDataSource.show;
    }
    queryCatalog();
}

function zoomToArea (area) {
    if (area) {
        let rect = Cesium.Rectangle.fromDegrees( area.west, area.south, area.east, area.north);
        odinCesium.zoomTo( odinCesium.viewer.camera.getRectangleCameraCoordinates(rect));
    }
}

/* #endregion available cameras (catalog) */

/* #region websock handlers *****************************************************************************/

function handleWsMessages(msgType, msg) {
    switch (msgType) {
        case "init": handleInitMsg(msg); break;
        case "subscribed": handleSubscribedMsg(msg); break;
        case "update": handleUpdateMsg(msg); break;
        case "cameras": handleCamerasMsg(msg); break;
        case "catalogChanges": handleCatalogChangesMsg(msg); break;
        case "viewshed": handleViewshedMsg(msg); break;
        case "annotation": handleAnnotationMsg(msg); break;
        case "paths": handlePathsMsg(msg); break;
        case "snapshots": snapshotTree.setEnhancements(msg.enhancements); snapshotTree.setEntries(msg.snapshots); break;
        case "snapshot": snapshotTree.updateEntry(msg); break;
        case "snapshotRemoved": snapshotTree.removeFile(msg.file); break;
        case "snapshotPathRemoved": snapshotTree.removePath(msg.path); break;
        case "error": handleErrorMsg(msg); break;
    }
}

// we get this for each new connection (before pre-configured cameras are subscribed), i.e. we have to reset all state
// and re-send our own (persisted) subscriptions
function handleInitMsg (msg) {
    serverInfo = { maxSubscriptions: msg.maxSubscriptions, hasDem: msg.hasDem };

    clearSelectedCamera();
    for (let ce of cameraEntries.values()) ce.removeAssets();
    cameraEntries.clear();
    cameraDataSource.entities.removeAll();
    setCameraViewItems();

    if (dynamicSubs.size > 0) ws.sendWsMessage( MOD_PATH, "subscribe", { keys: [...dynamicSubs] });
    queryCatalog(); // re-establish catalog watch
}

// subscribed cameras (with their history if the server already has it)
function handleSubscribedMsg (msg) {
    let unsubs = [];
    msg.cameras.forEach( (camera) => {
        if (camera.configured && unsubscribed.has( camera.key)) { // user unsubscribed this pre-configured camera before
            unsubs.push( camera.key);
            return;
        }
        let ce = cameraEntries.get( camera.key);
        if (ce) {
            ce.update( camera);
        } else {
            ce = new CameraEntry( camera);
            cameraEntries.set( ce.key, ce);
        }
    });
    if (unsubs.length > 0) ws.sendWsMessage( MOD_PATH, "unsubscribe", { keys: unsubs });

    deDuplicateCameraEntries();
    setCameraViewItems();
    refreshCatalogDisplay(); // subscription marks
    odinCesium.requestRender();
}

// changes contain the same camera objects as subscriptions, but data only contains the new state
function handleUpdateMsg (msg) {
    msg.changes.forEach( (camera) => {
        let ce = cameraEntries.get( camera.key);
        if (ce) {
            ce.update( camera);
            ui.updateListItem( cameraView, ce);

            if (Object.is( selectedCameraEntry, ce)) {
                ui.setListItems( dataView, ce.data.toReversed());
                showLatestImage();
            }
        }
    });
    odinCesium.requestRender();
}

function handleErrorMsg (msg) {
    console.warn("lookout server error: ", msg.msg);
    if (msg.msg.startsWith("max number of subscriptions")) dialogs.alert( msg.msg);
}

/* #endregion websock handlers */

/* #region viewpoint tracking **************************************************************************/

// image windows report tracked (relative) image positions, which we turn into a bearing line from the camera position
// and - for cameras that report their tilt - a terrain intersection range for pitch +- config.viewTrack.pitchUncertainty

var viewTrack = undefined;  // { bearing, range, hit, angle } Cesium entities
var viewTrackSeq = 0;       // to discard outdated (async) terrain intersection results
var viewTrackTimer = undefined;

function trackViewpoint (ce, d, pos) {
    if (!pos || !ce || !d || !d.fovAngle) {
        clearViewTrack();
        return;
    }

    let hfov = d.fovAngle;
    let bearing = (d.azimut + util.toDegrees( Math.atan( pos.x * Math.tan( util.toRadians( hfov/2)))) + 360) % 360;
    let p0 = ce.position;
    let p1 = destination( p0.lon, p0.lat, bearing, config.viewTrack.maxDist);

    ensureViewTrack();
    viewTrack.bearing.polyline.positions = Cesium.Cartesian3.fromDegreesArray([ p0.lon, p0.lat, p1.lon, p1.lat ]);
    viewTrack.bearing.show = true;
    viewTrack.angle.position = Cesium.Cartesian3.fromDegrees( p0.lon, p0.lat);
    viewTrack.angle.label.text = viewAngleText( bearing);
    viewTrack.angle.show = true;
    viewTrack.range.show = false;
    viewTrack.hit.show = false;
    odinCesium.requestRender();

    let seq = ++viewTrackSeq;
    if (viewTrackTimer) clearTimeout( viewTrackTimer);
    if (d.tilt !== undefined) {
        viewTrackTimer = setTimeout( () => {
            computeViewRange( seq, ce, d, pos, bearing).catch( (err) => console.log("view range computation failed: ", err));
        }, pos.isFrozen ? 0 : config.viewTrack.delay);
    } else {
        viewTrack.hit.position = Cesium.Cartesian3.fromDegrees( p1.lon, p1.lat);
        viewTrack.hit.label.text = "no camera tilt data";
        viewTrack.hit.show = true;
    }
}

async function computeViewRange (seq, ce, d, pos, bearing) {
    let hfov = util.toRadians( d.fovAngle);
    let vfov = 2 * Math.atan( Math.tan( hfov/2) * pos.height / pos.width); // assuming square pixels
    let pitch = d.tilt + ce.tiltOffset + util.toDegrees( Math.atan( pos.y * Math.tan( vfov/2)));
    let u = config.viewTrack.pitchUncertainty;
    let maxDist = config.viewTrack.maxDist;

    let p0 = ce.position;
    let pitches = [pitch, pitch - u, pitch + u]; // hit, near, far

    let hits = (config.viewTrack.serverSide && !serverViewTrackFailed) ? await serverTerrainIntersections(ce, bearing, pitches, maxDist) : undefined;
    if (!hits) hits = await clientTerrainIntersections( ce, bearing, pitches, maxDist);
    let [hit, near, far] = hits;
    if (seq != viewTrackSeq || !viewTrack) return; // outdated

    viewTrack.angle.label.text = viewAngleText( bearing, pitch);

    if (near) {
        let pFar = far ? far.position : Cesium.Cartographic.fromDegrees( ...lonLatOf( destination( p0.lon, p0.lat, bearing, maxDist)));
        viewTrack.range.polyline.positions = [ Cesium.Cartographic.toCartesian( near.position), Cesium.Cartographic.toCartesian( pFar) ];
        viewTrack.range.show = true;
    }
    if (hit) {
        viewTrack.hit.position = Cesium.Cartographic.toCartesian(hit.position);
        let rangeText = "";
        if (near && far) {
            rangeText = ` ±${((far.distance - near.distance)/2000).toFixed(1)}`;
        } else if (near) {
            rangeText = ` -${((hit.distance - near.distance)/1000).toFixed(1)}`;
        } else if (far) {
            rangeText = ` +${((far.distance - hit.distance) / 1000).toFixed(1)}`;
        }
        viewTrack.hit.label.text = `${(hit.distance / 1000).toFixed(1)}${rangeText} km`;
        viewTrack.hit.show = true;

    } else if (!near) {
        viewTrack.hit.position = Cesium.Cartesian3.fromDegrees( ...lonLatOf( destination( p0.lon, p0.lat, bearing, maxDist)));
        viewTrack.hit.label.text = "no terrain intersection";
        viewTrack.hit.show = true;
    }
    odinCesium.requestRender();
}

var serverViewTrackFailed = false; // set if the server cannot compute terrain intersections (e.g. no DEM configured)

async function serverTerrainIntersections (ce, bearing, pitches, maxDist) {
    let p0 = ce.position;
    // mobile cameras report their altitude (MSL), fixed cameras use the configured height above the DEM terrain
    let aboveGround = !isMobileKind( ce.kind);
    let height = aboveGround ? ce.heightAboveGround : (p0.alt || 0);
    let queries = pitches.map( pitch => ({ lon: p0.lon, lat: p0.lat, height, aboveGround, bearing, pitch, maxDist }));

    try {
        let response = await fetch( "./lookout-rays", {
            method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify( queries)
        });
        if (!response.ok) {
            let msg = await response.text();
            if (response.status == 503) {
                serverViewTrackFailed = true;
                console.warn("server side view tracking not available, using client side terrain intersections: ", msg);
            } else {
                console.warn("server side view tracking failed: ", msg);
            }
            return undefined;
        }
        let rayHits = await response.json();
        return rayHits.map( h => h ? { position: Cesium.Cartographic.fromDegrees( h.lon, h.lat, 0), distance: h.distance } : undefined);

    } catch (err) {
        console.warn("server side view tracking request failed: ", err);
        return undefined;
    }
}

async function clientTerrainIntersections (ce, bearing, pitches, maxDist) {
    let p0 = ce.position;
    let origin = Cesium.Cartographic.fromDegrees( p0.lon, p0.lat, 0);
    if (isMobileKind( ce.kind)) {
        origin.height = p0.alt || 0;
    } else {
        let th = await odinCesium.terrainHeight( origin);
        origin.height = ((th != 0) ? th : (p0.alt || 0)) + ce.heightAboveGround;
    }
    return Promise.all( pitches.map( pitch => odinCesium.terrainIntersection( origin, bearing, pitch, maxDist)));
}

function viewAngleText (bearing, pitch) {
    let s = `${bearing.toFixed(1)}°`;
    if (pitch !== undefined) s += ` / ${pitch.toFixed(2)}°`;
    return s;
}

function ensureViewTrack() {
    if (!viewTrack) {
        let bearing = new Cesium.Entity({
            polyline: { positions: [], clampToGround: true, width: render.trackWidth, material: render.trackColor }
        });
        let range = new Cesium.Entity({
            polyline: { positions: [], clampToGround: true, width: render.rangeWidth, material: render.rangeColor }
        });
        let hit = new Cesium.Entity({
            point: {
                pixelSize: config.viewTrack.hitSize, color: config.viewTrack.hitColor,
                outlineColor: config.viewTrack.hitOutlineColor, outlineWidth: config.viewTrack.hitOutlineWidth,
                heightReference: Cesium.HeightReference.CLAMP_TO_GROUND, disableDepthTestDistance: Number.POSITIVE_INFINITY
            },
            label: {
                text: "", font: config.labelFont, fillColor: render.trackColor,
                showBackground: true, backgroundColor: config.labelBackground,
                horizontalOrigin: Cesium.HorizontalOrigin.LEFT, verticalOrigin: Cesium.VerticalOrigin.BOTTOM,
                pixelOffset: config.labelOffset, heightReference: Cesium.HeightReference.CLAMP_TO_GROUND,
                disableDepthTestDistance: Number.POSITIVE_INFINITY
            }
        });
        let angle = new Cesium.Entity({
            label: {
                text: "", font: config.labelFont, fillColor: render.trackColor,
                showBackground: true, backgroundColor: config.labelBackground,
                horizontalOrigin: Cesium.HorizontalOrigin.LEFT, verticalOrigin: Cesium.VerticalOrigin.BOTTOM,
                pixelOffset: config.viewTrack.angleOffset, heightReference: Cesium.HeightReference.CLAMP_TO_GROUND,
                disableDepthTestDistance: Number.POSITIVE_INFINITY
            }
        });
        [bearing, range, hit, angle].forEach( e => cameraDataSource.entities.add(e));
        viewTrack = { bearing, range, hit, angle };
    }
}

function updateViewTrackRendering() {
    if (viewTrack) {
        viewTrack.bearing.polyline.material = render.trackColor;
        viewTrack.bearing.polyline.width = render.trackWidth;
        viewTrack.range.polyline.material = render.rangeColor;
        viewTrack.range.polyline.width = render.rangeWidth;
        viewTrack.hit.label.fillColor = render.trackColor;
        viewTrack.angle.label.fillColor = render.trackColor;
        odinCesium.requestRender();
    }
}

function clearViewTrack() {
    viewTrackSeq++;
    if (viewTrackTimer) { clearTimeout( viewTrackTimer); viewTrackTimer = undefined; }
    if (viewTrack) {
        [viewTrack.bearing, viewTrack.range, viewTrack.hit, viewTrack.angle].forEach( e => cameraDataSource.entities.remove(e));
        viewTrack = undefined;
        odinCesium.requestRender();
    }
}

// destination point (spherical earth) for given start point [deg], bearing [deg] and distance [m]
function destination (lon, lat, bearing, dist) {
    const R = 6371000.0;
    let d = dist / R;
    let b = util.toRadians( bearing);
    let la1 = util.toRadians( lat);
    let lo1 = util.toRadians( lon);
    let la2 = Math.asin( Math.sin(la1) * Math.cos(d) + Math.cos(la1) * Math.sin(d) * Math.cos(b));
    let lo2 = lo1 + Math.atan2( Math.sin(b) * Math.sin(d) * Math.cos(la1), Math.cos(d) - Math.sin(la1) * Math.sin(la2));
    return { lon: util.toDegrees( lo2), lat: util.toDegrees( la2) };
}

function lonLatOf (p) { return [p.lon, p.lat]; }

/* #endregion viewpoint tracking */
