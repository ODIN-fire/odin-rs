/**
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

// the ecmascript module that is our CesiumJS interface. Not this is an async module


import { config } from "./odin_cesium_config.js";
import * as main from "../odin_server/main.js";
import * as util from "../odin_server/ui_util.js";
import * as data from "../odin_server/ui_data.js";
import * as ui from "../odin_server/ui.js";
import * as dialogs from "../odin_server/ui_dialogs.js";
import * as ws from "../odin_server/ws.js";
import * as settings from "../odin_server/ui_settings.js";

const MOD_PATH = "odin_cesium::CesiumService";
const VIEW_PATTERN = util.glob2regexp("{view/**,**/view/**,**/view}");


const UI_POSITIONS = "race-ui-positions";
const LOCAL = "local-";  // prefix for local position set names


const ORTHO_PITCH = -Math.PI/2;
const TERRAIN_HEIGHT = 100000; // in meters
const GLOBE_IMAGERY = "globe"; // module name of the globe (base) imagery sources registered by imglayer.js

// mouse query cached positions
const cp2 = new Cesium.Cartesian2(); // screen
const cp3 = new Cesium.Cartesian3(); // ecef

ws.addWsHandler( MOD_PATH, handleWsMessages);

// initialize share interface of this module
main.addShareHandler( handleShareMessage);
main.addShareEditor( "GeoPoint3", "current view", withCurrentCameraPosition);
main.addSyncHandler( handleSyncMessage);

setCesiumContainerVisibility(false); // don't render before everybody is initialized

// create these before any potentially blocking action so that they appear in order
createTimeIcon();
createViewIcon();
createLayerIcon();

class LayerEntry {
    constructor (wid,layerConfig,showAction) {
        this.id = layerConfig.name;    // (unique) full path: /cat/.../name

        let p = util.matchPath(this.id);
        this.name = p[p.length-1]; // last path element
        this.category = p[1]; // the first path element (p[0] is the whole match)

        this.config = layerConfig;     // at minimum {name,description,show}
        this.show = layerConfig.show;  // the configured initial state
        this.showAction = showAction;   // module provided function to toggle visibility of assets

        this.modulePanelCb = undefined;
        this.layerOrderCb = undefined;
    }

    setVisible(showIt) {
        this.show = showIt;
        this.showAction(showIt);
        ui.setCheckBox(this.modulePanelCb,showIt); // in the module window
        ui.setCheckBox(this.layerOrderCb, showIt);
    }
}

// we can't directly use SharedItems here since we have to add properties that are display/layer specific (assets, home)
class CameraPosition {
    constructor (key, lonDeg, latDeg, altM, isLocal=true, home=false) {
        this.key = key;
        this.lon = lonDeg;
        this.lat = latDeg;
        this.alt = altM;
        this.isLocal = isLocal;
        this.home = home;

        this.asset = undefined; // on-demand point entity
    }
}

export var viewer = undefined; // set after we have terrain

var cameraSpec = undefined;
var lastCamera = undefined; // saved last position & orientation

var requestRenderMode = config.requestRenderMode;
var pendingRenderRequest = false;
var targetFrameRate = -1;

var animationSecs = config.animationSecs;
if (animationSecs === undefined) animationSecs = 3;

var layerOrder = []; // populated by initLayerPanel calls from modules
var layerOrderView = undefined; // showing the registered module layers
var layerHierarchy = [];
var layerHierarchyView = undefined;

var mouseMoveHandlers = [];
var mouseDownHandlers = [];
var mouseUpHandlers = [];
var mouseClickHandlers = [];
var mouseDblClickHandlers = [];
var keyDownHandlers = [];
var terrainChangeHandlers = [];

var homePosition = undefined;
var initPosition = undefined;
var positions = new Map(); // list of known CameraPositions
var positionsView = undefined;

var isSelectedView = false;

export var isMetric = true;
var metricChangeHandlers = []; // functions to call when isMetric changes (e.g. ruler.js)
var rulerChangeHandlers = [];  // functions to call when ruler render parameters (config.ruler) change (ruler.js)

const centerOrientation = {
    heading: Cesium.Math.toRadians(0.0),
    pitch: Cesium.Math.toRadians(-90.0),
    roll: Cesium.Math.toRadians(0.0)
};

// set when constructing elements and initialized through websocket message
var localClock = undefined;  // do we need a promise for it?
var utcClock = undefined;

// a promise other modules can latch on to if they need an initialized utc clock
export const utcClockPromise = new Promise( (resolve,reject) => {
    let tid = setInterval(() => {
        if (ui.isClockSet(utcClock)) {
            console.log("clock running.");
            clearTimeout(tid);
            resolve(utcClock);
        }
    }, 1000); // check every 1000 ms
});

export function withCurrentUtcMillis (f) {
    utcClockPromise.then( (utcClock)=>f( ui.getClockEpochMillis(utcClock)))
}

if (Cesium.Ion.defaultAccessToken) {
    console.log("using configured Ion access token");
}

Cesium.GeoJsonDataSource.clampToGround = true; // should this be configured?

// create and initialize the general UI
createTimeWindow();
initViewWindow();
initLayerWindow();
settings.initSettingsWindow();

// pointer / camera position fields
let cameraLat = ui.getField("view.camera.latitude");
let cameraLon = ui.getField("view.camera.longitude");
let cameraAlt = ui.getField("view.camera.altitude");
let pointerLat = ui.getField("view.pointer.latitude");
let pointerLon = ui.getField("view.pointer.longitude");
let pointerElev = ui.getField("view.pointer.elevation");
let pointerUtmN = ui.getField("view.pointer.utmN");
let pointerUtmE = ui.getField("view.pointer.utmE");
let pointerUtmZ = ui.getField("view.pointer.utmZ");
let cameraName = ui.getField("view.camera.name");

setInitialViewPositions();
if (requestRenderMode) ui.setCheckBox("view.rm", true);

export var hasImagery = false; // set by imagery module
var osmBuildings = undefined; // OSM buildings 3D tileset loaded on demand

var ellipsoidTerrainProvider = new Cesium.EllipsoidTerrainProvider();
var topoTerrainProvider = undefined;
var terrainProvider = ellipsoidTerrainProvider;

// precedence: explicitly configured provider, local terrain served by CesiumService (if configured on the server and
// not disabled by config.localTerrain=false), Cesium World Terrain
async function getTopoTerrainProvider() {
    if (config.terrainProviderPromise) {
        let provider = await config.terrainProviderPromise;
        console.log("configured terrain provider loaded");
        return provider;
    }
    if (config.localTerrain !== false) {
        try {
            let response = await fetch("terrain/layer.json", { method: "HEAD" });
            if (response.ok) {
                let provider = await Cesium.CesiumTerrainProvider.fromUrl("terrain");
                console.log("local terrain provider loaded");
                return provider;
            }
        } catch (e) {
            console.log("local terrain provider failed: ", e);
        }
    }
    let provider = await Cesium.createWorldTerrainAsync();
    console.log("Cesium world terrain provider loaded");
    return provider;
}

// use this promise in dependent JS modules that require the viewer to be instantiated.
// Normal use is to do a toplevel await on viewerReadyPromise
export const viewerReadyPromise = new Promise( async (resolve,reject) => {

    // WATCH OUT - on Safari awaiting Cesium.createWorldTerrainAsync() fails because of CORS rejection when connected to
    // (at least the NASA) VPN. This is not ODIN specific and also hangs https://sandcastle.cesium.com/?src=Clamp%20Entities%20to%20Ground.html&label=Terrain
    // this is not required if the server provides local terrain (CesiumService with terrain.ron config)
    if (config.fakeTerrain) {
        console.log("faking terrain provider on Safari");
        topoTerrainProvider = ellipsoidTerrainProvider; // we fake it - this is to avoid the Safari hang
    } else {
        topoTerrainProvider = await getTopoTerrainProvider();
    }
    terrainProvider = config.showTerrain ? topoTerrainProvider : ellipsoidTerrainProvider;  // just the initialization - might be changed to topoTerrainProvider later

    viewer = new Cesium.Viewer('cesiumContainer', {
        terrainProvider: terrainProvider,
        skyBox: false,
        infoBox: false,
        baseLayerPicker: false,  // if true primitives don't work anymore ??
        baseLayer: false,        // set during imageryService init
        sceneModePicker: true,
        navigationHelpButton: false,
        homeButton: false,
        timeline: false,
        animation: false,
        requestRenderMode: requestRenderMode,
        ...config.contextOptions
    });

    viewer.resolutionScale = window.devicePixelRatio; // 2.0
    viewer.scene.fxaa = true;
    if (config.maximumScreenSpaceError) viewer.scene.globe.maximumScreenSpaceError = config.maximumScreenSpaceError; // tile detail (default 2)
    //viewer.scene.globe.depthTestAgainstTerrain=true;

    // event listeners
    viewer.camera.moveEnd.addEventListener(updateCamera);

    registerMouseMoveHandler(updateMouseLocation);
    viewer.scene.canvas.addEventListener('mousemove', handleMouseMove);
    viewer.scene.canvas.addEventListener('mousedown', handleMouseDown);
    viewer.scene.canvas.addEventListener('mouseup', handleMouseUp);
    viewer.scene.canvas.addEventListener('click', handleMouseClick);
    viewer.scene.canvas.addEventListener('dblclick', handleMouseDblClick);

    // FIXME - this seems to be broken as of Cesium 105.1
    //viewer.scene.postRender.addEventListener(function() {
    viewer.scene.preRender.addEventListener(function() {
        pendingRenderRequest = false;
    });

    // don't show a selection indicator if there is no entity selected
    // note this executes before module handlers get notified, i.e. they see a null selection if this is not a regular entity
    viewer.selectedEntityChanged.addEventListener(function (se) {
        if (!se || !se.entityCollection) {
            clearSelectedEntity();
        }
    });

    // this has to be registered after the Viewer's own onTick handler (which sets the selection indicator position)
    viewer.clock.onTick.addEventListener( anchorSelectionIndicator);

    let dataSource = new Cesium.CustomDataSource("positions");
    addDataSource(dataSource);

    setTargetFrameRate(config.targetFrameRate);
    initFrameRateSlider();

    setCanvasSize();
    setInitialView();

    console.log("odin_cesium viewer initialized");
    resolve(viewer);
});

/* #region selection indicator anchoring */

// Cesium positions the selection indicator at the center of the combined bounding spheres of all graphics of the
// selected entity. If an entity on the ground mixes clamped graphics (billboards, labels) with unclamped ones (points
// at their nominal height, which is often 0 or a reported altitude), or if it is a terrain draped polygon/polyline
// (bounding sphere on the ellipsoid), that center is not on the terrain surface and the indicator wanders off the
// visible entity whenever the view changes (parallax). We re-anchor the indicator on the terrain for such entities.
// Note this only uses the globe terrain (no 3D tiles)

const scratchIndicatorCarto = new Cesium.Cartographic();
const scratchIndicatorPos = new Cesium.Cartesian3();

function isClampedHeightReference (hr) {
    return hr !== undefined && hr !== Cesium.HeightReference.NONE && (hr === Cesium.HeightReference.CLAMP_TO_GROUND || hr === Cesium.HeightReference.CLAMP_TO_TERRAIN
        || hr === Cesium.HeightReference.CLAMP_TO_3D_TILE);
}

function isRelativeHeightReference (hr) {
    return hr !== undefined && hr !== Cesium.HeightReference.NONE && (hr === Cesium.HeightReference.RELATIVE_TO_GROUND || hr === Cesium.HeightReference.RELATIVE_TO_TERRAIN
        || hr === Cesium.HeightReference.RELATIVE_TO_3D_TILE);
}

function propertyValue (prop, time) {
    return (prop !== undefined && prop !== null) ? Cesium.Property.getValueOrUndefined( prop, time) : undefined;
}

// the height reference of the first ground referenced billboard, label or point of entity e (or undefined)
function groundHeightReference (e, time) {
    for (const g of [e.billboard, e.label, e.point]) {
        if (g && propertyValue( g.show, time) !== false) {
            let hr = propertyValue( g.heightReference, time);
            if (isClampedHeightReference(hr) || isRelativeHeightReference(hr)) return hr;
        }
    }
    return undefined;
}

// terrain draped polygon or polyline without own height
function isDrapedShape (e, time) {
    if (e.polygon) {
        return propertyValue( e.polygon.height, time) === undefined && propertyValue( e.polygon.extrudedHeight, time) === undefined
            && !propertyValue( e.polygon.perPositionHeight, time);
    }
    if (e.polyline) return propertyValue( e.polyline.clampToGround, time) === true;
    return false;
}

function anchorSelectionIndicator (clock) {
    let e = viewer.selectedEntity;
    let vm = viewer.selectionIndicator ? viewer.selectionIndicator.viewModel : undefined;
    if (!e || !vm || !vm.showSelection || !vm.position) return;

    let time = clock.currentTime;
    let hr = groundHeightReference( e, time);
    let refPos = undefined;
    let dh = 0;

    if (hr !== undefined) { // anchor at the (clamped) entity position
        refPos = propertyValue( e.position, time);
        if (refPos && isRelativeHeightReference(hr)) {
            dh = Cesium.Cartographic.fromCartesian( refPos, Cesium.Ellipsoid.WGS84, scratchIndicatorCarto).height;
        }
    } else if (isDrapedShape( e, time)) { // project the bounding sphere center onto the terrain
        refPos = vm.position;
    }
    if (!refPos) return;

    let carto = Cesium.Cartographic.fromCartesian( refPos, Cesium.Ellipsoid.WGS84, scratchIndicatorCarto);
    if (!carto) return;
    let h = viewer.scene.globe.getHeight( carto);
    if (h === undefined) return; // terrain not loaded yet - keep Cesium's position

    carto.height = h + dh;
    let pos = Cesium.Cartographic.toCartesian( carto, Cesium.Ellipsoid.WGS84, scratchIndicatorPos);
    vm.position = Cesium.Cartesian3.clone( pos, vm.position);
    vm.update();
}

/* #endregion selection indicator anchoring */

// make sure we don't postInitialize before this is resolved
// this seems to fail on Safari (despite claiming that postInitPromises have been resolved)
main.addPostInitPromise(viewerReadyPromise);

window.addEventListener('resize', setCanvasSize);

//showContext(); // for debugging purposes

document.addEventListener('keydown', handleKeyDown); // does not work on canvas
registerKeyDownHandler( globalKeyDownHandler); // global hotkeys
registerMouseClickHandler( globalMouseClickHandler); // global click

console.log("ui_cesium initialized");

// executed *after* all modules have been loaded and initialized (i.e. after any awaits they do during their init)
export async function postInitialize() {
    initModuleLayerViewData();

    await setImageryLayers(); // we can't do that before all modules have been initialized since promise resolving could change order of layers
    resolveImageryReady();

    const credit = new Cesium.Credit('<a href="https://openstreetmap.org/" target="_blank">OpenStreetMap</a>');
    viewer.creditDisplay.addStaticCredit(credit);

    setCesiumContainerVisibility(true);
    keepPolylineWorkersAlive();

    setRequestRenderTimer(); // set background render timer according to configured requestRenderMode

    console.log("odin_cesium.postInitialize complete.");
}

//--- imagery providers/layers

var imagerySources = [];

// resolved once the registered imagery layers are set (setImageryLayers removes all previous layers). Modules that add
// their own imagery layers dynamically (e.g. from websocket messages) have to wait for this
var resolveImageryReady;
export const imageryReadyPromise = new Promise( (resolve) => { resolveImageryReady = resolve; });
var imageryRenderChangeHandlers = []; // functions to call with changed sources if layer render parameters are changed here

// this has to be called from client modules *before* they await any promises to ensure proper module load order (which controls layer visibility)
// Sources are either base maps (src.base = true, or by default sources that are exclusive in the 'globe' group) or
// overlays. Base maps are always below overlays, other imagery layers (e.g. satellite images) can be inserted between
// them with addImageryLayerAboveBase(..)
export function registerImagerySource(modName, src) {
    if (src.provider) {
        if (!src.show) src.show = false;
        src.layer = undefined;
        src.modName = modName;
        if (src.base === undefined) src.base = (src.exclusive || []).includes('globe');
        imagerySources.push(src);
    } else {
        console.error("no provider for imagery source ", modName, src.pathName);
    }
}

// make sure we add layers in order of registration, regardless if provider is a Promise or not
async function setImageryLayers() {
    viewer.imageryLayers.removeAll(false);

    // base maps first (bottom), then overlays - each in order of registration
    let sources = [ ...imagerySources.filter( src => src.base), ...imagerySources.filter( src => !src.base) ];
    for (let i = 0; i < sources.length; i++) {
        let src = sources[i];

        // optional ImageryLayer constructor options such as rectangle, cutoutRectangle, min/maxTerrainLevel or texture
        // filters (e.g. NEAREST for categorical data that should not be interpolated)
        let opts = { ...src.layerOpts, show: src.show };
        if (src.render) {
            if (src.render.alphaColor) opts.colorToAlpha = Cesium.Color.fromCssColorString(src.render.alphaColor);
            if (typeof src.render.alphaColorThreshold !== 'undefined') opts.colorToAlphaThreshold = src.render.alphaColorThreshold;
        }

        try {
            let layer = src.provider.brightness ? src.provider : new Cesium.ImageryLayer( await Promise.resolve(src.provider), opts);
            setLayerRendering( layer, src.render);
            layer.show = src.show;
            viewer.imageryLayers.add(layer);
            src.layer = layer;
            console.log("added imagery layer", src.pathName);

        } catch (err) {
            console.error("failed to load imagery layer", src.pathName, ":", err);
        }
    }
}

/// add an imagery layer directly above the base map layers, i.e. below all overlays and data layers. This is for
/// imagery that should replace the base map but not cover overlays (e.g. satellite images below fuel maps or weather
/// radar layers). If the layer is already in the collection it is moved there. Note this should only be called after
/// imageryReadyPromise is resolved (otherwise the layer gets removed when the registered imagery layers are set)
export function addImageryLayerAboveBase (layer) {
    let layers = viewer.imageryLayers;
    if (layers.contains( layer)) layers.remove( layer, false);
    let idx = 0;
    imagerySources.forEach( src => {
        if (src.base && src.layer && layers.contains( src.layer)) idx = Math.max( idx, layers.indexOf( src.layer) + 1);
    });
    layers.add( layer, idx);
}

/// is this imagery layer a base map (see registerImagerySource)
export function isBaseImageryLayer (layer) {
    return imagerySources.some( src => src.base && src.layer === layer);
}

function setLayerRendering (layer,render) {
    layer.alpha = render.alpha;
    layer.brightness = render.brightness;
    layer.contrast = render.contrast;
    layer.hue = render.hue * Math.PI / 180.0;
    layer.saturation = render.saturation;
    layer.gamma = render.gamma;
}

//--- WebGL/color

function showContext() {
    let canvas = viewer.canvas;
    let gl = canvas.getContext("webgl2");
    let scene = viewer.scene;
    console.log("webGL extensions: ", gl.getSupportedExtensions());
    console.log("clamp-to-height supportet:", scene.clampToHeightSupported);
    console.log("logarithmic depth buffer:", scene.logarithmicDepthBuffer, ", far/near ratio:", scene.logarithmicDepthFarToNearRatio);
}

export function getWebGL2Context() {
    return viewer.scene.getContext("webgl2");
}

export function withSceneColor(x, y, callback) {

    const probeColor = function (scene, time) {
        let gl = scene.canvas.getContext('webgl2');
        if (gl) {
            let pixBuf = new Uint8Array(4);

            // x,y are CSS pixels but the drawing buffer is scaled by viewer.resolutionScale (e.g. devicePixelRatio)
            let scale = gl.drawingBufferWidth / scene.canvas.clientWidth;
            let bx = Math.floor( x * scale);
            let by = gl.drawingBufferHeight - 1 - Math.floor( y * scale);

            gl.readPixels( bx, by, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixBuf);

            let r = pixBuf[0];
            let g = pixBuf[1];
            let b = pixBuf[2];
            let clr = Cesium.Color.fromBytes(r, g, b);

            callback(clr);
        }

        scene.postRender.removeEventListener(probeColor);
    };

    viewer.scene.postRender.addEventListener(probeColor);
}

//--- terrain handling

export function isOrthoView () {
    let pitch = viewer.camera.pitch;
    return Math.abs(ORTHO_PITCH - pitch) < 0.0005;
}

function toggleOsmBuildings (event) {
    let cb = ui.getCheckBox(event.target);
    if (cb) {
        if (ui.isCheckBoxSelected(cb)) {
            // ?? it seems we can't just re-add an already loaded tileset ??
            Cesium.createOsmBuildingsAsync( config.osmBuildingOpts).then( (tileset) => {
                osmBuildings = tileset;
                console.log("osmBuildings 3D tileset initialized");
                viewer.scene.primitives.add(tileset);
            })

        } else { // hide
            viewer.scene.primitives.remove( osmBuildings);
            console.log("osmBuildings 3D tileset removed");
            osmBuildings = null;
        }
    }
}

function useEllipsoidTerrain() {
    if (!isOrthoView()) {
        let height = viewer.camera.positionCartographic.height;
        return height > TERRAIN_HEIGHT;
    }
    return true;
}

function toggleTerrain(event) {
    let cb = ui.getCheckBox(event.target);
    if (cb) {
        if (ui.isCheckBoxSelected(cb)) {
            switchToTopoTerrain();
        } else {
            switchToEllipsoidTerrain();
        }
    }
}

function switchToEllipsoidTerrain() {
    if (!Object.is( terrainProvider, ellipsoidTerrainProvider)) {
        console.log("switching to ellipsoid terrain");
        terrainProvider = ellipsoidTerrainProvider;
        viewer.scene.terrainProvider = terrainProvider;
        handleTerrainChange();
        requestRender();
    }
}

function switchToTopoTerrain() {
    if (!Object.is( terrainProvider, topoTerrainProvider)) {
        console.log("switching to topographic terrain");
        terrainProvider = topoTerrainProvider;
        viewer.scene.terrainProvider = terrainProvider;
        handleTerrainChange();
        requestRender();
    }
}

export function isUsingTopoTerrain() {
    return Object.is( terrainProvider, topoTerrainProvider);
}

export function registerTerrainChangeHandler (handler) {
    terrainChangeHandlers.push(handler);
}

export function releaseTerrainChangeHandler (handler) {
    let idx = terrainChangeHandlers.findIndex(h => h === handler);
    if (idx >= 0) terrainChangeHandlers.splice(idx,1);
}

function handleTerrainChange() {
    let e = viewer.scene.terrainProviderChanged;
    terrainChangeHandlers.forEach( h=> h(e));
}

//--- imagery

function initViewWindow() {
    createViewWindow();
    positionsView = initPositionsView();
    initViewParameters();
}

function createViewWindow() {
    let fieldOpts = {isFixed: true, isDisabled: true};

    return ui.Window("View", "view", "./asset/odin_cesium/camera.svg")(
        ui.RowContainer()(
            ui.CheckBox("metric", toggleIsMetric, null, isMetric),
            ui.CheckBox("fullscreen", toggleFullScreen),
            ui.HorizontalSpacer(1),
            ui.CheckBox("terrain", toggleTerrain, "view.show_terrain", config.showTerrain),
            ui.CheckBox("OSM bldgs", toggleOsmBuildings, "view.show_bldgs"),
            ui.HorizontalSpacer(1),
            ui.Button("⟘", setDownView, 2.5),  // ⇩  ⊾ ⟘
            ui.Button("⌂", setHomeView, 2.5) // ⌂ ⟐ ⨁
          ),
          ui.RowContainer()(
            ui.TextInput("pointer [φ,λ,m]", "view.pointer.latitude", "5rem", fieldOpts),
            ui.TextInput("", "view.pointer.longitude", "6rem", fieldOpts),
            ui.TextInput("", "view.pointer.elevation", "5.5rem", fieldOpts),
            ui.HorizontalSpacer(0.4)
          ),
          ui.RowContainer()(
            ui.TextInput("UTM [N,E,z]", "view.pointer.utmN", "5rem", fieldOpts),
            ui.TextInput("", "view.pointer.utmE", "6rem", fieldOpts),
            ui.TextInput("", "view.pointer.utmZ", "5.5rem", fieldOpts),
            ui.HorizontalSpacer(0.4)
          ),
          ui.RowContainer()(
            ui.TextInput("camera", "view.camera.latitude", "5rem", {changeAction: setViewFromFields, isFixed: true}),
            ui.TextInput("", "view.camera.longitude", "6rem", {changeAction: setViewFromFields, isFixed: true}),
            ui.TextInput("", "view.camera.altitude", "5.5rem", {changeAction: setViewFromFields, isFixed: true}),
            ui.HorizontalSpacer(0.4)
          ),
          (positionsView = ui.TreeList("view.positions", 10, "30rem", setCameraFromSelection, setCameraName)),
          ui.RowContainer()(
            ui.TextInput("name", "view.camera.name", "15rem", {isFixed: true, placeHolder: 'enter path of new view'}),
            ui.Button("pick", pickViewPoint),
            ui.Button("current", addCurrentView),
            ui.Button("del", removeView)
          ),
          ui.Panel("view parameters", false)(
            ui.CheckBox("render on-demand", toggleRequestRenderMode, "view.rm"),
            ui.Slider("frame rate", "view.fr", setFrameRate),
            ui.Slider("animation secs", "view.anim", setAnimationSecs),
            ui.ColorField("ruler color", "view.ruler.color", true, "2rem", { changeAction: rulerColorChanged })
          )
    );
}

function initPositionsView() {
    let view = ui.getList("view.positions");
    if (view) {
        ui.setListItemDisplayColumns(view, ["fit", "header"], [
            { name: "", width: "1.5rem", attrs: [], map: e => !e.isLocal ? '\u{1f310}' : '' },
            { name: "pt", tip: "show/hide ground point", width: "1.5rem", attrs: [], map: e => ui.createCheckBox(e.asset, toggleShowPosition) },
            { name: "lat", tip: "latitude [deg]", width:  "4.5rem", attrs: ["fixed", "alignRight"], map: e => util.formatFloat(e.lat,4)},
            { name: "lon", tip: "longitude [deg]", width:  "6.5rem", attrs: ["fixed", "alignRight"], map: e => util.formatFloat(e.lon,4)},
            { name: "alt", tip: "altitude [km]", width:  "4rem", attrs: ["fixed", "alignRight"], map: e => Math.round(e.alt / 1000)}
        ]);
    }

    return view;
}

function createViewIcon() {
    return ui.Icon("./asset/odin_cesium/camera.svg", (e)=> ui.toggleWindow(e,'view'), "camera view");
}

function initViewParameters() {
    let e = ui.getSlider('view.anim');
    ui.setSliderRange(e, 0, 5, 0.5, util.f_1);
    ui.setSliderValue(e, animationSecs);

    e = ui.getField("view.ruler.color");
    ui.setField(e, Cesium.Color.fromCssColorString( config.ruler.cssColor).toCssHexString());
}

function rulerColorChanged (event) {
    let clrSpec = event.target.value;
    if (clrSpec) {
        config.ruler.cssColor = clrSpec; // ruler.js uses the (shared) config object
        rulerChangeHandlers.forEach( h=> h());
    }
}

export function registerRulerChangeHandler (handler) {
    rulerChangeHandlers.push(handler);
}

export function releaseRulerChangeHandler (handler) {
    let idx = rulerChangeHandlers.findIndex(h => h === handler);
    if (idx >= 0) rulerChangeHandlers.splice(idx,1);
}


/* #region time window ****************************************************************/


function createTimeWindow() {
    let view = ui.Window("clock", "time", "./asset/odin_cesium/time.svg")(
        ui.Clock("time UTC", "time.utc", "UTC"),
        ui.Clock("time loc", "time.loc",  config.localTimeZone),
        ui.Timer("elapsed", "time.elapsed")
    );
    utcClock = ui.getClock("time.utc");
    localClock = ui.getClock("time.loc");

    return view;
}

function createTimeIcon() {
    return ui.Icon("./asset/odin_cesium/time.svg", (e)=> ui.toggleWindow(e,'time'), "clock");
}

/* #endregion time window */

/* #region layer window ***************************************************************/

function initLayerWindow() {
    createLayerWindow();
    layerOrderView = initLayerOrderView();
    layerHierarchyView = initLayerHierarchyView();
}

function createLayerWindow() {
    return ui.Window("module layers", "layer", "./asset/odin_cesium/layers.svg")(
        ui.Panel("module Z-order", true)(
            ui.List("layer.order", 10),
            ui.RowContainer()(
                ui.Button("↑", raiseModuleLayer),
                ui.Button("↓", lowerModuleLayer)
            )
        ),
        ui.Panel("module hierarchy", false)(
            ui.TreeList("layer.hierarchy", 15, "25rem")
        )
    );
}

function createLayerIcon() {
    return ui.Icon("./asset/odin_cesium/layers.svg", (e)=> ui.toggleWindow(e,'layer'), "map layers");
}

function initLayerOrderView() {
    let v = ui.getList("layer.order");
    if (v) {
        ui.setListItemDisplayColumns(v, ["fit", "header"], [
            { name: "", width: "2rem", attrs: [], map: e =>  setLayerOrderCb(e) },
            { name: "name", width: "8rem", attrs: [], map: e => e.name },
            { name: "cat", width: "10rem", attrs: [], map: e => e.category}
        ]);
    }
    return v;
}

/* #endregion layer window */

/* #region view position sets **********************************************************/

function toggleShowPosition(event) {
    let cb = ui.getCheckBox(event.target);
    if (cb) {
        let pos = ui.getListItemOfElement(cb);
        if (pos) {
            if (ui.isCheckBoxSelected(cb)){
                if (!pos.asset) setPositionAsset(pos);
            } else {
                if (pos.asset) clearPositionAsset(pos);
            }
        }
    }
}

function addCurrentView() {
    let lon = Number.parseFloat(ui.getFieldValue("view.camera.longitude"));
    let lat = Number.parseFloat(ui.getFieldValue("view.camera.latitude"));
    let alt = Number.parseFloat(ui.getFieldValue("view.camera.altitude"));

    if (isNaN(lat) || isNaN(lon) || isNaN(alt)){
        dialogs.alert("please enter valid latitude, longitude and altitude");
        return;
    }

    let key = ui.getFieldValue(cameraName);
    if (key && isValidViewKey(key)) {
        main.setSharedItem( key, "GeoPoint3", new main.GeoPoint3( lon, lat, alt), true); // we add this as a locally shared var and update from the sharedHandler
    } else dialogs.alert("please enter valid view name: " + VIEW_PATTERN);
}

function pickViewPoint() {
    let btn = ui.getButton("view.pickPos");
    ui.setElementColors( btn, ui.getRootVar("--selected-data-color"), ui.getRootVar("--selection-background"));

    // system prompt blocks DOM manipulation so we need to defer the action
    setTimeout( ()=> {
        let key = sanitizeViewKey( ui.getFieldValue( cameraName));
        if (key && isValidViewKey(key)) {
            enterGeoPoint( (cp) => {
                if (cp) {
                    cp.alt = Number.parseFloat( ui.getFieldValue("view.camera.altitude"));

                    ui.setField("view.pointer.latitude", cp.lat);
                    ui.setField("view.pointer.longitude", cp.lon);

                    main.setSharedItem( key, "GeoPoint3", cp, true);

                }
                ui.resetElementColors(btn);
            });
        } else {
            dialogs.alert("please enter valid view name: " + VIEW_PATTERN);
            ui.resetElementColors(btn);
        }
    }, 100);
}

function sanitizeViewKey(key) {
    if (key && key.startsWith("/")) {
        return key.substring(1);
    } else {
        return key;
    }
}

function isValidViewKey(key) {
    return key.match( VIEW_PATTERN);
}

function removeView() {
    let pos = ui.getSelectedListItem(positionsView);
    if (pos) {
        if (pos.isLocal) {
            main.removeSharedItem( pos.key);
        } else dialogs.alert("only local views can be removed here");
    } else dialogs.alert( "please select view to remove");
}

function getConfigViews() {
    return config.defaultViews.map( p=> new CameraPosition( p.key, p.default.lon, p.default.lat, p.default.alt, true, p.home));
}

function getSharedViews() {
    let views = [];
    let items = main.getAllMatchingSharedItems( VIEW_PATTERN);
    for (let item of items) {
        if (item.value.type == "GeoPoint3") {
            let p = item.value.data;
            views.push( new CameraPosition( item.key, p.lon, p.lat, p.alt, item.isLocal));
        }
    }

    return views;
}

function getQueryView() {
    let queryString = window.location.search;
    if (queryString.length > 0) {
        let params = new URLSearchParams(queryString);
        let view = params.get("view");
        if (view) {
            let elems = view.split(',');
            if (elems.length > 1) {
                try {
                    for (let i=0; i<elems.length; i++) {
                        elems[i] = parseFloat( elems[i], 10);
                    }
                    if (elems.length == 2) { // no height given
                        elems.push( 150000);
                    } else {
                        if (elems[2] < 10000) { // assume this is in km
                            elems[2] = elems[2] * 1000;
                        }
                    }
                    return new CameraPosition( "view/<initial>", elems[0], elems[1], elems[2], true); // name,lon,lat,alt,isLocal

                } catch (e) {
                    console.log("ignoring invalid initial position spec: ", view);
                }
            }
        }
    }
    return null;
}

function setInitialViewPositions() {
    let vps = getConfigViews();

    let home = vps.find( p=> p.home );
    homePosition = home ? home : vps[0];

    let queryView = getQueryView();
    if (queryView) {
        initPosition = queryView;
        vps.push(queryView);
    }

    // add all configured views as locally shared items (if they are not overriding existing shared items)
    vps.forEach( p => {
        if (!main.getSharedItem(p.key)) {
            main.setSharedItem(p.key, "GeoPoint3", new main.GeoPoint3( p.lon, p.lat, p.alt), true)
        }
    });

    positions = new Map();
    vps.forEach( p=> positions.set(p.key, p));

    let tree = data.ExpandableTreeNode.from( vps, e=>e.key );
    ui.setTree( positionsView, tree);
}

function updateSharedViewPositions() {
    let vps = getSharedViews();

    let newPositions = new Map();
    vps.forEach( p=> newPositions.set(p.key, p));
    positions = newPositions;

    updatePositionsView();
}

function updatePositionsView() {
    let tree = data.ExpandableTreeNode.from( positions, e=>e.key );
    //let tree = data.ExpandableTreeNode.from( positions.values(), e=>e.key );
    ui.setTree( positionsView, tree);
}

/* #endregion view list */

function filterAssets(k,v) {
    if (k === 'asset') return undefined;
    else return v;
}

function setPositionAsset(pos) {
    let cfg = config;

    let e = new Cesium.Entity({
        id: pos.key,
        position: Cesium.Cartesian3.fromDegrees( pos.lon, pos.lat),
        point: {
            pixelSize: cfg.pointSize,
            color: cfg.color,
            outlineColor: cfg.outlineColor,
            outlineWidth: 1,
            disableDepthTestDistance: Number.NEGATIVE_INFINITY
        },
        label: {
            text: pos.key,
            font: cfg.font,
            fillColor: cfg.outlineColor,
            showBackground: true,
            backgroundColor: cfg.labelBackground,
            //heightReference: Cesium.HeightReference.CLAMP_TO_GROUND,
            horizontalOrigin: Cesium.HorizontalOrigin.LEFT,
            verticalOrigin: Cesium.VerticalOrigin.TOP,
            pixelOffset: new Cesium.Cartesian2( 5, 5)
        }
    });
    pos.asset = e;
    dataSource.entities.add(e);
    requestRender();
}

function clearPositionAsset(pos) {
    if (pos.asset) {
        dataSource.entities.remove(pos.asset);
        pos.asset = undefined;
        requestRender();
    }
}

function initFrameRateSlider() {
    let e = ui.getSlider('view.fr');
    if (e) {
        ui.setSliderRange(e, 0.0, 60, 10, util.f_0);
        ui.setSliderValue(e, targetFrameRate);
    }
}

function setTargetFrameRate(fr) {
    targetFrameRate = fr;
    if (fr > 0) {
        viewer.targetFrameRate = targetFrameRate;
    } else {
        viewer.targetFrameRate = undefined; // whatever the browser default animation rate is
    }
}

function toggleIsMetric (event) {
    let cb = event.target;
    isMetric = ui.isCheckBoxSelected(cb);
    metricChangeHandlers.forEach( h=> h(isMetric));
}

export function registerMetricChangeHandler (handler) {
    metricChangeHandlers.push(handler);
}

export function releaseMetricChangeHandler (handler) {
    let idx = metricChangeHandlers.findIndex(h => h === handler);
    if (idx >= 0) metricChangeHandlers.splice(idx,1);
}

export function lowerFrameRateWhile(action, lowFr) {
    viewer.targetFrameRate = lowFr;
    action();
    viewer.targetFrameRate = targetFrameRate;
}

export function lowerFrameRateFor(msec, lowFr) {
    let curFr = viewer.targetFrameRate;
    viewer.targetFrameRate = lowFr;
    setTimeout(() => {
        viewer.targetFrameRate = curFr;
        requestRender();
    }, msec);
}

export function isRequestRenderMode() {
    return requestRenderMode;
}

var renderTimer = undefined;

// this is a workaround for missing scene updates (e.g. when rendering corridors)
function setRequestRenderTimer() {
    if (requestRender) {
        if (!renderTimer) {
            renderTimer = setInterval( () => {
                viewer.scene.requestRender();
            }, 1000);
        }
    } else {
        if (renderTimer) {
            clearInterval( renderTimer);
            renderTimer = undefined;
        }
    }
}

export function setRequestRenderMode (enable) {
    if (enable != requestRenderMode) {
        requestRenderMode = enable;
        console.log("set requestRender mode: ", requestRenderMode);
        viewer.scene.requestRenderMode = requestRenderMode;
        ui.setCheckBox("view.rm", requestRenderMode);
        setRequestRenderTimer();
    }
}

function toggleRequestRenderMode(event) {
    let cb = ui.getCheckBox("view.rm");
    if (cb) {
        let enable = ui.isCheckBoxSelected(cb);
        if (enable != requestRenderMode) {
            requestRenderMode = enable;
            console.log("set requestRender mode: ", requestRenderMode);
            viewer.scene.requestRenderMode = requestRenderMode;
            setRequestRenderTimer();
        }
    }
}

// if there is no pending scene rendering request issue one. Note this still is subject
// to not exceeding the target framerate of Cesium, i.e. it might not result in rendering
export function requestRender(force = false) {
    // TODO - this "double-tap" is a (not fully dependable) workaround for a race-condition in Cesium that might not have a fully
    // updated scene when rendering, which can lead to missed updates

    if (viewer) { // might be called from other modules before viewer is initialized. No need to sync in this case
        viewer.scene.requestRender();
        setTimeout( ()=>viewer.scene.requestRender(), 200);
        /*
        if (force || (requestRenderMode && !pendingRenderRequest)) {
            pendingRenderRequest = true;
            //viewer.scene.render();
            viewer.scene.requestRender();
            // TODO - this does not dependably trigger a redraw as of Cesium 1.126 (requires screen interaction - like moving mouse over canvas)
        }
        */
    }
}

// imperative rendering
export function render() {
    //viewer.scene.render();
    viewer.render();
}

// find the first intersection of a ray with the (most detailed) terrain. The ray starts at `origin` (Cartographic, with
// height above ellipsoid in meters) and has the given heading (degrees clockwise from north) and pitch (degrees, negative
// is downwards). Returns a Promise of { position: Cartographic, distance: meters } or undefined if the ray does not hit
// the terrain within maxDist meters. This uses the topographic terrain provider even if terrain display is turned off.
// We sample the ray in two passes (coarse and refined), i.e. very narrow terrain features between coarse samples (which
// are maxDist/nCoarse apart) can be missed. Earth curvature is accounted for since the ray is computed in ECEF
export async function terrainIntersection(origin, heading, pitch, maxDist, nCoarse=200, nFine=100) {
    let provider = (topoTerrainProvider && !Object.is(topoTerrainProvider, ellipsoidTerrainProvider)) ? topoTerrainProvider : undefined;

    let o = Cesium.Cartographic.toCartesian(origin);
    let enu = Cesium.Transforms.eastNorthUpToFixedFrame(o);
    let h = Cesium.Math.toRadians(heading);
    let p = Cesium.Math.toRadians(pitch);
    let dirEnu = new Cesium.Cartesian3( Math.sin(h) * Math.cos(p), Math.cos(h) * Math.cos(p), Math.sin(p));
    let dir = Cesium.Matrix4.multiplyByPointAsVector(enu, dirEnu, new Cesium.Cartesian3());
    Cesium.Cartesian3.normalize(dir, dir);

    // ray positions (as Cartographic with ray heights) for the given distances
    let rayPoint = (d) => Cesium.Cartographic.fromCartesian( Cesium.Cartesian3.add( o, Cesium.Cartesian3.multiplyByScalar(dir, d, new Cesium.Cartesian3()), new Cesium.Cartesian3()));

    async function terrainHeights (dists) {
        let carts = dists.map( d => { let c = rayPoint(d); return new Cesium.Cartographic(c.longitude, c.latitude, 0); });
        if (provider) {
            for (let i=0; i<carts.length; i+=100) { // larger requests tend to fail with ERR_INSUFFICIENT_RESOURCES
                await Cesium.sampleTerrainMostDetailed(provider, carts.slice(i, i+100));
            }
        } // otherwise the ellipsoid height (0) is used
        return carts.map( c => c.height);
    }

    // returns the index of the first sample that is at or below terrain (or -1)
    async function firstHit (dists) {
        let ths = await terrainHeights(dists);
        for (let i=0; i<dists.length; i++) {
            if (rayPoint(dists[i]).height <= ths[i]) return { idx: i, ths };
        }
        return { idx: -1, ths };
    }

    let coarse = Array.from( {length: nCoarse}, (_,i) => (i+1) * maxDist / nCoarse);
    let hit = await firstHit(coarse);
    if (hit.idx < 0) return undefined;

    let d0 = (hit.idx > 0) ? coarse[hit.idx-1] : 0;
    let d1 = coarse[hit.idx];
    let fine = Array.from( {length: nFine}, (_,i) => d0 + (i+1) * (d1 - d0) / nFine);
    let fineHit = await firstHit(fine);
    let dist = (fineHit.idx >= 0) ? fine[fineHit.idx] : d1;

    let pos = rayPoint(dist);
    if (fineHit.idx >= 0) pos.height = fineHit.ths[fineHit.idx]; // on the terrain
    return { position: pos, distance: dist };
}

// height of the most detailed terrain at the given Cartographic position (or 0 if there is no topographic terrain)
export async function terrainHeight(pos) {
    let provider = (topoTerrainProvider && !Object.is(topoTerrainProvider, ellipsoidTerrainProvider)) ? topoTerrainProvider : undefined;
    if (!provider) return 0;
    let c = new Cesium.Cartographic(pos.longitude, pos.latitude, 0);
    await Cesium.sampleTerrainMostDetailed(provider, [c]);
    return c.height;
}

export async function withDetailedSampledTerrain(positions, action) {
    let nPoints = positions.length;

    if ( nPoints > 100) { // this tends to throw ERR_INSUFFICIENT_RESOURCES errors in Chrome, resulting in undefined heights
        for (let i=0; i<nPoints; i+=100) {
            let i1 = Math.min(i + 100, nPoints);
            let chunk = positions.slice( i, i1);
            await Cesium.sampleTerrainMostDetailed(viewer.terrainProvider, chunk);
        }
        action();

    } else {
        const promise = Cesium.sampleTerrainMostDetailed(viewer.terrainProvider, positions);
        Promise.resolve(promise).then(action);
    }
}

export function createScreenSpaceEventHandler() {
    return new Cesium.ScreenSpaceEventHandler(viewer.scene.canvas);
}

export function getInputAction(type,mod=null) {
    return viewer.screenSpaceEventHandler.getInputAction(type,mod);
}

export function removeInputAction(type,mod=null) {
    return viewer.screenSpaceEventHandler.removeInputAction(type,mod);
}

export function setInputAction(action,type,mod=null) {
    return viewer.screenSpaceEventHandler.setInputAction(action,type,mod);
}

export function setCursor(cssCursorSpec) {
    viewer.scene.canvas.style.cursor = cssCursorSpec;
}

export function setDefaultCursor() {
    viewer.scene.canvas.style.cursor = "default";
}

function setCanvasSize() {
    viewer.canvas.width = window.innerWidth;
    viewer.canvas.height = window.innerHeight;
}

export function setDoubleClickHandler (action) {
    viewerReadyPromise.then( (viewer) => {
        let selHandler = new Cesium.ScreenSpaceEventHandler(viewer.scene.canvas);
        selHandler.setInputAction(action, Cesium.ScreenSpaceEventType.LEFT_DOUBLE_CLICK);
    });
}

export function setEntitySelectionHandler(onSelect) {
    viewerReadyPromise.then( (viewer) => {
        let selHandler = new Cesium.ScreenSpaceEventHandler(viewer.scene.canvas);
        selHandler.setInputAction(onSelect, Cesium.ScreenSpaceEventType.LEFT_CLICK);
    });
}

export function createDataSource (name, show) {
    let dataSrc = new Cesium.CustomDataSource(name);
    dataSrc.show = show;
    addDataSource(dataSrc);
    return dataSrc;
}

// note this returns a Promise that is resolved once the data source has been added, which is required to change the
// order of data sources (e.g. raiseDataSourceToTop())
export function addDataSource(dataSrc) {
    return viewerReadyPromise.then( (viewer) => viewer.dataSources.add(dataSrc));
}

export function removeDataSource(dataSrc) {
    viewer.dataSources.remove(dataSrc);
}

export function toggleDataSource(dataSrc) {
    if (viewer.dataSources.contains(dataSrc)) {
        viewer.dataSources.remove(dataSrc);
    } else {
        viewer.dataSources.add(dataSrc);
    }
}

export function raiseDataSource(dataSrc, levels = 1) {
    while (levels-- > 0) viewer.dataSources.raise(dataSrc);
}

export function raiseDataSourceToTop(dataSrc) {
    viewer.dataSources.raiseToTop(dataSrc);
}

export function lowerDataSource(dataSrc, levels = 1) {
    while (levels-- > 0) viewer.dataSources.lower(dataSrc);
}

export function isDataSourceShowing(dataSrc) {
    return viewer.dataSources.contains(dataSrc);
}

export function lowerDataSourceToBottom(dataSrc) {
    viewer.dataSources.lowerToBottom(dataSrc);
}

export function zIndexOfDataSource(dataSrc) {
    return viewer.dataSources.indexOf(dataSrc);
}

export function addPrimitive(prim) {
    viewer.scene.primitives.add(prim);
}

export function addPrimitives(primitives) {
    let pc = viewer.scene.primitives;
    primitives.forEach( p=> pc.add(p));
    requestRender();
}

export function showPrimitive(prim, show) {
    prim.show = show;
    requestRender();
}
export function showPrimitives(primitives, show) {
    primitives.forEach( p=> p.show = show);
    requestRender();
}

export function removePrimitive(prim) {
    viewer.scene.primitives.remove(prim); // watch out - this destroys prim
}
export function removePrimitives(primitives) {
    let pc = viewer.scene.primitives;
    primitives.forEach( p=> pc.remove(p));
    requestRender();
}

export function showSelectionIndicator (cond) {
    let vis = cond ? 'visible' : 'hidden';
    viewer.selectionIndicator.viewModel.selectionIndicatorElement.style.visibility = vis;
}

export function clearSelectedEntity() {
    viewer.selectedEntity = null;
    requestRender();
}

export function getSelectedEntity() {
    return viewer.selectedEntity;
}

export function setSelectedEntity(e) {
    viewer.selectedEntity = e;
}

export function addEntity(e) {
    viewer.entities.add(e);
}
export function removeEntity(e) {
    viewer.entities.remove(e);
}


//--- websock handler funcs

function handleWsMessages(msgType, msg) {
    switch (msgType) {
        case "camera":
            handleCameraMessage(msg.camera);
        case "clock":
            handleSetClock(msg);
    }
}

function handleCameraMessage(newCamera) {
    cameraSpec = newCamera;
    setHomeView();
}

function handleSetClock(setClock) {
    ui.setClock( utcClock, setClock.time, setClock.timeScale, true);
    console.log("UTC clock set to ", ui.getClockDate(utcClock).toUTCString());

    ui.setClock( localClock, setClock.time, setClock.timeScale);
    console.log("local clock set to ", ui.getClockDate(utcClock));

    ui.resetTimer("time.elapsed", setClock.timeScale);
    ui.startTime();
}

function updateCamera() {
    let pos = viewer.camera.positionCartographic;
    let lat = Cesium.Math.toDegrees(pos.latitude);
    let lon = Cesium.Math.toDegrees(pos.longitude);
    let alt = Math.round(pos.height);

    ui.setField(cameraLat, lat.toFixed(4));
    ui.setField(cameraLon, lon.toFixed(4));
    ui.setField(cameraAlt, alt.toString());

    if (isSelectedView) {
        isSelectedView = false;
    } else {
        ui.clearSelectedListItem(positionsView); // we moved away from it
    }

    main.publishCmd( { updateCamera: {lon, lat, alt} });

    /*
    if (useEllipsoidTerrain()) {
        switchToEllipsoidTerrain(); // this checks if we already use it
    } else {
        switchToTopoTerrain();
    }
    */

    //saveCamera();
}

//--- 2nd level event handlers

export function registerMouseMoveHandler(handler) {
    mouseMoveHandlers.push(handler);
}

export function releaseMouseMoveHandler(handler) {
    let idx = mouseMoveHandlers.findIndex(h => h === handler);
    if (idx >= 0) mouseMoveHandlers.splice(idx,1);
}

export function registerMouseClickHandler(handler) {
    mouseClickHandlers.push(handler);
}

export function releaseMouseClickHandler(handler) {
    let idx = mouseClickHandlers.findIndex(h => h === handler);
    if (idx >= 0) mouseClickHandlers.splice(idx,1);
}

export function registerMouseDownHandler(handler) {
    mouseDownHandlers.push(handler);
}

export function releaseMouseDownHandler(handler) {
    let idx = mouseDownHandlers.findIndex(h => h === handler);
    if (idx >= 0) mouseDownHandlers.splice(idx,1);
}

export function registerMouseUpHandler(handler) {
    mouseUpHandlers.push(handler);
}

export function releaseMouseUpHandler(handler) {
    let idx = mouseUpHandlers.findIndex(h => h === handler);
    if (idx >= 0) mouseUpHandlers.splice(idx,1);
}

export function registerMouseDblClickHandler(handler) {
    mouseDblClickHandlers.push(handler);
}

export function releaseMouseDblClickHandler(handler) {
    let idx = mouseDblClickHandlers.findIndex(h => h === handler);
    if (idx >= 0) mouseDblClickHandlers.splice(idx,1);
}

export function registerKeyDownHandler(handler) {
    keyDownHandlers.push(handler);
}

export function releaseKeyDownHandler(handler) {
    let idx = keyDownHandlers.findIndex(h => h === handler);
    if (idx >= 0) keyDownHandlers.splice(idx,1);
}

function handleMouseMove(e) {
    mouseMoveHandlers.forEach( handler=> handler(e));
}

function handleMouseClick(e) {
    mouseClickHandlers.forEach( handler=> handler(e));
}

function handleMouseDown(e) {
    mouseDownHandlers.forEach( handler=> handler(e));
}

function handleMouseUp(e) {
    mouseUpHandlers.forEach( handler=> handler(e));
}

function handleMouseDblClick(e) {
    mouseDblClickHandlers.forEach( handler=> handler(e));
}

function handleKeyDown(e) {
    keyDownHandlers.forEach( handler=> handler(e));
}

// we need a combination of key modifiers and keydown/click events that work consistently
// without running into OS/browser hotkeys we can't easily intercept. We also can't intercept
// any valid text (entry/area) input.
// Our general modifier for both keyboard and mouse actions is therefore 'altKey', with a default
// animation that can be overridden with a simultaneous 'shiftKey'

// global hotkeys - make sure these don't collide with module specific handlers
function globalKeyDownHandler(event) {
    if (event.code == "Escape") { // we reset on each Esc hit
        clearSelectedEntity();

    } else if (event.altKey) {
        switch (event.code) {
            case "Home": setHomeView(event.shiftKey); break;
            case "PageDown": setDownView(event.shiftKey); break;
            case "ArrowRight": moveCameraLongitude(0.1, event.shiftKey); break;
            case "ArrowLeft": moveCameraLongitude(-0.1, event.shiftKey); break;
            case "ArrowUp": moveCameraLatitude(0.1, event.shiftKey); break;
            case "ArrowDown": moveCameraLatitude(-0.1, event.shiftKey); break;
            case "KeyO": moveCameraHeight(0.25, event.shiftKey); break;
            case "KeyI": moveCameraHeight(-0.25, event.shiftKey); break;
            case "Digit1": zoomToHeightLevel(1, event.shiftKey); break;
            case "Digit2": zoomToHeightLevel(2, event.shiftKey); break;
            case "Digit3": zoomToHeightLevel(3, event.shiftKey); break;
            case "Digit4": zoomToHeightLevel(4, event.shiftKey); break;
            case "Digit5": zoomToHeightLevel(5, event.shiftKey); break;
            case "Digit6": zoomToHeightLevel(6, event.shiftKey); break;
            case "PrintScreen": case "F13": captureScreen(event.shiftKey); break; // macOS reports it as F13 for external keyboards
            case "BracketLeft": adjustImageryBrightness(false); break;
            case "BracketRight": adjustImageryBrightness(true); break;
        }
    }
}

// change the brightness of the shown globe imagery layers (registered by imglayer.js) in 0.1 steps, e.g. to make
// entities rendered on top of the globe stand out
function adjustImageryBrightness(increaseBrightness) {
    let delta = increaseBrightness ? 0.1 : -0.1;
    let changed = imagerySources.filter( src => src.modName == GLOBE_IMAGERY && src.show && src.layer);

    changed.forEach( src => {
        let b = Math.round( (src.layer.brightness + delta) * 10) / 10; // don't accumulate floating point errors
        src.layer.brightness = Math.min( Math.max( b, 0), 2.0); // range of the ImgWindow brightness slider
    });

    if (changed.length > 0) {
        imageryRenderChangeHandlers.forEach( h => h(changed));
        requestRender();
    }
}

export function registerImageryRenderChangeHandler (handler) {
    imageryRenderChangeHandlers.push(handler);
}

export function unregisterImageryRenderChangeHandler (handler) {
    let idx = imageryRenderChangeHandlers.findIndex(h => h === handler);
    if (idx >= 0) imageryRenderChangeHandlers.splice(idx,1);
}

// capture the current browser tab contents (globe plus all UI windows) and save it as an image file, or start/stop
// recording it as a video if `isRecording` is set.
// Since the DOM cannot be rendered into an image we have to use the Screen Capture API, which requires the user to
// confirm (Chromium) or select (Firefox, Safari) the captured surface each time
async function captureScreen(isRecording) {
    if (isRecording && screenRecorder) { // second hotkey hit stops the recording
        stopScreenRecording();
        return;
    }
    if (isStartingRecording) return; // still waiting for the view to settle
    if (!navigator.mediaDevices?.getDisplayMedia) {
        dialogs.alert("screen capture not supported by this browser");
        return;
    }
    if (isRecording && !window.MediaRecorder) {
        dialogs.alert("screen recording not supported by this browser");
        return;
    }

    // starting the capture can resize the viewer (e.g. Chrome shows a "sharing this tab" bar). Cesium reports canvas
    // resizes as camera moves (frustum change), and modules such as odin_wind hide their visualizations until the
    // camera moveEnd event, which we therefore have to wait for before grabbing the frame or starting to record
    let viewTracker = new ViewChangeTracker();
    let stream;
    try {
        stream = await navigator.mediaDevices.getDisplayMedia({
            video: { displaySurface: "browser", frameRate: { ideal: recordingConfig().frameRate } },
            audio: false,
            preferCurrentTab: true,        // Chromium only: just offer this tab
            selfBrowserSurface: "include",
            surfaceSwitching: "exclude"
        });
    } catch (e) {
        viewTracker.dispose();
        if (e.name != "NotAllowedError") dialogs.alert("screen capture failed: " + e.message); // NotAllowedError: user cancelled
        return;
    }

    if (isRecording) {
        isStartingRecording = true;
        try {
            await startScreenRecording( stream, viewTracker);
        } catch (e) {
            stream.getTracks().forEach( t => t.stop());
            dialogs.alert("screen recording failed: " + e.message);
        } finally {
            isStartingRecording = false;
            viewTracker.dispose();
        }
        return;
    }

    let blob;
    try {
        blob = await grabVideoFrame(stream, viewTracker);
    } catch (e) {
        dialogs.alert("screen capture failed: " + e.message);
        return;
    } finally {
        viewTracker.dispose();
        stream.getTracks().forEach( t => t.stop());
    }

    let ext = (blob.type == "image/webp") ? "webp" : "png"; // Safari does not encode webp and falls back to png
    let filename = `odin-${util.toYYYYMMDDhhmmZString(Date.now(), true)}.${ext}`;
    dialogs.saveFile( blob, filename, { title: "Save Screen Capture" });
}

//--- screen recording

// in order of preference. We prefer webm since Chrome's (macOS hardware) H.264 encoder produced corrupted mp4 streams
// for Cesium content. Note that Chrome's webm files have no duration and seek index, which some players need
const RECORDING_TYPES = [
    "video/webm;codecs=vp9",        // Chrome, Firefox
    "video/webm;codecs=vp8",
    "video/webm",
    "video/mp4;codecs=avc1.42E01E", // Safari
    "video/mp4;codecs=avc1",
    "video/mp4"
];

function recordingConfig() { // local config copies might not have screenRecording settings
    return { fullResolution: true, frameRate: 30, bitsPerPixel: 0.1, minBitrate: 5000000, maxBitrate: 25000000,
             ...config.screenRecording };
}

var screenRecorder = undefined; // only set while we record
var isStartingRecording = false;

async function startScreenRecording (stream, viewTracker) {
    await viewTracker.waitForStableView( viewer.scene.cameraEventWaitTime + 700, 5000);

    let cfg = recordingConfig();
    let track = stream.getVideoTracks()[0];
    if (track.readyState == "ended") return; // user already stopped sharing while we waited

    // tell the browser to keep resolution (instead of frame rate) under load, which is what we need for small text
    track.contentHint = "detail";

    // fix the output size so that later window resizes are scaled into the original video size (not all players
    // support resolution changes). Device pixels give sharper text on high-dpi displays, CSS pixels less encoder load.
    // Not all browsers support resizeMode, hence we ignore failures
    let { width, height, screenPixelRatio } = track.getSettings();
    if (width && height) {
        let scale = cfg.fullResolution ? 1 : 1 / (screenPixelRatio || window.devicePixelRatio || 1);
        width = 2 * Math.round(width * scale / 2); // encoders want even dimensions
        height = 2 * Math.round(height * scale / 2);
        try {
            await track.applyConstraints({ width: { exact: width }, height: { exact: height }, resizeMode: "crop-and-scale" });
        } catch (e) {
            console.log("could not fix recording size: ", e.message);
        }
    }

    ({ width, height } = track.getSettings()); // whatever the browser gave us
    let bitrate = Math.round( (width && height) ? width * height * cfg.frameRate * cfg.bitsPerPixel : cfg.minBitrate);
    bitrate = Math.min( Math.max( bitrate, cfg.minBitrate), cfg.maxBitrate);

    let mimeType = RECORDING_TYPES.find( t => MediaRecorder.isTypeSupported(t));
    let recorder = new MediaRecorder( stream, { mimeType, videoBitsPerSecond: bitrate });
    let chunks = [];
    recorder.ondataavailable = (event) => { if (event.data.size > 0) chunks.push( event.data); };
    let stopped = new Promise( resolve => { recorder.onstop = resolve; });

    track.addEventListener( "ended", stopScreenRecording); // user clicked the browser "Stop sharing" button

    screenRecorder = { stream, recorder, chunks, stopped };
    recorder.start(1000); // collect data in 1sec chunks
    console.log(`screen recording started: ${recorder.mimeType} ${width}x${height} ${(bitrate / 1e6).toFixed(1)} Mbit/s`);
}

async function stopScreenRecording () {
    let rec = screenRecorder;
    if (!rec) return;
    screenRecorder = undefined;

    if (rec.recorder.state != "inactive") rec.recorder.stop();
    rec.stream.getTracks().forEach( t => t.stop());
    await rec.stopped; // last chunk is delivered before onstop

    let type = (rec.recorder.mimeType || "video/webm").split(";")[0];
    let blob = new Blob( rec.chunks, { type });
    let ext = (type == "video/mp4") ? "mp4" : "webm";
    let filename = `odin-${util.toYYYYMMDDhhmmZString(Date.now(), true)}.${ext}`;
    console.log(`screen recording stopped: ${(blob.size / 1e6).toFixed(1)} MB`);

    // note this provides the user activation we need for the download if the browser "Stop sharing" button was used
    dialogs.saveFile( blob, filename, { title: "Save Screen Recording" });
}

// keeps track of window resizes and camera moves so that we can wait until the view is stable
class ViewChangeTracker {
    constructor() {
        this.lastChange = Date.now();
        this.isMoving = false;

        this.onResize = () => { this.lastChange = Date.now(); };
        window.addEventListener( "resize", this.onResize);
        this.removeMoveStart = viewer.camera.moveStart.addEventListener( () => { this.isMoving = true; this.lastChange = Date.now(); });
        this.removeMoveEnd = viewer.camera.moveEnd.addEventListener( () => { this.isMoving = false; this.lastChange = Date.now(); });
    }

    // resolves once there was no resize or camera move for `quietTime` millis (or `maxTime` has passed)
    async waitForStableView (quietTime, maxTime) {
        let t0 = Date.now();
        this.lastChange = Math.max( this.lastChange, t0);
        while (true) {
            let now = Date.now();
            if ((!this.isMoving && (now - this.lastChange >= quietTime)) || (now - t0 > maxTime)) return;
            requestRender(); // make sure Cesium keeps checking for camera updates (moveEnd)
            await new Promise( resolve => setTimeout( resolve, 100));
        }
    }

    dispose() {
        window.removeEventListener( "resize", this.onResize);
        this.removeMoveStart();
        this.removeMoveEnd();
    }
}

async function grabVideoFrame(stream, viewTracker) {
    let video = document.createElement("video");
    video.muted = true;
    video.playsInline = true;
    video.srcObject = stream;
    await video.play();

    // wait until the browser capture UI is gone, the viewer has its final size and visualizations are shown again.
    // This has to cover Cesium's camera moveEnd delay (scene.cameraEventWaitTime) plus time for animations to build up
    await viewTracker.waitForStableView( viewer.scene.cameraEventWaitTime + 700, 5000);

    // make sure the latest scene state was rendered and made it into the stream
    await renderFrame();
    await nextVideoFrame( video, 500);

    let canvas = document.createElement("canvas");
    canvas.width = video.videoWidth;
    canvas.height = video.videoHeight;
    canvas.getContext("2d").drawImage( video, 0, 0);
    video.srcObject = null;

    return new Promise( (resolve, reject) => {
        canvas.toBlob( blob => blob ? resolve(blob) : reject( new Error("image encoding failed")), "image/webp", 0.92);
    });
}

function renderFrame (timeout=1000) {
    return new Promise( resolve => {
        let done = () => { clearTimeout(timer); remove(); resolve(); };
        let timer = setTimeout( done, timeout); // in case the render is skipped (target framerate)
        let remove = viewer.scene.postRender.addEventListener( done);
        requestRender();
    });
}

// tab capture only produces new frames if the page changes, hence the timeout
function nextVideoFrame (video, timeout) {
    return new Promise( resolve => {
        let timer = setTimeout( resolve, timeout);
        if (video.requestVideoFrameCallback) video.requestVideoFrameCallback( () => { clearTimeout(timer); resolve(); });
    });
}

function globalMouseClickHandler(event) {
    if (event.altKey) {
        let camera = viewer.camera;
        let cp = camera.positionCartographic;
        let pos = getCartographicMousePosition(event);
        pos.height = cp.height;
        let newCameraPos = Cesium.Cartographic.toCartesian(pos);

        zoomTo( newCameraPos, event.shiftKey); // it alt/option is pressed we don't animate
    }
}

export function getCartographicMousePosition(e, result=null) {
    cp2.x = e.clientX;
    cp2.y = e.clientY;

    let ellipsoid = viewer.scene.globe.ellipsoid;

    //let cartesian = viewer.camera.pickEllipsoid( cp2, ellipsoid, cp3); // mouse might be outside globe
    let cartesian = viewer.scene.pickPosition( cp2, result);
    return cartesian ? ellipsoid.cartesianToCartographic( cartesian, result) : undefined;
}

export function getCartesian3MousePosition(e, result=null) {
    cp2.x = e.clientX;
    cp2.y = e.clientY;

    //let ellipsoid = viewer.scene.globe.ellipsoid;
    //return viewer.camera.pickEllipsoid( cp2, ellipsoid, result);
    return viewer.scene.pickPosition( cp2, result);
}

export function getWindowMousePosition(e) {
    cp2.x = e.clientX;
    cp2.y = e.clientY;

    return cp2;
}

var deferredMouseUpdate = undefined;

function updateMouseLocation(e) {
    if (deferredMouseUpdate) clearTimeout(deferredMouseUpdate);

    deferredMouseUpdate = setTimeout( () => {
        let pos = getCartographicMousePosition(e);
        if (pos) {
            let latDeg = Cesium.Math.toDegrees(pos.latitude);
            let lonDeg = Cesium.Math.toDegrees(pos.longitude);

            let longitudeString = lonDeg.toFixed(4);
            let latitudeString = latDeg.toFixed(4);

            ui.setField(pointerLat, latitudeString);
            ui.setField(pointerLon, longitudeString);

            let a = [pos];
            if (!Object.is(topoTerrainProvider, ellipsoidTerrainProvider)) { // might be faked (Safari CORS workaround HACK)
                Cesium.sampleTerrainMostDetailed(topoTerrainProvider, a).then( (a) => {
                    ui.setField(pointerElev, Math.round(a[0].height));
                });
            }

            let utm = util.latLon2Utm(latDeg, lonDeg);
            ui.setField(pointerUtmN, utm.northing);
            ui.setField(pointerUtmE, utm.easting);
            ui.setField(pointerUtmZ, `${utm.utmZone} ${utm.band}`);
        }
    }, 300);
}

//--- user control

function setViewFromFields() {
    let lat = ui.getFieldValue(cameraLat);
    let lon = ui.getFieldValue(cameraLon);
    let alt = ui.getFieldValue(cameraAlt);

    if (lat && lon && alt) {
        let latDeg = parseFloat(lat);
        let lonDeg = parseFloat(lon);
        let altM = parseFloat(alt);

        // TODO - we should check for valid ranges here
        if (isNaN(latDeg)) { dialogs.alert("invalid latitude: " + lat); return; }
        if (isNaN(lonDeg)) { dialogs.alert("invalid longitude: " + lon); return; }
        if (isNaN(altM)) { dialogs.alert("invalid altitude: " + alt); return; }

        viewer.camera.flyTo({
            destination: Cesium.Cartesian3.fromDegrees(lonDeg, latDeg, altM),
            orientation: centerOrientation,
            duration: animationSecs
        });
    } else {
        dialogs.alert("please enter latitude, longitude and altitude");
    }
}

export function getCameraPosition() {
    return viewer.camera.positionCartographic;
}

export function saveCamera() {
    let camera = viewer.camera;
    let pos = camera.positionCartographic;

    lastCamera = {
        lat: util.toDegrees(pos.latitude),
        lon: util.toDegrees(pos.longitude),
        alt: pos.height,
        heading: util.toDegrees(camera.heading),
        pitch: util.toDegrees(camera.pitch),
        roll: util.toDegrees(camera.roll)
    };

    // TODO - this should be triggered by a copy-to-clipboard button
    //let spec = `{ lat: ${util.fmax_4.format(lastCamera.lat)}, lon: ${util.fmax_4.format(lastCamera.lon)}, alt: ${Math.round(lastCamera.alt)} }`;
    //navigator.clipboard.writeText(spec);  // this is still experimental in browsers and needs to be enabled explicitly (for each doc?) for security reasons
    //console.log(spec);
}

export function zoomToHeightLevel(level,instantaneous=false) {
    let nLevels = config.zoomLevels.length;
    let i = level - 1;
    if (level < 1) i = 0;
    else if (level >= nLevels) i = nLevels - 1;

    zoomToHeight( config.zoomLevels[i], instantaneous);
}

// this is height above ground (no point moving inside globe)
export function zoomToHeight (height,instantaneous=false) {
    let cp = viewer.camera.position;
    let pNew = Cesium.Ellipsoid.WGS84.scaleToGeodeticSurface( cp, new Cesium.Cartesian3());
    let ds = Cesium.Cartesian3.magnitude(pNew);
    let a = (ds + height) / ds;
    Cesium.Cartesian3.multiplyByScalar( pNew, a, pNew);

    zoomTo(pNew,instantaneous);
}

export function moveCameraHeight(percent, instantaneous = false) {
    let cp = viewer.camera.position;
    let dCur = Cesium.Cartesian3.magnitude(cp);
    let pNew = Cesium.Ellipsoid.WGS84.scaleToGeodeticSurface( cp, new Cesium.Cartesian3());
    let ds = Cesium.Cartesian3.magnitude(pNew); // surface height
    let height = (dCur - ds) * (1.0 + percent);
    let a = (ds + height) / ds;
    Cesium.Cartesian3.multiplyByScalar( pNew, a, pNew);

    zoomTo(pNew,instantaneous);
}

// zoom/pan camera so that the given rectangle (expanded by a ratio) fills the screen, offset by a horizontal and vertical view ratios
export function zoomToOffsetRect(bbox, rExpand, rLon, rLat) {
    let dLon = (bbox.east - bbox.west);
    let dLonEx = dLon * rExpand;
    let dLat = (bbox.north - bbox.south);
    let dLatEx = dLat * rExpand;

    let rect = Cesium.Rectangle.fromDegrees( // the expanded bbox
        bbox.west - dLonEx,
        bbox.south - dLatEx,
        bbox.east + dLonEx,
        bbox.north + dLatEx
    );

    let camera = viewer.camera;
    let scratchCamera = new Cesium.Camera(viewer.scene);
    scratchCamera.frustum = camera.frustum.clone();

    // since computeViewRectangle requires a set camera position we cannot call it on the real camera
    // i.e. we have to use a cloned camera object to perform the computation of the view pos for the
    // (expanded) rect, get the view extent, apply the horizontal and vertical offset to get the
    // new cameraPos, and finally use it to set the real camera. Just calling zoomTo(..); moveCamera(..)
    // would not work since those are not sync operations (they are animated)
    let scratchPos = camera.getRectangleCameraCoordinates(rect);
    scratchCamera.setView({ destination: scratchPos });
    let ext = scratchCamera.computeViewRectangle(viewer.scene.globe.ellipsoid);
    let pos = scratchCamera.positionCartographic;
    let vwAngle = ext.width;
    let vhAngle = ext.height;
    let newLongitude = pos.longitude + (vwAngle * rLon);
    let newLatitude = pos.latitude + (vhAngle * rLat);
    let newCameraPos = Cesium.Cartesian3.fromRadians(newLongitude, newLatitude, pos.height);

    zoomTo(newCameraPos);
}

export function zoomTo(cameraPos,instantaneous=false) {
    saveCamera();

    if (!instantaneous) {
        viewer.camera.flyTo({
            destination: cameraPos,
            orientation: centerOrientation,
            duration: animationSecs
        });

    } else {
        viewer.camera.setView({
            destination: cameraPos,
            orientation: centerOrientation
        });
    }
}

function setInitialView (instantaneous=false) {
    let initPos = initPosition ? initPosition : homePosition;
    setCamera( initPos, instantaneous);
}

export function setHomeView(instantaneous=false) {
    setCamera(homePosition, instantaneous);
}

export function moveCameraLongitude(percent, instantaneous=false) {
    let curExt = viewer.camera.computeViewRectangle(viewer.scene.globe.ellipsoid);
    if (Cesium.defined(curExt)) {
        let curPos = viewer.camera.positionCartographic;
        let vwAngle = curExt.width;
        let newLongitude = curPos.longitude + (vwAngle * percent);
        let newCameraPos = Cesium.Cartesian3.fromRadians(newLongitude, curPos.latitude, curPos.height);

        zoomTo(newCameraPos, instantaneous);
    }
}

export function moveCameraLatitude(percent, instantaneous=false) {
    let curExt = viewer.camera.computeViewRectangle(viewer.scene.globe.ellipsoid);
    if (Cesium.defined(curExt)) {
        let curPos = viewer.camera.positionCartographic;
        let vhAngle = curExt.height;
        let newLatitude = curPos.latitude + (vhAngle * percent);
        let newCameraPos = Cesium.Cartesian3.fromRadians(curPos.longitude, newLatitude, curPos.height);

        zoomTo(newCameraPos, instantaneous);
    }
}

export function setCamera(camera,instantaneous=false) {
    saveCamera();

    viewer.selectedEntity = undefined;
    viewer.trackedEntity = undefined;
    let cameraPos = Cesium.Cartesian3.fromDegrees(camera.lon, camera.lat, camera.alt);

    if (!instantaneous) {
        viewer.camera.flyTo({
            destination: cameraPos,
            orientation: centerOrientation,
            duration: animationSecs
        });
    } else {
        viewer.camera.setView({
            destination: cameraPos,
            orientation: centerOrientation
        });
    }
}

function setCameraFromSelection(event){
    let p = ui.getSelectedListItem(positionsView);
    if (p) {
        setCamera(p);
        isSelectedView = true;
    }
}

function setCameraName(event) {
    let node = ui.getSelectedTreeNode( positionsView);
    if (node) {
        let path = node.collectNamesUp('/');
        ui.setField( cameraName, path);
    }
}

var minCameraHeight = 50000;

export function setDownView(instantaneous=false) {

    // use the position we are looking at, not the current camera position
    const canvas = viewer.scene.canvas;
    const center = new Cesium.Cartesian2(canvas.clientWidth / 2.0, canvas.clientHeight / 2.0);
    const ellipsoid = viewer.scene.globe.ellipsoid;
    let wc = viewer.camera.pickEllipsoid(center,ellipsoid);
    if (wc) { // we might look at a shallow angle and there is no ellipsoid pick point
        let pos = Cesium.Cartographic.fromCartesian(wc);

        //let pos = viewer.camera.positionCartographic;
        if (pos.height < minCameraHeight) pos = new Cesium.Cartographic(pos.longitude,pos.latitude,minCameraHeight);

        viewer.trackedEntity = undefined;

        if (!instantaneous) {
            viewer.camera.flyTo({
                destination: Cesium.Cartographic.toCartesian(pos),
                orientation: centerOrientation,
                duration: animationSecs
            });
        } else {
            viewer.camera.setView({
                destination: Cesium.Cartographic.toCartesian(pos),
                orientation: centerOrientation
            });
        }
    }
}

export function restoreCamera() {
    if (lastCamera) {
        let last = lastCamera;
        saveCamera();
        setCamera(last);
    }
}


export function toggleFullScreen(event) {
    ui.toggleFullScreen();
}

function setFrameRate(event) {
    let v = ui.getSliderValue(event.target);
    setTargetFrameRate(v);
}

function setAnimationSecs(event) {
    let v = ui.getSliderValue(event.target);
    animationSecs = v;
}

//--- module layers


function setLayerOrderCb(le) {
    let cb = ui.createCheckBox(le.show, toggleShowLayer);
    le.layerOrderCb = cb;
    return cb;
}

function initLayerHierarchyView() {
    let v = ui.getList("layer.hierarchy");
    if (v) {

    }
    return v;
}

function toggleShowLayer(event) {
    let cb = ui.getCheckBox(event.target);
    if (cb) {
        let le = ui.getListItemOfElement(cb);
        if (le) le.setVisible(ui.isCheckBoxSelected(cb));
    }
}

// called after all modules have loaded
function initModuleLayerViewData() {
    ui.setListItems(layerOrderView, layerOrder);
}

// called by layer modules during their init - the panel is in the respective module window
export function initLayerPanel(wid, conf, showAction) {
    if (conf && conf.layer) {
        let phe = document.getElementById(wid + ".layer-header");
        if (phe) {
            let le = new LayerEntry(wid,conf.layer,showAction);

            phe.innerText = "layer: " + conf.layer.name.replaceAll('/', '╱'); // │
            let cb = ui.createCheckBox(conf.layer.show, (event) => {
                event.stopPropagation();
                le.setVisible(ui.isCheckBoxSelected(cb));
            });
            ui.positionRight(cb, 0);
            phe.appendChild(cb);
            le.modulePanelCb = cb;

            ui.setVarText(wid + '.layer-descr', conf.layer.description);

            layerOrder.push(le);
        }
    }
}

export function isLayerShowing(layerPath) {
    let le = layerOrder.find( le=> le.id == layerPath);
    return (le && le.show);
}

function raiseModuleLayer(event){
    let le = ui.getSelectedListItem(layerOrderView);
    console.log("TBD raise layer: " + le);
}

function lowerModuleLayer(event){
    let le = ui.getSelectedListItem(layerOrderView);
    console.log("TBD lower layer: " + le);
}

/* #region interactive geo input ********************************************/

/// the low level entry function - no handles, just cartesian points. Handles for subsequent editing
/// have to be added through the provided callbacks. This function does not create any
/// Cesium resources. We support a onMouseMove callback so that we don't have to redundantly calculate
/// the Cartesian3 mouse position. There is no onDelPoint since we can't delete points in enter
/// mode - we can't set the pointer position in Javascript
/// callbacks: { onEnter, onCancel, onAddPoint, onDelPoint, onMouseMove }

export function enterPolyline (points, maxPoints, callbacks) {
    let cp = new Cesium.Cartesian3(); // cached point to save allocs
    let dblClickAction = getInputAction( Cesium.ScreenSpaceEventType.LEFT_DOUBLE_CLICK);

    points.push( new Cesium.Cartesian3()); // add the mover point

    function onMouseMove(event) { // update the last point position (will redraw polyline using points)
        let idx = points.length-1;
        let p = points[idx];

        getCartesian3MousePosition(event, cp);
        p.x = cp.x;   p.y = cp.y;   p.z = cp.z;

        if (callbacks.onMouseMove) { callbacks.onMouseMove( points, idx); }
    }

    function onClick(event) {
        clearSelectedEntity();
        if (event.detail == 2) { // double click -> done entering
            clearSelectedEntity(); // Cesium likes to zoom in on double clicks
            event.preventDefault();
            resetEnterPolyline();

            if (points.length >= 1) {
                if (points.length > 1) points.pop();  // remove the mover
                if (callbacks.onEnter) callbacks.onEnter();
            }

        } else if (event.detail == 1) { // single click (but also before double click)
            getCartesian3MousePosition(event, cp);

            let p = points[points.length-1];
            p.x = cp.x;   p.y = cp.y;   p.z = cp.z;

            if (callbacks.onAddPoint) { callbacks.onAddPoint(p); }

            if (maxPoints && points.length >= maxPoints) {
                resetEnterPolyline();
                if (callbacks.onEnter) callbacks.onEnter();
            } else {
                let pMover = { ...p };
                points.push( pMover);
            }
        }
    }

    function resetEnterPolyline() {
        setDefaultCursor();
        releaseMouseClickHandler( onClick);
        releaseMouseMoveHandler( onMouseMove);
        releaseKeyDownHandler( onKeyDown);

        // we have to defer this or an ending double click still selects the handle entity
        setTimeout( ()=> setInputAction( dblClickAction, Cesium.ScreenSpaceEventType.LEFT_DOUBLE_CLICK), 200);
    }

    function onKeyDown(event) {
        if (event.code == "Delete" || event.code == "Backspace") {
            let idx = points.length-2;
            let p = points[idx];
            points.splice( idx, 1);
            if (callbacks.onDelPoint) callbacks.onDelPoint( idx, p);

        } else if (event.code == "Escape") { // exit edit alltogether
            resetEnterPolyline();
            setDefaultCursor();
            if (callbacks.onCancel) callbacks.onCancel();
        }
    }

    setCursor( "copy");
    registerMouseClickHandler( onClick);
    registerMouseMoveHandler( onMouseMove);
    registerKeyDownHandler( onKeyDown);

    removeInputAction( Cesium.ScreenSpaceEventType.LEFT_DOUBLE_CLICK); // avoid selection on double click

    return resetEnterPolyline; // so that we can cancel from the outside
}

export function enterGeoPoint (processResult) {
    let points = [];
    enterPolyline( points, 1, { onEnter: ()=> {
        let geo = Cesium.Cartographic.fromCartesian(points[0]);
        processResult( main.GeoPoint.fromLonLatRadians( geo.longitude, geo.latitude));
    } });
}

export function enterGeoLine (processResult, onMouseMove=undefined) {
    let points = [];
    let polyEntity = undefined;

    function onAddPoint (idx, p) {
        if (polyEntity === undefined) {
            setRequestRenderMode(false); // we track the mouse
            polyEntity = new Cesium.Entity( {
                polyline: polylineOpts( points),
                selectable: false
            });
            viewer.entities.add( polyEntity);
        }
    }

    function onEnter () {
        cleanUpEnter(polyEntity);

        if (points.length == 2) {
            let c0 = Cesium.Cartographic.fromCartesian(points[0]);
            let c1 = Cesium.Cartographic.fromCartesian(points[1]);

            let start = main.GeoPoint.fromLonLatRadians( c0.longitude, c0.latitude);
            let end = main.GeoPoint.fromLonLatRadians( c1.longitude, c1.latitude);

            processResult( new main.GeoLine(start, end));
        }
    }

    function onCancel() {
        cleanUpEnter(polyEntity);
        processResult(null);
    }

    enterPolyline( points, 2, {onEnter, onCancel, onAddPoint, onMouseMove});
}

function cleanUpEnter(entity) {
    if (entity) viewer.entities.remove(entity);
    setRequestRenderMode(true);
    requestRender();
}

export function enterGeoLineString (processResult) {
    let points = [];
    let polyEntity = undefined;

    function onAddPoint (idx, p) {
        if (polyEntity === undefined) {
            setRequestRenderMode(false); // we track the mouse
            polyEntity = new Cesium.Entity( {
                polyline: polylineOpts( points),
                selectable: false
            });
            viewer.entities.add( polyEntity);
        }
    }

    function onEnter () {
        cleanUpEnter(polyEntity);

        let pts = points.map( (p)=> {
            let c = Cesium.Cartographic.fromCartesian(p);
            return main.GeoPoint.fromLonLatRadians( c.longitude, c.latitude);
        });
        processResult( new main.GeoLineString(pts));
    }

    function onCancel() {
        cleanUpEnter(polyEntity);
        processResult(null);
    }

    enterPolyline( points, 0, {onEnter, onCancel, onAddPoint});
}

export function enterGeoPolygon (processResult) {
    let points = [];
    let polyEntity = undefined;

    function onAddPoint (idx, p) {
        if (polyEntity === undefined) {
            setRequestRenderMode(false); // we track the mouse
            polyEntity = new Cesium.Entity( {
                polyline: polylineOpts( points),
                polygon: polygonOpts( points),
                selectable: false
            });
            viewer.entities.add( polyEntity);
        }
    }

    function onEnter () {
        cleanUpEnter(polyEntity);

        let pts = points.map( (p)=> {
            let c = Cesium.Cartographic.fromCartesian(p);
            return main.GeoPoint.fromLonLatRadians( c.longitude, c.latitude);
        });
        processResult( new main.GeoPolygon(pts));
    }

    function onCancel() {
        cleanUpEnter(polyEntity);
        processResult(null);
    }

    enterPolyline( points, 0, {onEnter, onCancel, onAddPoint});
}

// minimal environment to enter a GeoRect with outline&fill rendering (no editing/handles)
export function enterGeoRect (processResult) {
    let rect = new Cesium.Rectangle();
    let points = [];
    let rectEntity = undefined;

    function onAddPoint (pGeo) {
        cleanUpEnter(rectEntity);

        if (rectEntity === undefined) {
            setRequestRenderMode(false); // we track the mouse
            rectEntity = new Cesium.Entity( {
                polyline: polylineOpts( points),
                polygon: polygonOpts( points),
                selectable: false
            });
            viewer.entities.add( rectEntity);
        }
    }

    function onEnter () {
        if (rectEntity) viewer.entities.remove(rectEntity);
        processResult( main.GeoRect.fromWSENdeg( rect.west, rect.south, rect.east, rect.north));
    }

    function onCancel() {
        cleanUpEnter(rectEntity);
        processResult(null);
    }

    enterRect( rect, points, { onEnter, onCancel, onAddPoint });
}

function polylineOpts (points) {
    return {
        positions: new Cesium.CallbackProperty( () => points, false),
        clampToGround: true,
        width: 2,
        material: Cesium.Color.RED
    };
}

function polygonOpts (points) {
    return {
        hierarchy: new Cesium.CallbackProperty( () => new Cesium.PolygonHierarchy( points)),
        material: Cesium.Color.RED.withAlpha(0.2)
    };
}

/// low level Rectangle entry - no Cesium assets, just entering two points and updating a cartographic rectangle
/// and the 5 element cartesian point array.
/// callbacks { onEnter, onCancel, onAddPoint, onMouseMove }
export function enterRect (rect, points, callbacks) {
    let cp2 = new Cesium.Cartographic();
    let p0 = undefined;  // 1st corner of rect
    if (points === undefined) points = Cesium.Cartesian3.fromDegreesArray([0,0, 0,0, 0,0, 0,0, 0,0]);
    if (rect == undefined) rect = new Cesium.Rectangle();

    function onMouseMove(event) {
        let p = getCartographicMousePosition(event, cp2);
        if (p0) {
            setRectFromCornerPoints( rect, p0, p);
            cartesian3ArrayFromRadiansRect(rect, points);
        }

        if (callbacks.onMouseMove) callbacks.onMouseMove( p);
    }

    function onClick(event) {
        clearSelectedEntity();
        let p = getCartographicMousePosition(event);
        if (p) {
            if (event.detail == 1) { // ignore double click
                if (p0 === undefined) { // first corner
                    p0 = p;

                    setRectFromCornerPoints( rect, p0, p0);
                    cartesian3ArrayFromRadiansRect( rect, points);
                    if (callbacks.onAddPoint) callbacks.onAddPoint( p);

                } else { // 2nd corner - this terminates the entry
                    setRectFromCornerPoints( rect, p0, p);
                    cartesian3ArrayFromRadiansRect( rect, points);
                    if (callbacks.onAddPoint) callbacks.onAddPoint( p);

                    resetEnterRect();
                    if (callbacks.onEnter) callbacks.onEnter( util.rectToDegrees(rect));
                }
            }
        }
    }

    function onKeyDown(event) {
        if (event.code == "Escape") { // exit edit alltogether
            resetEnterRect();
            if (callbacks.onCancel) callbacks.onCancel();
        }
    }

    function resetEnterRect() {
        setDefaultCursor();
        releaseMouseMoveHandler( onMouseMove);
        releaseMouseClickHandler( onClick);
        releaseKeyDownHandler( onKeyDown);
    }

    setCursor("copy");
    registerMouseMoveHandler( onMouseMove);
    registerMouseClickHandler( onClick);
    registerKeyDownHandler( onKeyDown);

    return resetEnterRect;
}

export function setRectFromCornerPoints (rect, p0, p1) {
    rect.west = Math.min( p0.longitude, p1.longitude);
    rect.south = Math.min( p0.latitude, p1.latitude);
    rect.east = Math.max( p0.longitude, p1.longitude);
    rect.north = Math.max( p0.latitude, p1.latitude);
}

export function enterGeoCircle (processResult) {
    let pCenter = undefined;
    let radius = 0.0;

    let circleEntity = undefined;
    let points = [];

    function cleanUp() {
        if (circleEntity) viewer.entities.remove(circleEntity);
    }

    function onAddPoint (pGeo) {
        //cleanUpEnter(circleEntity);

        if (circleEntity === undefined) {
            pCenter = pGeo.clone();
            setRequestRenderMode(false); // we track the mouse

            circleEntity = new Cesium.Entity( {
                position: new Cesium.CallbackProperty( () => points[0], false),
                ellipse: {
                    semiMajorAxis: new Cesium.CallbackProperty( () => radius, false),
                    semiMinorAxis: new Cesium.CallbackProperty( () => radius, false),
                    fill: true,
                    material: Cesium.Color.RED.withAlpha(0.2),
                    //outline: true,
                    //outlineColor: Cesium.Color.RED,
                    //outlineWidth: 5,
                    //height: 0.0
                },
                polyline: polylineOpts( points),
                selectable: false
            });
            viewer.entities.add( circleEntity);


        } else {
            updateRadius(pGeo);  // update radius
        }
    }

    function updateRadius (pGeo){
        if (pCenter) {
            radius = util.gcDistanceBetweenECEF (points[0], points[1]);
            if (circleEntity) {
                circleEntity.ellipse.semiMajorAxis = radius;
                circleEntity.ellipse.semiMinorAxis = radius;
            }
        }
    }

    function onEnter () {
        cleanUp();
        let geo = util.ecefToGeo(pCenter.x, pCenter.y, pCenter.z);
        processResult( new main.GeoCircle( util.toDegrees(geo.lon), util.toDegrees(geo.lat), radius));
    }

    function onCancel() {
        cleanUp();
        processResult(null);
    }

    enterPolyline( points, 2, { onEnter, onCancel, onAddPoint, onMouseMove: updateRadius });
}

/* #endregion geo entry */

export function cartesianToCartographicDegrees (p) {
    return cartographicToDegrees( Cesium.Cartographic.fromCartesian(p));
}

export function cartographicToDegrees (p) {
    return { latitude: Cesium.Math.toDegrees(p.latitude), longitude: Cesium.Math.toDegrees(p.longitude), height: p.height };
}

export function cartesian3ArrayFromRadiansRect (rect, arr=null) {
    let a = arr ? arr : new Array(5);

    a[0] = Cesium.Cartesian3.fromRadians( rect.west, rect.south);
    a[1] = Cesium.Cartesian3.fromRadians( rect.east, rect.south);
    a[2] = Cesium.Cartesian3.fromRadians( rect.east, rect.north);
    a[3] = Cesium.Cartesian3.fromRadians( rect.west, rect.north);
    a[4] = a[0];

    return a;
}

export function cartesian3ArrayFromDegreesRect (rect, arr=null) {
    let a = arr ? arr : new Array(5);

    a[0] = Cesium.Cartesian3.fromDegrees( rect.west, rect.south);
    a[1] = Cesium.Cartesian3.fromDegrees( rect.east, rect.south);
    a[2] = Cesium.Cartesian3.fromDegrees( rect.east, rect.north);
    a[3] = Cesium.Cartesian3.fromDegrees( rect.west, rect.north);
    a[4] = a[0];

    return a;
}

export function withinRect(latDeg, lonDeg, degRect) {
    return (lonDeg >= degRect.west) && (lonDeg <= degRect.east) && (latDeg >= degRect.south) && (latDeg <= degRect.north);
}

export function getHprFromQuaternion (qx, qy, qz, w) {
    let q = new Cesium.Quaternion( qx, qy, qz, w);
    return Cesium.HeadingPitchRoll.fromQuaternion(q);
}

export function getEnuRotFromQuaternion (qx, qy, qz, w) {
    let q = new Cesium.Quaternion( qx, qy, qz, w);
    let qRot = Cesium.Quaternion.inverse(q, new Cesium.Quaternion());
    return Cesium.Matrix3.fromQuaternion( qRot);
}

// center is Cartesian3
export function circleOutline (center,radius) {
    //let axis = Cesium.Caresian3.normalize( center, new Cartesian3()); // the rotation axis unit vec

    // the rotation quaternion
    let q = Cesium.Quaternion.fromAxisAngle(center, util.toRadians(5)); // we approximate in 5deg steps (72 vertices)
    let b = new Cesium.Cartesian3( q.x, q.y, q.z); // the vector part of the rotation quaternion
    let b2 = b.x*b.x + b.y*b.y + b.z*b.z;
    let qwb2 = q.w * q.w - b2;
    let qw2 = q.w*2;

    // compute start point on circle (on parallel -> same z as center)
    // we assume the radius is the distance on the sphere
    // we have to divide by the radius of the parallel at the z position
    let a = radius / (Math.sqrt(util.meanEarthRadius*util.meanEarthRadius - center.z*center.z));
    let sin_a = Math.sin(a);
    let cos_a = Math.cos(a);

    let v = new Cesium.Cartesian3(
        center.x * cos_a - center.y * sin_a,
        center.x * sin_a + center.y * cos_a,
        center.z
    );

    let r1 = new Cesium.Cartesian3();
    let r2 = new Cesium.Cartesian3();
    let r3 = new Cesium.Cartesian3();
    let r4 = new Cesium.Cartesian3();

    let vertices = [v];

    // now rotate p around center in 5 deg steps
    for (let i=0; i<72; i++) {
        let dot2 = Cesium.Cartesian3.dot( v, b) * 2;
        let cross = Cesium.Cartesian3.cross( b, v, r1);

        let v1 = Cesium.Cartesian3.multiplyByScalar( v, qwb2, r2);
        let v2 = Cesium.Cartesian3.multiplyByScalar( b, dot2, r3);
        let v3 = Cesium.Cartesian3.multiplyByScalar( cross, qw2, r4);

        v = new Cesium.Cartesian3(
            v1.x + v2.x + v3.x,
            v1.y + v2.y + v3.y,
            v1.z + v2.z + v3.z
        );

        vertices.push(v);
    }
    vertices.push( vertices[0]); // close polygon

    return vertices;
}



function setCesiumContainerVisibility (isVisible) {
    document.getElementById("cesiumContainer").style.visibility = isVisible;
}

// return object suitable to set a Point3D from the current camera position
function withCurrentCameraPosition (callback) {
    let pos = viewer.camera.positionCartographic;
    callback({
        lon: Math.round( Cesium.Math.toDegrees(pos.longitude) * 10000) / 10000, // round to 4 decimals
        lat: Math.round( Cesium.Math.toDegrees(pos.latitude) * 10000) / 10000,
        alt: Math.round(pos.height)
    });
}

// a hack to prevent rendering delays when reloading polyline workers
function keepPolylineWorkersAlive () {
    viewer.entities.add(
        new Cesium.Entity({
            name: 'dummy line to keep polyline web worker alive',
            polyline: {
                positions: [new Cesium.Cartesian3(0, 0, 0), new Cesium.Cartesian3(1, 1, 1)],
                arcType: Cesium.ArcType.NONE, // required, or runtime error
                material: new Cesium.PolylineDashMaterialProperty({color: Cesium.Color.CYAN}), // required, or else no worker!
            },
        }),
    );
}

/* #region share interface ***********************************************************************************/

function handleShareMessage (msg) {
    if (msg.SHARE_INITIALIZED) { // we get that no matter what the share implementation is
        updateSharedViewPositions();

    } else if (main.isShareInitialized()) { // otherwise we still get a SHARE_INITIALIZED
        if (msg.setShared) {
            let sharedItem = msg.setShared;
            if (sharedItem.key.match(VIEW_PATTERN)) {
                let sharedVal = sharedItem.value;
                if (sharedVal.type == "GeoPoint3") {
                    let p = sharedVal.data;
                    let newPos = new CameraPosition( sharedItem.key, p.lon, p.lat, p.alt, sharedItem.isLocal);

                    positions.set( sharedItem.key, newPos);
                    ui.sortInTreeItem( positionsView, newPos, sharedItem.key);
                    //updatePositionsView();
                }
            }
        } else if (msg.removeShared) {
            let key = msg.removeShared;
            if (positions.has(key)) {
                positions.delete(key);
                ui.removeTreeItemPath( positionsView, key);
                //updatePositionsView();
            }
        }
    }
}

function handleSyncMessage (msg) {
    if (msg.updateCamera) {
        setCamera( msg.updateCamera);
    }
    //... and more to follow
}

/* #endregion share interface */
