import * as util from "../odin_server/ui_util.js";
import * as data from "../odin_server/ui_data.js";
import * as ui from "../odin_server/ui.js";
import * as dialogs from "../odin_server/ui_dialogs.js";
import * as code from "../odin_server/ui_code_input.js";
import * as wnd from "../odin_server/ui_windows.js";

const TEST_IMAGE = "./asset/odin_server/fire.webp";

const NML_TEXT=
`! this is a sample namelist
&PHYSICS
    USE_RADIATION = .TRUE.
    TIMESTEP      = 0.025D0
    SCHEME_NAME   = 'RRTMG'
    LEVELS(1:3)   = 10, 20, 30
    CO2_PPM       = 415.0e0     ! background CO2 in ppm
/`;

const JSON_TEXT=
`{
  "name": "code-input.js demo",
  "version": 2,
  "stable": true,
  "deprecated": false,
  "homepage": null,
  "tags": ["editor", "json", "no-dependencies"],
  "stats": {
    "stars": 481,
    "rating": 4.8,
    "downloads": 1.2e5
  }
}`;

const WKT_TEXT=
`SRID=4326;POLYGON ((-122.2 37.3, -122.1 37.3, -122.1 37.4, -122.2 37.4, -122.2 37.3))
MULTIPOINT Z ((-122.15 37.35 120), (-122.12 37.32 95.5))
LINESTRING EMPTY`;

const YAML_TEXT=
`# this is a sample YAML document
---
name: "code-input.js demo"
version: 2
stable: true
homepage: null
tags: [editor, yaml, no-dependencies]
defaults: &defaults
  timeout: 30
  rating: 4.8
server:
  <<: *defaults
  hosts:
    - alpha
    - port: 9009     # trailing comment
      tls: false
  note: |
    block scalar text with: colon
    and # no comment
  id: !!str 0042
...`;

class Entry {
    constructor(date, lat, lon) {
        this.date = date;
        this.lat = lat;
        this.lon = lon;
    }
}

let textEntry = undefined;
let list1View = undefined;
let choice = undefined;
let nmlCode = undefined;
let wktCode = undefined;
let jsonCode = undefined;
let yamlCode = undefined;
let slider = undefined;
let viewPointWindow = undefined;
let labelWindow = undefined;
let annotationWindow = undefined;
let savedPath = undefined; // last result of the save path dialog
let annotationAttributes = undefined; // YAML source of saved annotation attributes (panel is collapsed if none)
const ANNOTATION_TEMPLATE = // placeholder for annotation attributes
`incident: smoke
confidence: 0.8
labeled_by: tester
notes: |
  early smoke column behind ridge
`;
let labelRects = [ // relative image coordinates [0,1], top left / bottom right
    { x0: 0.10, y0: 0.15, x1: 0.35, y1: 0.45, cls: 0 },
    { x0: 0.55, y0: 0.30, x1: 0.80, y1: 0.70, cls: 1 }
];

createIcon();
createWindow();

initList1View();

initData();

function createIcon() {
  return ui.Icon("./asset/odin_server/img.svg", (e)=> ui.toggleWindow(e,'test'), "UI Test");
}

function createWindow() {
  return ui.Window("UI Test", "test", "./asset/odin_server/img.svg")(
      ui.Panel("panel 1", true)(
        (textEntry = ui.TextInput("area","orbital.bounds", "20rem", { placeHolder: "enter lat,lon bounds", changeAction: setAreaFromInput, isFixed: true })),
        (list1View = ui.List("list1", 8, selectEntry)),
        (choice = ui.Choice("chose", "test.cb")),
        // all inputs have their sample text as placeholder, WKT and YAML start empty (Alt+Enter turns the placeholder into input)
        ui.TabbedContainer()(
            ui.Tab("NML", true)( (nmlCode = code.CodeInput(null, "nml-highlight", "fortran-namelist", "30rem", "12lh", NML_TEXT)) ),
            ui.Tab("WKT", false)( (wktCode = code.CodeInput(null, "wkt-highlight", "WKT", "30rem", "12lh", WKT_TEXT)) ),
            ui.Tab("JSON", false)( (jsonCode = code.CodeInput(null, "json-highlight", "JSON", "30rem", "12lh", JSON_TEXT)) ),
            ui.Tab("YAML", false)( (yamlCode = code.CodeInput(null, "yaml-highlight", "YAML", "30rem", "12lh", YAML_TEXT)) )
        ),
        (slider = ui.initSlider("alpha", "slider", sliderChanged, 0, 1, 0.1, util.f_2, 0.5))
    ),
    ui.Panel("image windows", true)(
        ui.RowContainer()(
            ui.Button("viewpoint", toggleViewPointWindow),
            ui.Button("label", toggleLabelWindow),
            ui.Button("annotate", toggleAnnotationWindow)
        )
    ),
    ui.Panel("dialogs", false)(
        ui.RowContainer()(
            ui.Button("save path", openSavePathDialog)
        )
    )
  )
}

function initList1View() {
  ui.setListItemDisplayColumns(list1View, ["fit", "header"], [
      { name: "lat", tip: "latitude", width: "6em", attrs: ["fixed", "alignRight"], map: e => util.formatFloat(e.lat, 4), edit: editLat },
      { name: "lon", tip: "longitude", width: "7rem", attrs: ["fixed", "alignRight"], map: e => util.formatFloat(e.lon, 4) },
      { name: "date", width: "10rem", attrs: ["fixed", "alignRight"], map: e => util.toLocalMDHMSString(e.date), edit: editDate }
  ]);
}

function initData() {
    ui.setChoiceItems(choice, ["WindNinja", "Wx 10m", "Wx 80m"], 0);

    let list = [
        new Entry(Date.now(), 37.12345, -121.45678),
        new Entry(Date.now() + 3600000, 38.4321, -122.1112)
    ];
    ui.setListItems(list1View, list);

    ui.setField(textEntry, "-121.9, 36.9, -121.6, 37.2");

    nmlCode.value = NML_TEXT;
    jsonCode.value = JSON_TEXT;
}

function selectEntry(e) {
    console.log("selected: ", e);
}

function setAreaFromInput() {
    console.log("@@ not yet");
}

function editLat(event) {
    ui.editListItemField(event.target, (item, newValue) => {
        let newLat = util.parseLatitude(newValue);
        if (!isNaN(newLat)) {
            item.lat = newLat;
        } else {
            ui.beep();
            dialogs.alert("invalid latitude input - enter float value");
        }
    });
}

function editDate(event) {
    ui.editListItemField(event.target, (item, newValue) => {
        let newDate = util.parseDtg(newValue);
        if (!isNaN(newDate)) {
            item.date = newDate;
        } else {
            ui.beep();
            dialogs.alert("invalid date input - enter 'mm/dd HH:MM:SS");
        }
    });
}

function sliderChanged(event) {
    console.log("slider changed", event);
}

//--- image windows

function toggleViewPointWindow(event) {
    if (viewPointWindow) {
        viewPointWindow.close(); // this calls the closeAction, which resets viewPointWindow
    } else {
        viewPointWindow = new wnd.ViewPointImageWindow(
            "ViewPoint Image", null,
            () => { console.log("viewpoint window closed"); viewPointWindow = undefined; },
            TEST_IMAGE, null, // no initial caption
            800, 600,
            event.clientX + 50, 50, //event.clientY + 10,
            undefined, undefined, undefined, // default scale range
            (pos) => console.log("viewpoint: ", pos)
        );

        setTimeout(() => {
            viewPointWindow.setCaption("this is a magically appearing/disappearing caption"); // now you see me
            setTimeout(() => viewPointWindow.setCaption(null), 3000); // now you don't
        }, 3000);
    }
}

function toggleLabelWindow(event) {
    if (labelWindow) {
        labelWindow.close();
    } else {
        labelWindow = new wnd.LabelImageWindow(
            "Label Image", null,
            () => { console.log("label window closed"); labelWindow = undefined; },
            TEST_IMAGE, "drag handles/rects, add, del, clear, save",
            labelRects,
            (rects) => { labelRects = rects; console.log("saved rects: ", JSON.stringify(rects)); },
            800, 600, event.clientX + 30, event.clientY + 30
        );
    }
}

// logical root "data" is mapped to $ODIN_ROOT/data by the TestUiService get-paths route
const MOD_PATH = "test_ui::TestUiService";

async function openSavePathDialog(event) {
    let path = await dialogs.savePath( MOD_PATH, "data", savedPath ? savedPath.split("/").pop() : "annotations.yaml",
                                       { message: "select directory and enter filename (can have prepended dirs)" });
    if (path) savedPath = path;
    console.log("save path: ", path);
}

function toggleAnnotationWindow(event) {
    if (annotationWindow) {
        annotationWindow.close();
    } else {
        annotationWindow = new wnd.AnnotationImageWindow(
            "Annotate Image", null,
            () => { console.log("annotation window closed"); annotationWindow = undefined; },
            TEST_IMAGE, "track viewpoint, label rects, edit attributes, save",
            {
                rects: labelRects,
                attributes: annotationAttributes, // without attributes the panel is initially collapsed
                attributesPlaceholder: ANNOTATION_TEMPLATE,  // Alt+Enter in the empty input turns it into input
                trackAction: (pos) => console.log("viewpoint: ", pos),
                saveAction: (data) => {
                    labelRects = data.rects;
                    annotationAttributes = data.attributes;
                    console.log("saved annotation: ", JSON.stringify(data));
                }
            },
            800, 750, event.clientX + 30, event.clientY + 30
        );
    }
}
