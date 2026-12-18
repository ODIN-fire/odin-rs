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

// testbed for UI components that interact with the virtual globe (served by the `test_cesium_ui` binary). This is
// the globe counterpart of odin_server/assets/test_ui.js: interactive geo entry (odin_cesium.js `enterGeo*`), geo
// editors (editor.js `editGeo*`), GeoEntryGroups with globe picking, spotlight windows and dialogs on top of the
// Cesium canvas, and globe mouse/key event handlers

import * as util from "../odin_server/ui_util.js";
import * as ui from "../odin_server/ui.js";
import * as dialogs from "../odin_server/ui_dialogs.js";
import * as wnd from "../odin_server/ui_windows.js";
import * as main from "../odin_server/main.js";
import * as odinCesium from "./odin_cesium.js";
import * as editor from "./editor.js";

const TEST_IMAGE = "./asset/odin_server/fire.webp";

const ANNOTATION_TEMPLATE = // placeholder for annotation attributes (Alt+Enter turns it into input)
`incident: smoke
confidence: 0.8
labeled_by: tester
`;

const DIR_TEMPLATE = // placeholder for directory attributes
`description:
event:
date:
`;

// the geo types we can enter and edit: type -> { label, enter (odin_cesium.js), edit (editor.js) }
const GEO_TYPES = [
    { type: main.GEO_POINT,       label: "point",    enter: odinCesium.enterGeoPoint,      edit: editor.editGeoPoint },
    { type: main.GEO_LINE,        label: "line",     enter: odinCesium.enterGeoLine,       edit: editor.editGeoLine },
    { type: main.GEO_LINE_STRING, label: "polyline", enter: odinCesium.enterGeoLineString, edit: editor.editGeoLineString },
    { type: main.GEO_POLYGON,     label: "polygon",  enter: odinCesium.enterGeoPolygon,    edit: editor.editGeoPolygonExterior },
    { type: main.GEO_RECT,        label: "rect",     enter: odinCesium.enterGeoRect,       edit: editor.editGeoRect },
    { type: main.GEO_CIRCLE,      label: "circle",   enter: odinCesium.enterGeoCircle,     edit: editor.editGeoCircle },
];

const RESULT_COLOR = Cesium.Color.YELLOW;
const RESULT_FILL = Cesium.Color.YELLOW.withAlpha(0.2);

var results = new Map(); // type -> last entered/edited value
var dataSource = undefined; // created once the viewer is ready
var log = [];

var annotationWindow = undefined;
var annotationRects = [];
var annotationAttributes = undefined;
var attributesWindow = undefined;
var dirAttributes = undefined;
var snapshotWindow = undefined;
var snapshotPaths = [ "fires", "fires/czu", "smoke" ];

var mouseMoveHandler = undefined;
var mouseClickHandler = undefined;
var keyDownHandler = undefined;

createIcon();
createWindow();

odinCesium.viewerReadyPromise.then( () => {
    dataSource = odinCesium.createDataSource( "test_cesium_ui", true);
});

console.log("test_cesium_ui initialized");

//--- UI

function createIcon() {
    return ui.Icon( "./asset/odin_cesium/editor.svg", (e)=> ui.toggleWindow(e,'globe_test'), "Globe UI Test");
}

function createWindow() {
    return ui.Window( "Globe UI Test", "globe_test", "./asset/odin_cesium/editor.svg")(
        ui.Panel( "geo entry (odin_cesium.js)", true)(
            ui.RowContainer()(
                ...GEO_TYPES.map( gt => ui.Button( gt.label, () => enterGeo( gt)))
            ),
            ui.Label( "click on globe to add points, Enter to complete, Esc to cancel")
        ),
        ui.Panel( "geo editors (editor.js)", true)(
            ui.RowContainer()(
                ...GEO_TYPES.map( gt => ui.Button( gt.label, () => editGeo( gt)))
            ),
            ui.Label( "edits the last result of the respective type (if any)")
        ),
        ui.Panel( "geo entry groups", false)(
            ui.GeoRectEntryGroup( "globe_test.area", {
                pick: (setValue) => odinCesium.enterGeoRect( setValue),
                keySuggestion: "test/rect/",
                onChange: (v, src) => { logMsg( `area ${src}: ${fmt( main.GEO_RECT, v)}`); setResult( main.GEO_RECT, v); },
                zoom: zoomToRect,
                clear: () => setResult( main.GEO_RECT, null)
            }),
            ui.GeoPointEntryGroup( "globe_test.point", {
                pick: (setValue) => odinCesium.enterGeoPoint( setValue),
                keySuggestion: (p) => `test/point/${p.lon.toFixed(2)}_${p.lat.toFixed(2)}`,
                onChange: (v, src) => { logMsg( `point ${src}: ${fmt( main.GEO_POINT, v)}`); setResult( main.GEO_POINT, v); }
            })
        ),
        ui.Panel( "spotlight windows & dialogs", false)(
            ui.RowContainer()(
                ui.Button( "annotate", toggleAnnotationWindow),
                ui.Button( "attributes", toggleAttributesWindow),
                ui.Button( "snapshot", toggleSnapshotWindow)
            ),
            ui.RowContainer()(
                ui.Button( "alert", () => dialogs.alert( "this is an alert on top of the globe")),
                ui.Button( "confirm", async () => logMsg( `confirm: ${await dialogs.confirm( "do you confirm?")}`)),
                ui.Button( "prompt", async () => logMsg( `prompt: ${await dialogs.prompt( "enter some text", "default")}`))
            )
        ),
        ui.Panel( "globe events", false)(
            ui.RowContainer()(
                ui.CheckBox( "mouse pos", toggleMouseMove),
                ui.CheckBox( "clicks", toggleMouseClick),
                ui.CheckBox( "keys", toggleKeyDown)
            ),
            ui.VarText( "", "globe_test.mouse_pos", "24rem")
        ),
        ui.Panel( "results", true)(
            ui.TextArea( "globe_test.log", "32rem", "8lh", { isDisabled: true, isFixed: true }),
            ui.RowContainer()(
                ui.Button( "zoom", zoomToResults),
                ui.Button( "clear results", clearResults),
                ui.Button( "clear log", () => { log = []; ui.setTextAreaContent( "globe_test.log", ""); })
            )
        )
    );
}

function logMsg (msg) {
    log.push( msg);
    if (log.length > 100) log.shift();
    ui.setTextAreaContent( "globe_test.log", log.join("\n"));
    console.log( msg);
}

function fmt (type, v) {
    return v ? main.formatShareValue( type, v) : "-";
}

//--- geo entry and editing

function enterGeo (gt) {
    logMsg( `enter ${gt.label}..`);
    gt.enter( (v) => {
        logMsg( `entered ${gt.label}: ${fmt( gt.type, v)}`);
        if (v) setResult( gt.type, v);
    });
}

function editGeo (gt) {
    let v = results.get( gt.type) || null;
    logMsg( `edit ${gt.label}: ${fmt( gt.type, v)}`);
    gt.edit( v, (res) => {
        logMsg( `edited ${gt.label}: ${fmt( gt.type, res)}`);
        if (res) setResult( gt.type, res);
    });
}

function setResult (type, v) {
    if (v) results.set( type, v); else results.delete( type);
    showResults();
}

function clearResults () {
    results.clear();
    showResults();
}

function showResults () {
    if (!dataSource) return;
    dataSource.entities.removeAll();
    for (const [type, v] of results) {
        let e = resultEntity( type, v);
        if (e) dataSource.entities.add( e);
    }
    odinCesium.requestRender();
}

function positions (points) {
    return points.map( p => Cesium.Cartesian3.fromDegrees( p.lon, p.lat));
}

// note we don't set heights for ground polygons (they are draped on terrain)
function resultEntity (type, v) {
    switch (type) {
        case main.GEO_POINT:
            return new Cesium.Entity({ position: Cesium.Cartesian3.fromDegrees( v.lon, v.lat),
                point: { pixelSize: 8, color: RESULT_COLOR, heightReference: Cesium.HeightReference.CLAMP_TO_GROUND } });
        case main.GEO_LINE:
            return new Cesium.Entity({ polyline: { positions: positions( [v.start, v.end]), clampToGround: true, width: 2, material: RESULT_COLOR } });
        case main.GEO_LINE_STRING:
            return new Cesium.Entity({ polyline: { positions: positions( v.points), clampToGround: true, width: 2, material: RESULT_COLOR } });
        case main.GEO_POLYGON:
            return new Cesium.Entity({ polygon: { hierarchy: positions( v.exterior), material: RESULT_FILL, outline: false },
                polyline: { positions: positions( [...v.exterior, v.exterior[0]]), clampToGround: true, width: 2, material: RESULT_COLOR } });
        case main.GEO_RECT:
            return new Cesium.Entity({ rectangle: { coordinates: Cesium.Rectangle.fromDegrees( v.west, v.south, v.east, v.north), material: RESULT_FILL },
                polyline: { positions: positions( [{lon: v.west, lat: v.south}, {lon: v.east, lat: v.south}, {lon: v.east, lat: v.north},
                                                   {lon: v.west, lat: v.north}, {lon: v.west, lat: v.south}]),
                            clampToGround: true, width: 2, material: RESULT_COLOR } });
        case main.GEO_CIRCLE:
            return new Cesium.Entity({ position: Cesium.Cartesian3.fromDegrees( v.lon, v.lat),
                ellipse: { semiMajorAxis: v.radius, semiMinorAxis: v.radius, material: RESULT_FILL } });
        default:
            return undefined;
    }
}

function zoomToRect (r) {
    if (r) {
        let rect = Cesium.Rectangle.fromDegrees( r.west, r.south, r.east, r.north);
        odinCesium.zoomTo( odinCesium.viewer.camera.getRectangleCameraCoordinates( rect));
    }
}

function zoomToResults () {
    if (dataSource && dataSource.entities.values.length > 0) odinCesium.viewer.flyTo( dataSource);
}

//--- spotlight windows

function toggleAnnotationWindow (event) {
    if (annotationWindow) {
        annotationWindow.close();
    } else {
        annotationWindow = new wnd.AnnotationImageWindow(
            "Annotate Image", null,
            () => { logMsg( "annotation window closed"); annotationWindow = undefined; },
            TEST_IMAGE, "label rects, attributes, save - check globe interaction while open",
            {
                rects: annotationRects,
                attributes: annotationAttributes,
                attributesPlaceholder: ANNOTATION_TEMPLATE,
                trackAction: (pos) => ui.setVarText( "globe_test.mouse_pos", pos ? `image: ${util.f_3.format( pos.x)}, ${util.f_3.format( pos.y)}${pos.isFrozen ? " (frozen)" : ""}` : ""),
                saveAction: (data) => {
                    annotationRects = data.rects;
                    annotationAttributes = data.attributes;
                    logMsg( `saved annotation: ${JSON.stringify( data)}`);
                }
            },
            700, 650, event.clientX + 30, 50
        );
    }
}

function toggleAttributesWindow (event) {
    if (attributesWindow) {
        attributesWindow.close();
    } else {
        attributesWindow = new wnd.AttributesWindow( "Directory Attributes", null,
            () => { logMsg( "attributes window closed"); attributesWindow = undefined; },
            {
                attributes: dirAttributes,
                placeholder: DIR_TEMPLATE,
                caption: "test/dir",
                x: event.clientX + 30, y: 80,
                saveAction: (attrs) => { dirAttributes = attrs; logMsg( `saved attributes:\n${attrs}`); }
            }
        );
    }
}

// a RectSnapshotWindow whose area is picked on the globe. Paths are only kept locally (no server side snapshot dir)
function toggleSnapshotWindow (event) {
    if (snapshotWindow) {
        snapshotWindow.close();
    } else {
        snapshotWindow = new wnd.RectSnapshotWindow( "Snapshot", "globe_test.snapshot", {
            paths: snapshotPaths,
            filename: "test_snapshot",
            actionLabel: "capture",
            area: {
                pick: (setValue) => odinCesium.enterGeoRect( setValue),
                zoom: zoomToRect,
                onChange: (rect) => setResult( main.GEO_RECT, rect)
            },
            action: async (path, filename, w) => {
                logMsg( `capture ${path}/${filename} for area ${fmt( main.GEO_RECT, w.getArea())}`);
                await new Promise( (resolve) => setTimeout( resolve, 500)); // simulate server request
            },
            addPath: async (path) => {
                if (!snapshotPaths.includes( path)) snapshotPaths = [...snapshotPaths, path].sort();
                return { paths: snapshotPaths };
            },
            validateFilename: (path, filename) => (filename === "exists") ? "file exists" : null,
            closeAction: () => { logMsg( "snapshot window closed"); snapshotWindow = undefined; },
            x: event.clientX + 30, y: 120
        });
    }
}

//--- globe event handlers

function toggleMouseMove (event) {
    if (ui.isCheckBoxSelected( event.target)) {
        mouseMoveHandler = (e) => {
            let p = odinCesium.getCartographicMousePosition( e);
            ui.setVarText( "globe_test.mouse_pos",
                p ? `lon: ${util.f_4.format( util.toDegrees( p.longitude))}, lat: ${util.f_4.format( util.toDegrees( p.latitude))}, h: ${Math.round( p.height)}m` : "");
        };
        odinCesium.registerMouseMoveHandler( mouseMoveHandler);
    } else {
        odinCesium.releaseMouseMoveHandler( mouseMoveHandler);
        mouseMoveHandler = undefined;
        ui.setVarText( "globe_test.mouse_pos", "");
    }
}

function toggleMouseClick (event) {
    if (ui.isCheckBoxSelected( event.target)) {
        mouseClickHandler = (e) => {
            let p = odinCesium.getCartographicMousePosition( e);
            let mods = [e.altKey && "Alt", e.ctrlKey && "Ctrl", e.shiftKey && "Shift", e.metaKey && "Meta"].filter( m => m).join("+");
            logMsg( `click${mods ? " " + mods : ""}: ${p ? util.f_4.format( util.toDegrees( p.longitude)) + ", " + util.f_4.format( util.toDegrees( p.latitude)) : "outside globe"}`);
        };
        odinCesium.registerMouseClickHandler( mouseClickHandler);
    } else {
        odinCesium.releaseMouseClickHandler( mouseClickHandler);
        mouseClickHandler = undefined;
    }
}

function toggleKeyDown (event) {
    if (ui.isCheckBoxSelected( event.target)) {
        keyDownHandler = (e) => {
            let mods = [e.altKey && "Alt", e.ctrlKey && "Ctrl", e.shiftKey && "Shift", e.metaKey && "Meta"].filter( m => m).join("+");
            logMsg( `key: ${mods ? mods + "+" : ""}${e.code} ('${e.key}')`);
        };
        odinCesium.registerKeyDownHandler( keyDownHandler);
    } else {
        odinCesium.releaseKeyDownHandler( keyDownHandler);
        keyDownHandler = undefined;
    }
}
