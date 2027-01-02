# ODIN Web Client User Interface Library

<img class="left" src="../img/ui_widgets.png" width="30%">

`odin-rs` comes with its own web client user interface library that provides the common UI widgets (`Window`, `List`, `CheckBox` etc.).
The basic reasons why we do not use available 3rd party libraries is laid out in [design principles](../design_principles.md) but
there are also application specific ones, namely:

(a) UI components have to be compact. Normally UI libraries are for rendering full web pages but in ODIN web applications the main
information is the geospatial display (virtual globe) that forms the background of the page. UI elements should not distract from
this and have to support moving them around. Our use case is much closer to a traditional desktop user interface (inside a browser
page) than it is to normal web page design.

(b) UI widgets have to support structured, dynamic data. The main use of UI components in `odin-rs` web applications is to display
layer specific alphanumeric data that can be dynamically updated through a websocket, and to control the CesiumJS / WebGL
rendering of selected data items. If widgets only work with basic, generic types such as strings and numbers it would require
a large amount of glue/adapter code in respective JS modules of such layers, which would be especially error prone in the context
of layer specific data items that are asynchronously updated at a high rate (e.g. for object tracking). This is particularly addressed
by our `List` widget. 

(c) Theme support. We not only want to support a wide range of display sizes/resolutions and OS platforms (possibly with native UI 
resemblance). Since we also target in-field applications there needs to be the end-user capability to choose between day/night displays
and high/low contrast modes. This requires extensive configuration support both on the server and locally on clients.

The `ui.js` module implements our library as a `odin_server` [asset](../odin_build/odin_build.md). It uses a fairly straight-forward
[DOM](https://developer.mozilla.org/en-US/docs/Web/API/Document_Object_Model) manipulation through Javascript in which each of its
components is represented by a [`DIV`](https://developer.mozilla.org/en-US/docs/Web/HTML/Element/div) element with `odin-rs` specific
class names such as `ui_window` or `ui_list`. The UI layout could be specified in a plain [HTML](https://developer.mozilla.org/en-US/docs/Web/HTML) document (if it has a post-load script that calls `initializeWindow(e)`) but this is not the usual case.
To keep (structural) layout, UI state and respective functions in one place we recommend using the layer specific JS modules for
all these aspects. This means UI components do not appear in the static HTML document source but are dynamically added when respective
JS modules get initialized.

The `ui.js` module uses the`ui.css` [CSS style sheet](https://developer.mozilla.org/en-US/docs/Web/CSS) for basic layout of its widgets.
The - rarely changed - `ui.css` stylesheet in turn uses a configured theme CSS (e.g. `ui_theme_dark.css`) that solely consists of a
(user modifiable) extensive set of [CSS custom properties](https://developer.mozilla.org/en-US/docs/Web/CSS) for colors, font-families, font sizes and other theme related styles. The `odin_cesium.js` UI does include a settings window that lets users choose between different
theme CSS files, and also supports modifying/storing/restoring respective CSS properties in browser local storage.

## Widgets

`odin_server/assets/ui.js` provides the following UI components that are implemented as
[`HTMLElements`](https://developer.mozilla.org/en-US/docs/Web/API/HTMLElement).

### General conventions

- **constructor functions** start with an upper case letter (`Window`, `List`, `CheckBox` ..) and return the (not yet
  initialized) `HTMLElement` of the component. Container components use curried functions: the first argument group
  specifies the container attributes, the second one the children, e.g. `ui.Panel("data", true)( child1, child2 ..)`.
  Components are initialized (sub-elements are created) once their enclosing `Window` is initialized.
- **element ids** (`eid` parameters) are used to look up components later-on, e.g. to set their values. They are
  usually dot-separated paths that start with the module name (`"goesr.dataSets"`).
- **accessor functions** take a generic `o` argument that can be either the component element itself, its element id
  (string) or an event whose target is (part of) the component. This means component variables are optional - functions
  can always use ids, and callbacks can use their `event` argument (e.g. `ui.getSelectedChoiceValue(event)`).
- **callbacks** (`action`, `changeAction`, `selectAction` ..) are functions that get called with the respective DOM
  event. Most of them are optional (`null`).
- **widths** are specified as CSS length strings (e.g. `"5rem"`). Spacers also accept numbers, which are interpreted
  as `rem`.
- **disabling**: most components have `set<Component>Disabled(o, isDisabled)` and `is<Component>Disabled(o)` functions.
- **labels**: field-like components (`TextInput`, `Choice`, `Slider` ..) have an optional label that is shown left of
  the component and can have its own width (`labelWidth`).


#### `Window`

The `Window` widget is one of the toplevel components provided by `ui.js`. Each interactive `odin-rs` service usually has one or more
layer/service specific windows that are defined in their JS module through a call of the `Window(title,id,icon)(components..)`
function like so:

```javascript
import * as ui from "../odin_server/ui.js";
...
function createWindow() {
    return ui.Window("GOES-R Satellites", "goesr", "./asset/odin_goesr/geo-sat-icon.svg")(
        ui.Panel("data sets", true)(
            ui.RowContainer()(
                ui.CheckBox("lock step", toggleGoesrLockStep, "goesr.lockStep"),
                ...
                ui.HorizontalSpacer(2),
                ui.CheckBox("G16", toggleShowGoesrSatellite, "goesr.G16"),
                ...
            ),
            ui.List("goesr.dataSets", 6, selectGoesrDataSet),
            ...
        ),
        ui.Panel("hotspots", true)(
            ...
        ),
        ...
    );
}
```

Note that the first argument group of the curried `Window(..)(..)` function defines the titlebar and the second argument group
specifies the structured content and layout of a `Window` instance.

Although this is not required `Window` content components are usually organized into separate `Panels` so that respective content can be
expanded/collapsed on demand in order to minimize UI screen space.

`Windows` can be interactively moved through dragging their titlebar and shown/hidden through their associated icon (and titlebar buttons).

Normally, `Window` instances are static, i.e. they are defined and instantiated in the module initialization code, but only shown after
user interaction (e.g. clicking on the icon). They also can be created/disposed dynamically, which happens for per-data-item views
(e.g. the `ImageWindow`) or dialogs (e.g. to enter geospatial data such as polygons).

Creating, showing, hiding and disposing `Windows` is normally done through standard behavior triggered by user interaction, i.e. JS modules
rarely use functions other than the `Window(..)(..)` constructor mentioned above. There are no `Window` specific callbacks that
can or have to be provided. The programmatic API includes:

- visibility: `showWindow(o)`, `closeWindow(o)`, `toggleWindow(event, o)` (used by icons), `removeWindow(o)` (dispose)
- placement and size: `setWindowLocation(o, x, y)`, `placeWindow(o, x, y)` (keeps the window inside the viewport and
  centers it if no coordinates are given),
  `getWindowRect(o)`, `setWindowSize(o, w, h)`, `resetWindowSize(o)`, `setWindowResizable(o, isResizable)`,
  `moveWindowLeft/Right/Top/Bottom(o)` (animated move to the respective viewport border)
- stacking order: `raiseWindowToTop(o)`, `topWindow()`, `isTopWindow(w)` (e.g. to only process global keyboard or
  mouse events if the window is on top)
- global window hotkeys (`Alt`+`X` close, `Alt`+`L/R/T/B/C` move, `Alt`+`N/P` cycle ..) are listed in
  [Standard Hotkeys](#standard-hotkeys)
- content: `setWindowTitle(o, title)`, `addWindowContent(o, ce)`, `getWindowContent(o)`, `getWindow(o)` (the window
  that contains the given element)
- dynamic windows: `createWindow(title, isPermanent, closeAction, icon)` and `addWindow(w)`
- spotlight windows: `setWindowSpotlight(o, isSpotlight)` (see below)

**Spotlight windows** are transient windows that are created and used by other windows (or modules) to represent a
task the user is supposed to complete, such as annotating an image or entering a geospatial object. They are not modal
dialogs - at this point spotlight is only a display attribute, i.e. the user can still switch to other windows and use
the normal [hotkeys](#standard-hotkeys). `setWindowSpotlight(o, true)` gives a window a distinct (theme specific)
border, background and title bar (`--window-spotlight-*` and `--titlebar-spotlight-*` theme variables) and puts it
into its own stacking hierarchy (starting at `--spotlight-z`), i.e. spotlight windows always stay on top of normal
windows (raising a spotlight window only changes its order among other spotlight windows). Examples are all `ImageWindows`,
`AttributesWindows` and `SnapshotWindows` of `ui_windows.js` (e.g. the `AnnotationImageWindow` used to label snapshots, see
[Image and Snapshot Windows](#image-and-snapshot-windows-ui_windowsjs)) and the `Geo*` editor windows of
`odin_cesium/assets/editor.js` (`PolyEditorWindow`, `RectEditorWindow`, `CircleEditorWindow` that are used to enter
points, lines, polygons, rectangles and circles on the globe).


#### `List`

The `List` widget and its derivate `TreeList` are perhaps the most important components in the `ui.js` library. They provide
scrollable, selectable lists of generic *items*. Those items are not restricted to simple string types - `Lists` can be used
to display heterogenous collections of arbitrary objects. The goal is to avoid having to map application-specific data 
(e.g. `GoesrDataSet`) into UI-displayable data. This is achieved by supporting a column-oriented display configuration that
uses function parameters to specify what/how to display for each column.

The four groups of `List` related functions are:

1. construction (`List (eid, maxRows, selectAction, clickAction, contextMenuAction, dblClickAction)`)
2. display configuration (`setListItemDisplayColumns (o, listAttrs, colSpecs)`)
3. data management (`setListItems (o, items)`, `updateListItem (o, item)`,
   `appendListItem (o, item)`, `removeListItem (o, item)`, `clearList (o)`)
4. selection and selection callbacks (`setSelectedListItem(o, item)`, `getSelectedListItem(o)` and the
   `selectAction`, click, double-click and context menu event handler functions)

The general pattern of using `List` instances therefore is:

```javascript
import * as ui from "../odin_server/ui.js";
...
var dataSetList = undefined;
var selectedDataSet = undefined;

createWindow();
initDataSetList();
...
function createWindow () {
    return ui.Window(...)(
        ...
        (dataSetList = ui.List("goesr.dataSets", 6, selectGoesrDataSet)), // ① List construction
        ...
    );
}

function initDataSetList () {  // ② display configuration
    if (dataSetList) {
        ui.setListItemDisplayColumns(dataSetList, ["fit", "header"], [
            { name: "sat", tip: "name of satellite", width: "3rem", attrs: [], map: e => e.sat.name },
            { name: "good", tip: "number of good pixels", width: "3rem", attrs: ["fixed", "alignRight"], map: e => e.nGood },
            ...
            { name: "date", tip: "last report", width: "8rem", attrs: ["fixed", "alignRight"], map: e => util.toLocalMDHMString(e.date) }
        ]);
    }
}

... ui.setListItems( dataSetList, dataSets); ... // ③ data management
... ui.updateListItem( dataSetList, selectedDataSet); ...

... ui.setSelectedListItem( dataSetList, matchingItem); // ④ selection and selection callbacks

function selectGoesrDataSet (event) { // user selected item with single click (or programmatic selection)
    let item = event.detail.curSelection;
    if (item) {
        selectedDataSet = item;
        ...
    }
}
```

**Construction** - `maxRows` is the number of visible rows (the list scrolls if there are more items). The
`selectAction` is called (with a `selectionChanged` event) whenever the selection changes, either through user
interaction or programmatically. Its `event.detail` contains `curSelection` (the selected item or `null`),
`prevSelection` and `src` (the triggering event, if any). `clickAction`, `contextMenuAction` and `dblClickAction` are
optional plain DOM event handlers (use `getSelectedListItem(event)` to get the item). `ListWithPopup(..)(menuItems..)`
is a `List` variant that takes `MenuItems` as its second argument group and shows them as a context menu.

**Display configuration** - `listAttrs` can contain `"header"` (show column names) and `"fit"` (size the list to the
total width of its columns). Each `colSpec` object has the following properties:

- `name` - column header text
- `tip` - optional tooltip for the column header
- `width` - CSS width of the column (default is the `--list-item-column-width` theme property)
- `attrs` - list of display attributes: `"fixed"` (monospaced font), `"small"` (smaller font), `"alignLeft"`,
  `"alignRight"` or `"alignCenter"`
- `map` - function that computes what to display for a given item. This can return a string/number or an
  `HTMLElement` (e.g. created with `createCheckBox(..)`, `createChoice(..)` or `createColorBox(..)`)
- `edit` - optional function that makes the column cells editable. It is called with the event of an alt+double-click
  on the cell and usually calls `editListItemField(event.target, (item, newValue) => ..)`, which shows an input field
  and calls the provided function once the user commits the new value

`listItemSpacerColumn(remWidth)` creates a colSpec for an empty spacer column. Without a column configuration items
are displayed as single column with their `toString()` value (`setListItemDisplay(..)` configures single column
display explicitly).

**Data management** - lists keep a map from items to their row elements, i.e. items are identified by object
identity. Apart from the functions listed above there are `insertListItem(o, item, idx)`, `replaceListItem(o, oldItem,
newItem)`, `replaceListItemIndex(o, idx, item)`, `removeListItemIndex(o, idx)`, `removeLastNListItems(o, n)`,
`removeListItemFromList(o, items, selectionOnly)`, `updateListItems(o)` (re-render all rows, e.g. after changes of
computed column values) and `updateSelectedListItem(o)`. `getListItemOfElement(e)` and `getElementOfListItem(o, item)`
map between items and row elements, `setListItemCheckBox(o, item, cbIdx, newValue)` and `clearListItemCheckBoxes(o)`
set checkboxes that were created by column `map` functions.

**Selection** - `setSelectedListItem(o, item)`, `setSelectedListItemIndex(o, idx)`, `selectFirst/Last/Next/PrevListItem(o)`,
`clearSelectedListItem(o)`, `getSelectedListItem(o)` and `getSelectedListItemIndex(o)`. Lists also support keyboard
navigation: arrow up/down move the selection and Escape clears it (see [Standard Hotkeys](#standard-hotkeys)). `ListControls(listId, first, up, down, last, clear)`
creates a row of buttons for the same operations (the optional function arguments replace the default behavior).

The `List` widget has a rich API that supports many more functions, reflecting that ODIN data is generally dynamic in nature and we
therefore need to support efficient update.

`List` item columns do not have to map 1:1 into item properties. Columns can contain computed data and even widgets (e.g.
`CheckBoxes`).


#### `TreeList`

`TreeList` is a close cousin of `List` that is used to display hierarchical data that can be interactively expanded/collapsed. In
fact, `TreeList` is implemented as a `List` that wraps application-specific *items* into generic *nodes* that retain the
column-oriented item display configuration for leaf- nodes. The mapping from application specific item collections into
generic nodes is based on the `ExpandableTreeNode` class in the `ui_data.js` module of [`odin_server`](../odin_server/odin_server.md).
Since `ExpandableTreeNode` is a display (UI) specific type this means data initialization of `TreeLists` always involves
constructing a tree from application specific item collections like so:

```javascript
import * as ui from "../odin_server/ui.js";
import * as uiData from "../odin_server/ui_data.js";
...
   let tree = uiData.ExpandableTreeNode.from( items, e=>e.key);
   ui.setTree( dirList, tree);
...
```

The second parameter of `ExpandableTreeNode.from (items, pathExtractor, branchClassifier, stickyClassifier, expansionLevel)`
is a function (usually provided by a closure) that defines how to compute the hierarchical pathname of an item that is the
basis for constructing the tree. Path elements are separated by `/`. The optional `branchClassifier` function identifies
items that only represent branches (which are not shown as items), `expansionLevel` sets the depth up to which nodes are
initially expanded. If items are already sorted in pre-order `ExpandableTreeNode.fromPreOrdered (items, pathExtractor,
expansionLevel)` is more efficient.

Apart from the tree construction and the addition of item-wrapping nodes the `TreeList` API has the same categories as `List`:
construction (`TreeList (eid, maxRows, minWidth, selectAction, clickAction, contextMenuAction, dblClickAction)` - note
the additional `minWidth` parameter), display configuration, data management and selection management. The typical
pattern of `TreeList` usage therefore is:

```javascript
import * as ui from "../odin_server/ui.js";
import * as uiData from "../odin_server/ui_data.js";
...
function createWindow(..){
   ... (dirList = ui.TreeList("share.dir.list", 15, "32rem", selectShareEntry)), ...
}

function initDirList() {
    if (dirList) {
        ui.setListItemDisplayColumns(dirList, ["fit", "header"], [
            { name: "show", tip: "render selected item", width: "2.5rem", attrs:[], map: e=>itemRenderCheckBox(e) },
            ...
            { name: "type", tip: "item type", width: "6rem", attrs: ["small"], map: e=> itemType(e) }
        ]);
    }
}
function itemRenderCheckBox (e) {
    return e && e.value ? ui.createCheckBox( isItemShowing(e), toggleShowItem) : "";
}

  ... let tree = uiData.ExpandableTreeNode.from( items, e=>e.key);
      ui.setTree( dirList, tree); ...

```

Selection callbacks report the *item* of the selected node (not the node itself) in `event.detail.curSelection`, which
is `null` for branch nodes that do not have an item. The tree specific data management and selection functions are:

- `setTree(o, root)` - replace the whole tree, `getRootNode(o)` returns the current root `ExpandableTreeNode`
- `sortInTreeItem(o, item, pathName, isSticky)` - add a single item without re-creating the tree
- `removeTreeItemPath(o, pathName)` - remove the node with the given path (and its descendants)
- `replaceNodeItem(o, oldItem, newItem)` - replace the item of an existing node
- `selectNodePath(o, path)` - select (and expand) the node with the given path, `getSelectedTreeNode(o)` returns the
  selected node
- `expandAllNodes(o)`, `collapseAllNodes(o)` - also available through the `E` and `C` keys if the list has the focus


#### `KvTable`

`KvTable(eid, maxRows, minWidth, maxWidth)` is a simple, scrollable two column table that shows right-aligned labels
and values, e.g. for statistics of a selected item. It is set with `setKvList(o, kvList, createValueElement)` where
`kvList` is an array of `[label, value]` pairs and the optional `createValueElement(value)` function can be used to
display values as `HTMLElements`. `clearKvList(o)` removes all entries.


#### `Icon`

`Icon(src, action, tip, eid)` creates an icon in the icon box (the vertical icon bar at the screen border). `src` is the
URL of an SVG file (which needs a `layer1` element) and `action` is the click handler. Each window usually has an
associated icon that toggles its visibility:

```javascript
function createIcon() {
    return ui.Icon("./asset/odin_goesr/geo-sat-icon.svg", (e)=> ui.toggleWindow(e,'goesr'), "GOES-R satellites");
}
```

`setIconOn(event)`, `setIconOff(event)` and `toggleIcon(event)` change the highlight state of an icon.


#### `Panel`

`Panel(title, isExpanded, eid, cb)(children..)` is a collapsible container with a clickable header that shows the
`title`. Panels are the main means to structure `Window` content and to save screen space. The optional `cb` argument
is a `CheckBox` that is shown at the right end of the header, i.e. it can be used without having to expand the panel. `expandPanel(o, cond)` expands or collapses programmatically, `getPanel(o)` returns the panel element.

`LayerPanel(windowId, isExpanded)` is a pre-configured panel (titled "layer") with a text element that `odin_cesium.js`
uses to show the layer name and description of the window. The layer visibility checkbox in the panel header is added
by `odinCesium.initLayerPanel(windowId, config, showAction)`, which also registers the `showAction(cond)` function that
is called when the layer is shown or hidden.


#### `RowContainer` and `ColumnContainer`

`RowContainer(align, eid, title, isBordered, width)(children..)` and `ColumnContainer(align, eid, title,
isBordered)(children..)` lay out their children horizontally or vertically (based on CSS flexbox). `align` is a CSS
`align-items` value (e.g. `"start"`, `"center"` or `"end"`). An optional `title` is shown above the
container, `isBordered` draws a border around it.

`HorizontalSpacer(minWidth, maxWidth)` and `VerticalSpacer(minHeight, maxHeight)` are invisible elements that add space
between components in rows or columns.


#### `TabbedContainer` and `Tab`

`TabbedContainer(eid, width)(tabs..)` shows one of its `Tab` children at a time, selected through a header with the tab
labels. `Tab(label, show, eid, selectTab)(children..)` defines a tab - `show` marks the initially visible tab and the
optional `selectTab(event, tabContainer)` callback is called when the user switches to this tab.
`getShowingTabName(o)` returns the label of the visible tab.


#### `Button`

`Button(value, action, minWidth, eid)` creates a push button with the text `value` that calls `action(event)` when
clicked. Related functions are `setButtonDisabled(o, isDisabled)`, `setButtonActive(o, isActive)` and
`setButtonValue(o, newValue)`. For temporary highlights (e.g. while a "pick" mode is active) use
`setElementColors(e, clr, backClr)` and `resetElementColors(e)`. `createInlineButton(label, action, width)` creates a
small button for list item columns.


#### `CheckBox`

`CheckBox(label, action, eid, isSelected, width, height)` creates a labeled checkbox. `action(event)` is called after
the state has changed, i.e. `isCheckBoxSelected(event)` returns the new state. The state is set programmatically with
`setCheckBox(o, check)` (which does not trigger the action), `toggleCheckBox(o)` or `triggerCheckBoxAction(o)`.

`createCheckBox(initState, clickHandler)` creates a label-less checkbox for list item columns:

```javascript
{ name: "show", width: "2.5rem", attrs: [], map: e => ui.createCheckBox( e.isShowing, toggleShowItem) }
...
function toggleShowItem (event) {
    let cb = ui.getCheckBox(event.target);
    let item = ui.getListItemOfElement(cb);
    item.isShowing = ui.isCheckBoxSelected(cb);
    ...
}
```


#### `Radio`

`Radio(label, action, eid, isSelected)` creates a radio button. Radio buttons with the same parent element form a
group in which only one can be selected. `selectRadio(o)`, `isRadioSelected(o)` and `clearRadioGroup(o)` manage the
selection, `createRadio(initState, clickHandler, labelText)` creates radio buttons for list item columns.

`getSelector(o)`, `isSelectorSet(o)`, `setSelector(o, newState)` and `getSelectorLabel(o)` provide a common interface
for checkboxes and radio buttons.


#### `Choice`

`Choice(label, eid, changeAction, width, labelWidth)` is a compact drop-down selection of an item from a list. Items
are set after construction with `setChoiceItems(o, items, selIndex)` and - like `List` items - can be arbitrary
objects. They are displayed with their `label`, `name` or `id` property or their `toString()` value. String items that
start with `"---"` are shown as separators.

```javascript
ui.Choice("hours", "elmfire.nHours", null, "3rem")
...
ui.setChoiceItems("elmfire.nHours", [3, 4, 5, 6, 7, 8], 1);
...
let nHours = ui.getSelectedChoiceValue("elmfire.nHours");
```

`changeAction(event)` is called when the user selects an item. Other functions include `getSelectedChoiceItem(o)`,
`selectChoiceItem(o, item)`, `selectChoiceItemIndex(o, idx)` (both trigger the `changeAction`), `getChoiceItems(o)`
and `clearChoiceItems(o)`. `createChoice(changeAction, width, items, selIdx, opts)` creates a choice for list item
columns. Choices support keyboard navigation (arrow keys, Enter, Escape).


#### `Slider`

`Slider(label, eid, changeAction, initAttrs, trackWidth)` lets users select a numeric value from a range by dragging a
thumb or clicking on the track or the range limits. `initAttrs` is an optional `{min, max, step, value, fmt}` object
(`fmt` is a number formatter such as `util.f_1`), `initSlider(name, eid, changeAction, min, max, step, fmt, value)`
is a shortcut for this. Range and value can also be set later with `setSliderRange(o, min, max, step, numFormatter)`
and `setSliderValue(o, v)`. `getSliderValue(o)` returns the current value, usually from within `changeAction(event)`:

```javascript
ui.Slider("frame rate", "view.fr", setFrameRate)
...
function setFrameRate(event) {
    let v = ui.getSliderValue(event.target);
    ...
}
```


#### `Label` and `VarText`

`Label(text, eid, minWidth, maxWidth)` is a static text element. `VarText(text, eid, minWidth, maxWidth, opts)` is a
non-interactive text that is set programmatically with `setVarText(o, text)`, `getVarText(o)` and `clearVarText(o)`.
It has zero height if empty (unless `opts.isPermanent` is set). Other `opts` are `isFixed` (monospaced font) and
`alignRight`.


#### Fields

Fields are single line text components with an optional label:

- `TextInput(label, eid, width, opts)` - user editable text field
- `TextField(label, eid, isInput, opts)` - text field that is read-only if `isInput` is not set
- `NumField(label, eid, isInput, width, opts)` - right-aligned, monospaced field for numbers
- `ColorField(label, eid, isInput, width, opts)` - color selection (shows the browser color picker)
- `DateTimeInput(label, eid, width, opts)` and `TimeInput(label, eid, width, opts)` - browser native date/time input

`opts` is an optional object with the properties `changeAction` (called when the user commits a change, e.g. with
Enter), `placeHolder` (text shown in empty fields), `labelWidth`, `isFixed` (monospaced font), `alignRight`,
`isDisabled` and `noAutocomplete`:

```javascript
ui.TextInput("name", "elmfire.name", "8rem", {changeAction: nameChanged, placeHolder: "enter name"})
ui.ColorField("stroke", "fires.toa.stroke_color", true, "2rem", { changeAction: strokeColorChanged })
```

Field values are accessed with `setField(o, newContent)`, `getFieldValue(o)`, `getNonEmptyFieldValue(o)`,
`getFloatNumFieldValue(o)`, `getIntNumFieldValue(o)` and `clearField(o)`. `focusField(o)`, `selectFieldRange(o, i0, i1)`,
`triggerFieldChange(o)` and `setFieldDisabled(o, isDisabled)` complete the API.


#### Entries (`HMEntry`, `DTGEntry` and `LocationEntry`)

Entries are composite fields for structured values:

- `HMEntry(label, eid, opts)` - hours and minutes (use `{isTime: true}` to restrict hours to 0..23). Values can also be
  changed with the mouse wheel. Accessed with `getHMValue(o)` and `setHMValue(o, hm)` (`HMValue` objects from `ui_data.js`)
- `DTGEntry(label, eid, opts)` - date time group (year, month, day, hour, minute in local time) with buttons to open
  a calendar, a time dial and to set the current time. Accessed with `getDTGEntryDate(o)`, `setDTGEntryDate(o, date)`,
  `getDTGEntryEpochMillis(o)`, `setDTGEntryEpochMillis(o, millis)` and `clearDTGEntry(o)`
- `LocationEntry(label, eid, pickHandler, opts)` - longitude and latitude fields plus a button that calls
  `pickHandler(event)`, which usually lets the user pick a location on the globe. It also accepts pasted
  "lon,lat" strings. Accessed with `getLocation(o)` (returns `{lon, lat}` or `null`), `setLocation(o, loc)` and
  `clearLocation(o)`


#### `TextArea`

`TextArea(eid, width, height, opts)` is a multi-line text component. `opts` properties are `changeAction`,
`isDisabled`, `readonly`, `isFixed` (monospaced font) and `isVResizable`. Content is accessed with
`setTextAreaContent(o, text)`, `getTextAreaContent(o)` and `clearTextAreaContent(o)`. For source code input with
syntax highlighting see [Code Input](#code-input-ui_code_inputjs) (`CodeInput`).


#### `Clock` and `Timer`

`Clock(label, eid, tz)` shows the current date and time for the given time zone (default is `"UTC"`, `"local"` uses
the time zone of the browser). Clocks
can run with a time scale and are set with `setClock(o, dateSpec, timeScale, notifyClockMonitors)`.
`registerClockMonitor(func)` registers functions that get notified when a clock is set (e.g. to synchronize
animations), `getClockDate(o)` and `getClockEpochMillis(o)` return the current clock value. `Timer(label, eid)` shows
the elapsed time since its last `resetTimer(o, timeScale)`.


#### `PopupMenu`

`PopupMenu(eid)([items..])` defines a context menu that is shown with `popupMenu(event, o)`, usually from within a
`contextmenu` event handler. Note the second argument group is an array. Menu items are created with
`MenuItem(text, action, eid, isChecked, isDisabled)`, `MenuItemSeparator()` and `SubMenu(text, ..)(subItems..)`.
Popup menus support keyboard navigation (arrow keys, Enter, Escape) and are closed when an item is selected or when the
user clicks outside. `setMenuItemDisabled(o, isDisabled)` and `toggleMenuItemCheck(event)` change items dynamically.


#### `ProgressBar`

`ProgressBar(eid, percent0, percent1)` (or `createProgressBar(..)` for list item columns) shows two nested progress
values (e.g. for downloads and processing).


#### `MoveableCanvas`

`MoveableCanvas(extraCls, opts)` creates a draggable canvas that floats over the globe (e.g. for map scales or legends).
`opts.draw` is an optional draw function, other `opts` properties are used as CSS styles. The canvas is managed with
`showMoveableCanvas(o)`, `hideMoveableCanvas(o)`, `updateMoveableCanvas(o)` and `closeMoveableCanvas(o)`.


#### Utility functions

`ui.js` also exports a number of general functions that are useful for module implementations:

- `elementOf(o)` - resolve the generic `o` argument (element, id or event) to an `HTMLElement`
- `createElement(tagName, clsList, txtContent)`, `createImage(src, placeholder, w, h)`, `createColorBox(clrSpec)` and
  `createColorInput(initClr, size, action)` - element creation (e.g. for list item columns)
- `getRootVar(varName, defaultValue)` - get the value of a theme CSS custom property (e.g. `"--selection-background"`)
- `registerThemeChangeHandler(handler)` - get notified if the user switches themes
- `registerLoadFunction(func)`, `registerPostLoadFunction(func)` and `registerUnloadFunction(func)` - document
  lifecycle hooks (executed on the window `load` and `pagehide` events)
- `enterFullScreen()`, `exitFullScreen()` and `toggleFullScreen()`
- `stopAllOtherProcessing(event)`, `isShowing(e)`, `nearestParentWithClass(e, cls)` and `beep(duration, frequency, volume)`


### Standard Hotkeys

The following keyboard and mouse shortcuts are hardwired into the UI library, i.e. they are available in all ODIN
web clients without module specific code. Modules should avoid using these keys for their own global key handlers.

**Global window hotkeys** - these are processed by a `document` key handler and act on the top (most recently raised)
window. They use physical key codes so that they also work on macOS (where `Option`+letter produces special
characters) and with non-US keyboard layouts:

| key                | action                                                                          |
|--------------------|---------------------------------------------------------------------------------|
| `Alt`+`X`, `Alt`+`E` | close the top window                                                          |
| `Alt`+`L`          | move the top window to the left viewport border                                 |
| `Alt`+`R`          | move the top window to the right viewport border                                |
| `Alt`+`T`          | move the top window to the top viewport border                                  |
| `Alt`+`B`          | move the top window to the bottom viewport border                               |
| `Alt`+`C`          | center the top window                                                           |
| `Alt`+`N`          | cycle windows: push the top window to the bottom of the stack (raises the next) |
| `Alt`+`P`          | cycle windows backwards: raise the bottom-most window                           |
| `Alt`+`U`          | clear all list selections in the top window                                     |

`Alt`+click on a window title bar moves the window to the left viewport border.

**Lists** (`List`, `TreeList`) - processed if the list has the keyboard focus (i.e. after clicking into it):

| key                | action                                                                          |
|--------------------|---------------------------------------------------------------------------------|
| `↓` / `↑`          | select next / previous item (first / last item if there is no selection)       |
| `Escape`           | clear the selection                                                             |
| `>` / `<`          | increase / decrease the number of visible rows                                  |
| `E` / `C`          | expand / collapse all nodes (`TreeList` only)                                   |

`Alt`+double-click on a cell of an editable column (column `edit` function) starts inline editing, which is
committed with `Enter` (or by leaving the cell) and cancelled with `Escape`. Clicks on `TreeList` node prefixes
(expand/collapse symbols) can be modified: `Shift`+click on an expanded node expands all its children,
`Meta`(`Cmd`)+click on an expanded node collapses all its children, and `Meta`+click on a collapsed node expands its
whole subtree.

**Popup menus and choices** - the innermost open popup gets the keys before any other handler:

| key                | action                                                                          |
|--------------------|---------------------------------------------------------------------------------|
| `↓` / `↑`          | move the highlight to the next / previous enabled item                          |
| `→`                | open the submenu of the highlighted item                                        |
| `←`                | close the innermost submenu                                                     |
| `Enter`            | activate the highlighted item                                                   |
| `Escape`           | close all open popups                                                           |

**Fields and entries**

- `Enter` in a text input field commits the input (removes the focus, which triggers the `changeAction`)
- `↑` / `↓` in hour or minute fields of `HMEntry` / `DTGEntry` increment / decrement the value (with wrap-around).
  The mouse wheel can also be used
- `Alt`+`Enter` in an empty `CodeInput` turns the (grayed) placeholder template into regular input that can then be
  edited. This is the default `placeholderKey` of `CodeInput(..)`, which can be set to other key combinations (e.g.
  `"Ctrl+Enter"`). It is used by all attribute (YAML) inputs of image and attribute windows
- `Tab` / `Shift`+`Tab` in a `CodeInput` (with the code-input library) indent / unindent the current line or
  selection, `Escape` followed by `Tab` moves the focus out of the input (see [Code Input](#code-input-ui_code_inputjs))

**Image windows** (`ui_windows.js`, see [Image and Snapshot Windows](#image-and-snapshot-windows-ui_windowsjs))

- `Escape` ends viewpoint tracking mode of image windows that track viewpoints (a click into the image freezes /
  unfreezes the tracked position)
- `Delete` or `Backspace` removes the selected label rectangle in label image windows (not while editing text)
- `Enter` in the path or filename input of a `SnapshotWindow` adds the path / runs the (enabled) snapshot action,
  `Escape` in its directory tree clears the selection
- double click on a `SnapshotTree` entry opens the snapshot image window (files) or the attributes window
  (directories), right click opens the context menu with "remove"

**Modal dialogs** (see below) - `Tab` and `←` / `→` move between buttons, `Enter` activates the focused button (or
confirms the text input), `Escape` cancels the dialog. In dialogs with directory trees (e.g. `saveFile`) `Escape` only
clears the tree selection, in `selectShared` `Enter` in the tree selects the highlighted entry. Key events inside dialogs do not reach the global window hotkey handler.


### Modal Dialogs (`ui_dialogs.js`)

The `ui_dialogs.js` module provides themed replacements for the native browser `alert()`, `confirm()` and `prompt()`
dialogs, which should not be used in ODIN modules. Dialogs are HTML
[`dialog`](https://developer.mozilla.org/en-US/docs/Web/HTML/Element/dialog) elements shown with `showModal()`,
i.e. they pop up centered, block input to the rest of the page and are always on top of other windows (regardless of
z-index). Key events inside dialogs do not reach global key handlers. Dialogs can be operated without the mouse: the
initial focus is on the "OK" button (or the text input of `prompt`), `Tab` and the `Left`/`Right` arrows move between
buttons, `Enter` activates the focused button (or confirms a `prompt` input) and `Escape` cancels the dialog.

All functions are asynchronous. Callers that depend on the result have to `await` it (which makes them `async`):

```js
import * as dialogs from "../odin_server/ui_dialogs.js";
...
async function removeSelectedEntry (event) {
    let entry = selectedEntry; // capture state - the selection might change while the dialog is open
    if (entry && await dialogs.confirm(`remove ${entry.name} ?`)) { ... }
}
```

- `alert(msg, title)` - show a message, resolves when the dialog is closed
- `confirm(msg, title, okLabel, cancelLabel)` - resolves to `true` if the user clicked "OK"
- `prompt(msg, defaultValue, title)` - resolves to the entered text or `null` if cancelled
- `openFiles(accept, multiple)` - opens the system file picker (via a hidden `<input type="file">`, which works in all
  browsers) and resolves to an array of `File` objects (empty if cancelled). Has to be called from a user action
  (click or keydown handler)
- `saveFile(data, filename, opts)` - saves `data` (`Blob`, string, `ArrayBuffer`, typed array, plain object as JSON, or
  a `Promise` of these) as a local file. Unless `opts.prompt` is `false` it first shows a dialog to edit the filename.
  The file is saved as a browser download unless `opts.native` is set and the browser supports `showSaveFilePicker()`
  (Chromium only). `opts.mimeType` and `opts.title` are optional. Resolves to the saved filename or `null` if cancelled
- `isModalDialogOpen()`

Dialogs are only meant for simple content (text, text input, buttons) - tooltips and popup menus of `ui.js` widgets
are not shown on top of modal dialogs.


### Image and Snapshot Windows (`ui_windows.js`)

The `ui_windows.js` module provides dynamically created, non-modal windows that are represented by JS objects (as
opposed to the `ui.Window` constructor function): image windows, attribute windows and the windows and trees to manage
server side snapshots. Each object has an `element` (the `ui.Window` DOM element) and supports `raise()`, `isOpen()`,
`title()` and `close(force)`.

```js
import * as wnd from "../odin_server/ui_windows.js";
...
let w = new wnd.ImageWindow( "GOES-18 image", null, ()=>{ imgWindow = undefined }, url, "2026-12-18 10:00 UTC");
```

**Unsaved changes** - windows with editable data (label rectangles, attributes) implement `isModified()` and
`setUnmodified()`. Closing a modified window (title bar close button or `close()`) has to be confirmed by the user
(`close(true)` forces it, `close(..)` resolves to `true` if the window was closed). Reloading or closing the browser
tab shows the browser "leave page" warning if any of these windows has unsaved changes.

#### `ImageWindow`

`new ImageWindow(title, id, closeAction, imgUri, caption, viewerWidth, viewerHeight, x, y, minScale, maxScale, scaleStep, opts)`
shows an image in a resizable, scrollable window with a caption line and a control row with a "scale" slider,
"fit" (scale to window size), "1x" (native image size), "reset" (initial scale and window size) and "⬇" (download
image). Image windows are [spotlight windows](#window). The image is loaded asynchronously, i.e. the window is shown once the image is loaded. If `opts.showBelow` is
another (open) image window the new window is placed below it. The caption line shows the (optional) caption text
followed by the size of the original image and - if only a part of it is visible - the visible area in pixels of the
original image (e.g. `1454 x 814 px, view 300,200 - 1079,448 (779 x 248)`), which is updated when the image is zoomed,
scrolled or the window is resized.

- `setImage(newUri, newTitle, newCaption)` - replace the image (e.g. for image sequences) without changing window size,
  scale and scroll position (unless in "fit" mode). The new image is shown once it is loaded
- `setCaption(caption)` - set or remove (null) the caption text (e.g. a notice) in front of the size and view info
- `viewRect()` - the visible area in pixels of the original image (`{x, y, width, height, isWhole}`)
- `saveData()` - object passed to save actions (`{image}` plus the data of mixins, see below)

Functionality is added by **mixins** (class expressions) that can be combined, e.g.
`class MyWindow extends wnd.SaveableImg( wnd.LabeledImg( wnd.ImageWindow)) {..}`. Mixins add their controls in the
order of application (innermost first) and get their parameters from the `opts` object (last constructor argument).
Subclasses can override the hooks `imageRedrawn()` (re-scaled or new image - update overlays), `imageChanged()` (new
image loaded) and `windowClosed()` (release document listeners), which always have to call their `super` method.
`addControls(..elems)` and `addOverlay(elem)` add components to the control row or on top of the image.

- `TrackableImg` - viewpoint tracking (opts `trackAction`, `trackLabel`). Adds a "track viewpoint" checkbox. If checked,
  the mouse position over the image is shown with crosshair lines and reported as
  `trackAction({x, y, width, height, isFrozen})` (x,y relative to the image center in [-1,1], y upwards). A click into
  the image freezes / unfreezes the position, `Escape` ends tracking. `trackAction(undefined)` is called when tracking
  stops or the mouse leaves the image. Without `trackAction` no tracking controls are added
- `LabeledImg` - label rectangles, e.g. bounding boxes for YOLO training (opts `rects`). Rectangles have relative image
  coordinates `{x0, y0, x1, y1, ..}` in [0,1] (origin is the top left corner, other properties such as class ids are
  preserved) and are shown with their (1-based) number. "add" creates a new rectangle in the center of the visible
  image area, "del" (or the `Delete` / `Backspace` key after clicking into the window) removes the selected rectangle
  and "clear" removes all. A click selects a rectangle, dragging its corner handles resizes and dragging its interior
  moves it. `setRects(rects)` / `getRects()` access the rectangles, which are added as `rects` to the `saveData()`.
  Colors and number fonts are theme variables (`--label-rect-*`, `--label-number-*`) that can be changed in the UI
  settings window
- `SaveableImg` - adds a "save" button that calls the (async) `opts.saveAction(saveData)`. Unless it returns (or
  resolves to) `false` the saved data becomes the new reference for `isModified()`. Since "save" does not close the
  window it is followed by a "close" button, which asks for confirmation if there are unsaved changes. With
  `opts.cutAction` there also is a "✂︎" (cut) button, a more specific save that stores the visible area of the image
  (`viewRect()`, cuts of the whole image are rejected) as a new image. The user is prompted for a filename suffix of one
  or more `__<group>` filename groups (`CUT_SUFFIX_RE`), initialized with `opts.nextCutSuffix()` (default a running
  `__<n>` of the window). `cutAction({rect, suffix, data})` gets the area in pixels of the original image, the suffix
  and the `saveData()` of the window (e.g. to transfer its annotation). Errors are shown to the user, errors with
  `status` 409 (target exists) prompt for another suffix. The cut does not change the window.
  `ui_windows.SnapshotTree` provides the cut action for snapshot windows if it has a `cutUrl` (see
  `odin_server::SnapshotCutPayload`): the server stores the cut with the label rectangles that are at least 25% within
  it (clipped and converted to relative coordinates of the cut) and the attributes, and the tree opens the new
  snapshot in its own window
- `EnhanceableImg` - adds an expandable (initially collapsed) "enhance" panel with sliders for display-only
  `brightness`, `contrast`, `saturation` (factors, 1 is unchanged), `sharpness` (amount of a 3x3 sharpening kernel,
  0 is unchanged) and `dehaze` (fraction of the estimated background haze that is removed, 0 is unchanged), plus a
  "reset" button. Brightness, contrast, saturation and sharpness are a CSS filter on the displayed canvas, i.e. they
  are computed by the browser without copies of the image data. Dehaze is computed on the pixels of the displayed
  canvas (two RGBA copies of the canvas while it is set, about 35ms for the haze map and 2ms per slider change for a
  870x490 canvas): a coarse scale dark channel prior (patches of 1/16 of the image size on a low resolution haze map,
  refined with a guided filter) removes the large scale atmospheric (distance) haze, whereas smoke plumes that are
  smaller than a patch are kept and get more contrast against their background. Large plumes are partially removed,
  hence moderate values (about 0.5) work best for smoke. All enhancements are kept when the image is replaced or
  re-scaled, and don't affect overlays, downloads, `saveData()` or `isModified()`. Opts are `enhancement` (initial
  settings) and `enhancementChanged(settings)`, accessed with `getEnhancement()` / `setEnhancement(settings)` /
  `isEnhanced()`.
  With opts `imageEnhancements` (`[{name, label, info}]` server side enhancements such as super resolution models) and
  `imageEnhanceAction(name)` (async, returns the url of the enhanced image) the panel starts with an "img" choice of
  "original" and the enhancements. Selecting an enhancement requests it (with a progress message below the choice,
  selecting the shown version again cancels it) and shows it with the same display size as the original (label
  rectangles have relative coordinates). `saveData().image` stays the original, `setImage(..)` sets a new original.
  `ui_windows.SnapshotTree` passes the enhancements of its service to the image windows it creates (`setEnhancements`
  with the `enhancements` of the `snapshots` message, `enhanceUrl` option, see `odin_server::add_snapshot_super_res_route`)
- `AttributedImg` - adds an expandable "attributes" panel with a `CodeInput` underneath the controls (opts `attributes`,
  `attributesTemplate` (default `"yaml-highlight"`), `attributesLang` (default `"YAML"`), `attributesHeight` (default
  `"8lh"`) and `attributesPlaceholder`, a grayed template that is turned into input with `Alt`+`Enter`). Accessed with
  `getAttributes()` / `setAttributes(src)`, added as `attributes` to the `saveData()`

Concrete classes are:

- `ViewPointImageWindow(.., scaleStep, trackAction)` - `TrackableImg`
- `LabelImageWindow(title, id, closeAction, imgUri, caption, rects, saveAction, ..)` - `LabeledImg` + `SaveableImg`,
  `saveAction` is called with the rectangles
- `AnnotationImageWindow(title, id, closeAction, imgUri, caption, opts, ..)` - all mixins (tracking, labels, save,
  enhancements and YAML attributes), `opts.saveAction` is called with `{image, rects, attributes}`. This is the window that is used for
  snapshot annotation

#### `AttributesWindow`

`new AttributesWindow(title, id, closeAction, opts)` is a window to edit text attributes (e.g. YAML descriptions of
directories) with a `CodeInput` and a "save" button that calls the (async) `opts.saveAction(attributes)`. Other `opts`
are `attributes` (initial text), `placeholder` (grayed template, `Alt`+`Enter` turns it into input), `template` (default
`"yaml-highlight"`), `lang` (default `"YAML"`), `width` (default `"36rem"`), `height` (of the input, default `"16lh"`),
`caption`, `x` and `y`. Like image windows it is a [spotlight window](#window). It supports `getAttributes()`, `setAttributes(src)`, `setCaption(caption)` and `save()`.

#### `SnapshotWindow` and `RectSnapshotWindow`

`new SnapshotWindow(title, id, opts)` is a [spotlight window](#window) to enter the target of a snapshot that is stored on the server as
`<root>/<dataset-path>/<filename>.*` and to run the snapshot action, which can be repeated (e.g. with different
filenames). It shows a tree of existing dataset paths, a "new path" input with an "add" button (new paths are added
below the selected path - click on the root label or press `Escape` in the tree to clear the selection), a "del"
button to remove the selected path (non-empty paths have to be confirmed), a filename input and "cancel" and action
buttons. If the action is disabled its tooltip shows why (e.g. missing path or existing file). Both inputs only accept
canonical paths (`ui.PathInput`). `Enter` in the path input adds the path, `Enter` in the filename input runs the
action (if enabled). `opts` are:

- `root` - logical name of the server side snapshot dir (default `"snapshot"`)
- `paths`, `maxDepth` - initial dataset paths and max path depth (default 2)
- `filename`, `actionLabel` (default `"save"`)
- `action(path, filename, w)` - the (async) snapshot action, the button is disabled while it runs
- `addPath(path)` - (async) request to add a dataset path, usually `addSnapshotPath(service, root, path)`
- `removePath(path)` - (async) request to remove a dataset path with all its contents, usually
  `SnapshotTree.requestRemovePath(path)`. The "del" button is only shown if this is set
- `countFiles(path)` - number of snapshots below `path`, usually `SnapshotTree.countFiles(path)`. Without it every
  removal has to be confirmed
- `validateFilename(path, filename)` - optional check that returns an error string (e.g. `"file exists"`), which
  disables the action
- `closeAction()`, `x`, `y`

Owning modules update the window with `setPaths(paths, maxDepth)` (e.g. from `paths` websocket messages),
and `setFilename(filename)`. Long running actions (e.g. server requests) can show a status message left of the
"cancel" and action buttons with `setActionMsg(msg, icon)` (`icon` is `"spinner"` (default, an animated busy symbol),
a text symbol like `"✓"` or `null`) and have to remove it with `clearActionMsg()`. `RectSnapshotWindow` adds a `ui.GeoRectEntryGroup` for the snapshot area
(`opts.area`), which is required to run the action (`getArea()`, `setArea(rect)`).

#### `SnapshotTree`

`new SnapshotTree(id, opts)` is the client side of stored snapshots: a `TreeList` (`element`) of dataset paths and
snapshots that opens `AnnotationImageWindows` for snapshots (double click on files) and `AttributesWindows` for
directory attributes (`<dir>/_dir.yaml`, double click on directories). Its context menu (right click) has a "remove"
item for snapshots and directories, which has to be confirmed. Directory rows show if there are directory attributes
and how many of the snapshots below (all levels) are annotated. Owning modules forward the websocket messages of their
service: `snapshots` → `setEntries(entries)`, `snapshot` → `updateEntry(entry)`, `paths` → `setPaths(msg)`,
`snapshotRemoved` → `removeFile(file)` and `snapshotPathRemoved` → `removePath(path)`. `setColumns(columns)` adds
module specific columns for snapshot rows (has to be called after the element is initialized), `hasFile(file)`,
`selectFile(file)` and `openWindows()` complete the API. `opts` are:

- `service` - `MOD_PATH` of the server side `SpaService` (for directory attribute routes)
- `annotationUrl`, `removeUrl` - POST urls to store annotations and to remove snapshots or paths
- `createImageWindow(entry, wopts)` - creates the `AnnotationImageWindow` (or subclass) for `entry`, `wopts` has to be
  passed on
- `describe(entry)` - text that identifies a snapshot in confirmation dialogs
- `rows`, `width`, `labelsSymbol` (default `"◳"`), `attributesSymbol` (default `"✎"`)
- `dirAttributesTemplate` - url of the placeholder template for directory attributes, `dirAttributesHeight`
- `onChange()` - called when entries or paths changed (e.g. to update a `SnapshotWindow`)

Since labeling is a group effort, open windows are synchronized with changes of other users: windows without local
edits are reloaded, windows with unsaved changes show a notice and saving asks if the other changes should be
overwritten. This uses `postWithStamp(url, body, stamp, what)`, which handles 409 (conflict) responses of the server
(see `odin_server::store_snapshot_annotation`). Removing snapshots or paths only updates the tree (images are
invariant, open windows stay open). `addSnapshotPath(service, root, path)` requests a new dataset path (see
`odin_server::add_snapshot_path_routes`).


### Code Input (`ui_code_input.js`)

`ui_code_input.js` provides source code input with syntax highlighting, based on the
[code-input](https://github.com/WebCoder49/code-input) library that is loaded by the `CodeService` of `odin_server`.
The module can also be used without that service, in which case code inputs are plain text areas without highlighting
(`isCodeInputAvailable()` tells which one is used).

```js
import * as code from "../odin_server/ui_code_input.js";
...
code.CodeInput( "mymod.attributes", "yaml-highlight", "YAML", "100%", "12lh", "description: ...")
```

`CodeInput(eid, template, lang, width, height, placeholder, placeholderKey)` creates the input for one of the
registered templates:

| template           | language                       | indentation              |
|--------------------|--------------------------------|--------------------------|
| `"yaml-highlight"` | YAML                           | 2 spaces, `{}` `[]` pairs |
| `"json-highlight"` | JSON                           | 4 spaces, `{}` `[]` pairs |
| `"nml-highlight"`  | Fortran namelists              | 4 spaces                 |
| `"wkt-highlight"`  | WKT (well known text) geometry | -                        |

`placeholder` is a grayed text that is shown while the input is empty (it is not part of the value), typically a
template of the respective format. Typing `placeholderKey` (default `"Alt+Enter"`, other examples are `"Ctrl+Enter"` or
`"Alt+Shift+P"`, modifiers are `Ctrl`, `Shift`, `Alt` and `Meta`/`Cmd`) into the empty input turns the placeholder into
regular input that can then be edited. With the code-input library `Tab` / `Shift`+`Tab` indent / unindent lines (or
the selection) and `Enter` keeps the indentation; since `Tab` is used for indentation, `Escape` followed by `Tab` moves
the focus to the next element.

Content is accessed with `setCode(o, code)`, `getCode(o)` and `clearCode(o)`, the placeholder with
`setPlaceholder(o, placeholder)`, `getPlaceholder(o)` and `usePlaceholder(o)` (programmatic equivalent of the
`placeholderKey`).
