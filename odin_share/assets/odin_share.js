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

// this module is a common service for others that want to share data and sync views

// client module for the odin_share ShareService: a window to browse/edit shared items (local and server side) and to
// render them on the globe, and a window for user roles and published messages.
// Shared item access goes through the main.js query API (backed by odin_share_store.js), role messages through
// odin_share_store.js (which owns the websocket handler of the share service)

import { config } from "./odin_share_config.js";
import * as store from "./odin_share_store.js";

import * as main from "../odin_server/main.js";
import * as ui from "../odin_server/ui.js";
import * as dialogs from "../odin_server/ui_dialogs.js";
import * as odinCesium from "../odin_cesium/odin_cesium.js";
import * as util from "../odin_server/ui_util.js";
import { ExpandableTreeNode } from "../odin_server/ui_data.js";

const LOCAL_SHARE = "LOCAL_SHARE"; // localStorage key for stored local items
const DEFAULT_FILTER = "**";
const ITEM_TYPES = [...main.ALL_TYPES, main.GEO_ELLIPSE];

store.setRoleMsgHandler( handleRoleMessages);

// UI elements we frequently use
var keyEntry = undefined;
var commentEntry = undefined;
var dataEntry = undefined;
var editorChoice = undefined;
var localCb = undefined;
var typeChoice = undefined;
var addRoleEntry = undefined;
var msgEntry = undefined;
var msgContent = undefined;      // TextArea for message content (display of selected or entry of new message)
var msgContentPanel = undefined;
var draftContent = "";           // content of message to send, saved while showing the content of a selected message

var messages = [];
var pendingSavedKeys = new Set(); // keys of items we saved and want to show once they come back
var items = new Map();            // key -> item (all items matching the current filter)
var itemWatch = null;             // the current watch for `items`

var renderOpts = { ...config.render };

createDataIcon();
createRoleIcon();

createDataWindow();
initViewParameters();
createRoleWindow();

var dirView = initDirView();
var ownRoleList = initOwnRoleList();
var extRoleList = initExtRoleList();
var msgList = initMsgList();
ui.setChoiceItems( typeChoice, ITEM_TYPES, ITEM_TYPES.indexOf( main.GEO_POINT));
updateEditorChoices();

var shareDataSource = odinCesium.createDataSource("share", config.layer.show);

var selItem = undefined; // the (interactively) selected item

odinCesium.initLayerPanel("share", config, showShareLayer);
watchItems( DEFAULT_FILTER);

/* #region Share object (roles) ****************************************************************************/

// the role state of this client and the server communication for roles.
// isCmdEnabled is a client-side opt-in for commands (in addition to messages): own roles only send commands if they
// are publishing and have isCmdEnabled set, commands from ext roles are only executed if we are subscribed and have
// isCmdEnabled set. This is to make sure users don't get surprised by remote commands (e.g. view changes)
class OdinShare {
    _ownRoles = new Map(); // roles of this user: Map ( role -> { role, isPublishing, nSubscribers, isCmdEnabled } )
    _extRoles = new Map(); // external roles: Map ( role -> { role, isPublishing, nSubscribers, isSubscribed, isCmdEnabled } )

    //--- state updates from server messages

    _initExtRoles (roleEntries) {
        this._extRoles = new Map( roleEntries.map( e => [e.role, e]));
    }

    _roleAccepted (roleEntry) {
        this._ownRoles.set( roleEntry.role, roleEntry);
    }

    _extRoleAdded (roleEntry) {
        this._extRoles.set( roleEntry.role, roleEntry);
    }

    _updateRole (roleEntry) {
        let ownRolesChanged = false;
        let extRolesChanged = false;

        let e = this._ownRoles.get( roleEntry.role);
        if (e) {
            ownRolesChanged = true;
        } else {
            e = this._extRoles.get( roleEntry.role);
            if (e) extRolesChanged = true;
        }
        if (e) {
            e.isPublishing = roleEntry.isPublishing;
            e.nSubscribers = roleEntry.nSubscribers;
        }
        return { ownRolesChanged, extRolesChanged };
    }

    _dropRoles (roles) {
        let ownRolesChanged = false;
        let extRolesChanged = false;

        for (let r of roles) { // a role can be either own or ext but not both
            if (this._ownRoles.delete(r)) ownRolesChanged = true;
            else if (this._extRoles.delete(r)) extRolesChanged = true;
        }
        return { ownRolesChanged, extRolesChanged };
    }

    _setExtRolePublished (role, isPublishing) {
        let e = this._extRoles.get(role);
        if (e && e.isPublishing != isPublishing) {
            e.isPublishing = isPublishing;
            return e;
        }
        return null;
    }

    _ownRolesList() { return Array.from( this._ownRoles.values()).sort( (a,b)=> a.role.localeCompare(b.role)); }
    _extRolesList() { return Array.from( this._extRoles.values()).sort( (a,b)=> a.role.localeCompare(b.role)); }
    _getOwnRole (role) { return this._ownRoles.get(role); }
    _getExtRole (role) { return this._extRoles.get(role); }

    // do we execute commands received from this ext role
    _acceptsCmdsFromExtRole (role) {
        let e = this._extRoles.get(role);
        return (e && e.isSubscribed && e.isCmdEnabled);
    }

    // do we send commands for this own role
    _sendsCmdsForOwnRole (role) {
        let e = this._ownRoles.get(role);
        return (e && e.isPublishing && e.isCmdEnabled);
    }

    //--- user actions

    requestRole (newRole) {
        store.sendShareMessage( "requestRole", newRole); // comes back as 'roleAccepted' or 'roleRejected'
    }

    releaseRole (role) {
        if (this._ownRoles.has(role)) {
            store.sendShareMessage( "releaseRoles", [role]);
        }
    }

    publishRole (role, isPublishing) {
        let e = this._ownRoles.get(role);
        if (e && e.isPublishing != isPublishing) {
            e.isPublishing = isPublishing;
            store.sendShareMessage( isPublishing ? "startPublishRole" : "stopPublishRole", role);
            return true;
        }
        return false;
    }

    // enable/disable commands for an own role (sending) or ext role (accepting). Returns true if the role is known
    setRoleCmdEnabled (role, isCmdEnabled) {
        let e = this._ownRoles.get(role) || this._extRoles.get(role);
        if (e) {
            e.isCmdEnabled = isCmdEnabled;
            return true;
        }
        return false;
    }

    publishCmd (cmd) {
        for (let r of this._ownRoles.values()) {
            if (this._sendsCmdsForOwnRole(r.role)) {
                store.sendShareMessage( "publishCmd", {role: r.role, cmd: JSON.stringify(cmd)});
            }
        }
    }

    // `content` is optional (multi-line) text that is shown when the message is selected
    publishMsg (role, msg, content=undefined) {
        let publishMsg = {role, msg, date: Date.now()};
        if (content) publishMsg.content = content;
        if (this._ownRoles.get(role)) {
            store.sendShareMessage( "publishMsg", publishMsg); // this sends it to subscribers (and logs it on the server)
            handlePublishMsg( publishMsg); // we don't get this back as role owner
        }
    }

    subscribeToExtRole (role, isSubscribed) {
        store.sendShareMessage( isSubscribed ? "subscribeRole" : "unsubscribeRole", role);
        let e = this._extRoles.get(role);
        if (e) e.isSubscribed = isSubscribed;
    }
}

let share = new OdinShare();
main.setCmdPublisher( cmd => share.publishCmd( cmd));

/* #endregion share object */

/* #region role window ******************************************************************************/

function createRoleIcon() {
    return ui.Icon("./asset/odin_share/share.svg", (e)=> ui.toggleWindow(e,'share.role'), "shared msgs");
}

function createRoleWindow() {
    return ui.Window("Messages", "share.role", "./asset/odin_share/share.svg")(
        // no layerPanel as we don't have any entities
        ui.RowContainer("start")(
            ui.ColumnContainer()(
                (ownRoleList = ui.List("share.role.own.list", 3)),
                ui.RowContainer()(
                    (addRoleEntry = ui.TextInput(null, "share.role.own.entry", "8.5rem", {placeHolder: "enter new role", changeAction: addOwnRole})),
                    ui.Button("+", addOwnRole),
                    ui.Button("−", deleteRole),
                    ui.Button("∅", clearRoleSelection)
                )
            ),
            ui.HorizontalSpacer(0.7),
            ui.ColumnContainer()(
                (extRoleList = ui.List("share.role.ext.list", 8)),
                ui.RowContainer()(
                    ui.Button("sub all", subscribeAll),
                    ui.Button("clear sub", unsubscribeAll)
                )
            )
        ),
        ui.ColumnContainer() (
            (msgList = ui.List("share.role.msg.list", 8, selectMsg)),
            ui.RowContainer()(
                ui.Button("clear all", clearMsgList),
                ui.Button("∅", clearMsgSelection),
                ui.HorizontalSpacer(1),
                ui.Button("send", sendMsg),
                (msgEntry = ui.TextInput(null, "share.role.msg.entry", "25rem", {placeHolder: "enter message text", changeAction: sendMsg}))
            )
        ),
        // shows the content of the selected message, or the (optional) content of the message to send if none is selected
        (msgContentPanel = ui.Panel("msg content", false)(
            (msgContent = ui.TextArea("share.role.msg.content", "37rem", "8lh", {}))
        ))
    );
}

function initOwnRoleList() {
    let view = ui.getList("share.role.own.list");
    if (view) {
        // sending commands requires publishing: stop publishing also disables commands, enabling commands also publishes
        function togglePublish(event) {
            let cb = ui.getCheckBox(event.target);
            if (cb) {
                let e = ui.getListItemOfElement(cb);
                if (e) {
                    let isPublishing = ui.isCheckBoxSelected(cb);
                    share.publishRole( e.role, isPublishing);
                    if (!isPublishing && e.isCmdEnabled) {
                        share.setRoleCmdEnabled( e.role, false);
                        ui.updateListItem( view, e);
                    }
                }
            }
        }

        function toggleCmd(event) {
            let cb = ui.getCheckBox(event.target);
            if (cb) {
                let e = ui.getListItemOfElement(cb);
                if (e) {
                    let isCmdEnabled = ui.isCheckBoxSelected(cb);
                    share.setRoleCmdEnabled( e.role, isCmdEnabled);
                    if (isCmdEnabled && !e.isPublishing) {
                        share.publishRole( e.role, true);
                        ui.updateListItem( view, e);
                    }
                }
            }
        }

        ui.setListItemDisplayColumns(view, ["fit", "header"], [
            { name: "own role", tip: "", width: "8.8rem", attrs: ["alignLeft"], map: e=>e.role },
            { name: "sub", tip: "number of external subscribers", width: "2.5rem", attrs: ["alignRight", "fixed"], map: e=> e.nSubscribers },
            ui.listItemSpacerColumn(),
            { name: "pub", tip: "is this role publishing (messages)", width: "2.5rem", attrs: [], map: e => ui.createCheckBox( e.isPublishing, togglePublish) },
            { name: "cmd", tip: "does this role also send commands (e.g. view changes)", width: "2.5rem", attrs: [], map: e => ui.createCheckBox( e.isCmdEnabled, toggleCmd) }
        ]);
    }
    return view;
}

function initExtRoleList() {
    let view = ui.getList("share.role.ext.list");
    if (view) {
        // accepting commands requires a subscription: unsubscribing also disables commands, enabling commands also subscribes
        function toggleSubscription(event) {
            let cb = ui.getCheckBox(event.target);
            if (cb) {
                let e = ui.getListItemOfElement(cb);
                if (e) {
                    let isSubscribed = ui.isCheckBoxSelected(cb);
                    share.subscribeToExtRole( e.role, isSubscribed);
                    if (!isSubscribed && e.isCmdEnabled) {
                        share.setRoleCmdEnabled( e.role, false);
                        ui.updateListItem( view, e);
                    }
                }
            }
        }

        function toggleCmd(event) {
            let cb = ui.getCheckBox(event.target);
            if (cb) {
                let e = ui.getListItemOfElement(cb);
                if (e) {
                    let isCmdEnabled = ui.isCheckBoxSelected(cb);
                    share.setRoleCmdEnabled( e.role, isCmdEnabled);
                    if (isCmdEnabled && !e.isSubscribed) {
                        share.subscribeToExtRole( e.role, true);
                        ui.updateListItem( view, e);
                    }
                }
            }
        }

        ui.setListItemDisplayColumns(view, ["fit", "header"], [
            { name: "ext role", tip: "", width: "8.8rem", attrs: ["alignLeft"], map: e=>e.role },
            { name: "pub", tip: "is role currently published", width: "2.5rem", attrs: [], map: e=> e.isPublishing ? '✓' : '' },
            { name: "sub", tip: "are we subscribed to role (messages)", width: "2.5rem", attrs: [], map: e => ui.createCheckBox( e.isSubscribed, toggleSubscription) },
            { name: "cmd", tip: "do we accept commands from this role (e.g. view changes)", width: "2.5rem", attrs: [], map: e => ui.createCheckBox( e.isCmdEnabled, toggleCmd) }
        ]);
    }
    return view;
}

function initMsgList() {
    let view = ui.getList("share.role.msg.list");
    if (view) {
        ui.setListItemDisplayColumns(view, ["fit", "header"], [
            { name: "time", tip: "time of send", width: "5rem", attrs:["small", "fixed"], map: e=> util.toLocalTimeString(e.date) },
            { name: "role", tip: "role of msg sender", width: "4rem", attrs: ["alignLeft", "small"], map: e=>e.role },
            { name: "", tip:"", width: "1rem", attrs: [], map: e=> share._getOwnRole(e.role) ? '>' : '' },
            { name: "message", tip: "message text", width: "25rem", attrs: [], map: e=>e.msg },
            { name: "", tip: "message has content (select to show)", width: "1rem", attrs: [], map: e=> e.content ? '≡' : '' },
        ]);
    }
    return view;
}

function addOwnRole (event) {
    let newRole = ui.getFieldValue(addRoleEntry);
    if (newRole) {
        share.requestRole(newRole); // this will come back to us as a 'newOwner' message
    }
}


function deleteRole(event) {
    let roleEntry = ui.getSelectedListItem( ownRoleList); // { role, isPublishing, nSubscribers }
    if (roleEntry) {
        share.releaseRole( roleEntry.role); // list is updated when the server responds with 'rolesDropped'
    }
}

function clearRoleSelection(event){
    ui.clearSelectedListItem( ownRoleList);
}

function subscribeAll (event) {
    for (let e of share._extRoles.values()) {
        share.subscribeToExtRole(e.role, true);
        ui.updateListItem(extRoleList, e);
    }
}

// note that "sub all" does not enable commands - this has to be done explicitly for each role
function unsubscribeAll (event) {
    for (let e of share._extRoles.values()) {
        share.subscribeToExtRole(e.role, false);
        share.setRoleCmdEnabled(e.role, false);
        ui.updateListItem(extRoleList, e);
    }
}

function sendMsg(event) {
    let selRoleEntry = ui.getSelectedListItem( ownRoleList);
    if (selRoleEntry && selRoleEntry.isPublishing) {
        if (isShowingMsgContent()) ui.clearSelectedListItem( msgList); // this restores the draft content

        let msgText = ui.getFieldValue(msgEntry);
        let content = ui.getTextAreaContent( msgContent);
        if (!content || content.trim().length == 0) content = undefined;

        if (msgText && msgText.length > 0) {
            share.publishMsg(selRoleEntry.role, msgText, content);
            ui.setField( msgEntry, null);
            ui.clearTextAreaContent( msgContent);
            draftContent = "";
        } else if (content) {
            dialogs.alert("please enter message text for content");
        }

    } else {
        dialogs.alert("please select publishing role for message");
    }
}

// the msgContent TextArea is read-only while it shows the content of a selected message
function isShowingMsgContent() {
    return msgContent.readOnly;
}

function selectMsg(event) {
    let msg = event.detail.curSelection;
    if (msg) {
        if (!isShowingMsgContent()) {
            draftContent = ui.getTextAreaContent( msgContent) || "";
            msgContent.readOnly = true;
            msgContent.classList.add("readonly");
        }
        ui.setTextAreaContent( msgContent, msg.content || "");
        if (msg.content) ui.expandPanel( msgContentPanel, true);

    } else if (isShowingMsgContent()) { // back to entering content for the next message to send
        msgContent.readOnly = false;
        msgContent.classList.remove("readonly");
        ui.setTextAreaContent( msgContent, draftContent);
    }
}

function clearMsgSelection(event) {
    ui.clearSelectedListItem( msgList);
}

// is the user currently entering a message to send
function isComposingMsg() {
    if (ui.getFieldValue(msgEntry)) return true;
    let content = isShowingMsgContent() ? draftContent : ui.getTextAreaContent( msgContent);
    return content && content.length > 0;
}

async function clearMsgList (event) {
    if (await dialogs.confirm("do you want to clear all messages?")) {
        messages = [];
        ui.clearList( msgList);
    }
}

/* #endregion share window */

/* #region data window *******************************************************************************/

/* #region data window ******************************************************************************/

function createDataIcon() {
    return ui.Icon("./asset/odin_share/shape.svg", (e)=> ui.toggleWindow(e,'share.data'), "shared data");
}

function createDataWindow() {
    return ui.Window("Shared Data", "share.data", "./asset/odin_share/share.svg")(
        ui.LayerPanel("sharedData"),

        ui.ColumnContainer()(
            ui.TextInput("filter", "share.data.filter", "20rem", {isFixed: true, placeHolder: "key pattern of shown items (e.g. incident/**)", changeAction: filterChanged}),
            ui.TreeList("share.data.dir.list", 17, "33rem", selectShareEntry),
            ui.RowContainer("end")(
                ui.Button("clear local", clearLocalItems, "6rem"),
                ui.Button("store local", saveLocalItems, "6rem"),
                ui.Button("load local", loadLocalItems, "6rem"),
                ui.HorizontalSpacer(2),
                ui.Button("∅", clearItemEntities)
            )
        ),
        ui.Panel("item", true)(
            (keyEntry = ui.TextInput( "key","share.data.obj.key", "24rem", {isFixed: true, placeHolder: "enter item key (path)", changeAction: keyChanged, noAutocomplete: true})),
            ui.RowContainer()(
                (typeChoice = ui.Choice( "type", "share.data.obj.type", selectType, "8rem")),
                ui.HorizontalSpacer(0.4),
                (localCb = ui.CheckBox("local", null, "share.data.obj.cb-local", true)),
                ui.HorizontalSpacer(0.6),
                (editorChoice = ui.Choice("editor", "share.data.editor", null, "10rem")),
                ui.Button( "run", runSelectedEditor)
            )
        ),
        ui.Panel("item source", false)(
            (commentEntry = ui.TextInput( "comment", "share.data.obj.cmt", "28.5rem", {isFixed: true, placeHolder: "enter (optional) item comment"})),
            (dataEntry = ui.TextArea("share.data.obj.text", "33rem", "8lh", {isFixed: true})),
            ui.RowContainer("end")(
                ui.Button("del", removeItem),
                ui.HorizontalSpacer(1),
                ui.Button("save", saveItem)
            )
        ),
        ui.Panel("view parameters", false)(
            ui.RowContainer()(
                ui.CheckBox("label stats", toggleLabelStats, null, renderOpts.labelStats),
                ui.CheckBox("fill", toggleFillAreas, null, renderOpts.fill),
                ui.HorizontalSpacer(0.6),
                ui.ColorField("color", "share.data.color", true, "2rem", { changeAction: colorChanged }),
            ),

            ui.Slider("fill alpha", "share.data.fill.alpha", fillAlphaChanged),
            ui.Slider("line width", "share.data.line_width", lineWidthChanged),
            ui.Slider("point size", "share.data.point_size", pointSizeChanged),
        )
    );
}

function initViewParameters () {
    let e = ui.getSlider("share.data.line_width");
    ui.setSliderRange(e, 1, 10, 1, util.f_0);
    ui.setSliderValue( e, renderOpts.lineWidth);

    e = ui.getSlider("share.data.fill.alpha");
    ui.setSliderRange(e, 0, 1, 0.1, util.f_1);
    ui.setSliderValue( e, renderOpts.fillAlpha);

    e = ui.getSlider("share.data.point_size");
    ui.setSliderRange(e, 1, 10, 1, util.f_0);
    ui.setSliderValue( e, renderOpts.pointSize);

    ui.setField( ui.getField("share.data.color"), renderOpts.color.toCssHexString());
}


function toggleFillAreas (event) {
    renderOpts.fill = ui.isCheckBoxSelected(event);
    // TODO - re-render
}

function toggleLabelStats (event) {
    renderOpts.labelStats = ui.isCheckBoxSelected(event);
}

function colorChanged (event) {
    let clrSpec = event.target.value;
    if (clrSpec) {
        let color = Cesium.Color.fromCssColorString(clrSpec);
        if (color) {
            renderOpts.color = color;
            odinCesium.requestRender();
        } else { dialogs.alert("invalid color spec: " + clrSpec) }
    }
}

function fillAlphaChanged (event) {
    renderOpts.fillAlpha = ui.getSliderValue(event.target);
    odinCesium.requestRender();
}

function lineWidthChanged (event) {
    renderOpts.lineWidth = ui.getSliderValue(event.target);
    odinCesium.requestRender();
}

function pointSizeChanged (event) {
    renderOpts.pointSize = ui.getSliderValue(event.target);
    odinCesium.requestRender();
}

function clearItemEntities () {
    shareDataSource.entities.removeAll();
    ui.updateListItems(dirView);
    odinCesium.requestRender();
}

function initDirView() {
    let view = ui.getList("share.data.dir.list");
    if (view) {
        ui.setListItemDisplayColumns(view, ["fit", "header"], [
            { name: "show", tip: "render selected item", width: "2.5rem", attrs:[], map: e=> itemRenderCb(e) },
            { name: "loc", tip: "item is local", width: "2rem", attrs: [], map: e => (e && e.isLocal) ? 'loc' : '' },
            { name: "owner", tip: "owner of item", width: "7rem", attrs: [], map: e => (e && e.owner) ? e.owner : '' },
            { name: "type", tip: "item type", width: "6rem", attrs: ["small"], map: e=> e ? e.type : '' }
        ]);
    }
    return view;
}

function showShareLayer (cond) {
    shareDataSource.show = cond;
    odinCesium.requestRender();
}

function itemRenderCb (e) {
    return (e && e.type && e.type.startsWith("Geo")) ? ui.createCheckBox( isItemShowing(e), toggleShowItem) : "";
}

function isItemShowing (e) {
    return shareDataSource.entities.getById( e.key);
}

function toggleShowItem(event) {
    let cb = ui.getCheckBox(event.target);
    if (cb) {
        let e = ui.getListItemOfElement(cb);
        if (ui.isCheckBoxSelected(cb)) {
            showItemEntity(e);
        } else {
            shareDataSource.entities.removeById( e.key);
        }
        odinCesium.requestRender();
    }
}

function showItemEntity (e) {
    let entity = getItemEntity(e);
    if (entity) {
        shareDataSource.entities.removeById( e.key); // make sure we don't leave an old one around
        shareDataSource.entities.add( entity);
    }
}

//--- the watched items (tree content)

function filterChanged (event) {
    let pattern = ui.getFieldValue( event.target).trim() || DEFAULT_FILTER;
    try {
        main.shareKeyRegExp( pattern); // check syntax before we drop the current watch
        watchItems( pattern);
    } catch (e) {
        dialogs.alert( `invalid key pattern: ${e.message}`);
    }
}

async function watchItems (pattern) {
    if (itemWatch) {
        itemWatch.unwatch();
        itemWatch = null;
    }
    try {
        itemWatch = await main.watchShared( { key: pattern }, handleItemChange);
        setItems( itemWatch.items);
    } catch (e) {
        console.error("failed to watch shared items: ", e);
    }
}

function setItems (newItems) {
    items = new Map( newItems.map( i => [i.key, i]));
    ui.setTree( dirView, ExpandableTreeNode.from( newItems, e=>e.key));
}

function handleItemChange (change) {
    switch (change.op) {
        case "set": itemSet( change.item); break;
        case "remove": itemRemoved( change.key); break;
        case "reset": setItems( change.items); break;
    }
}

function itemSet (item) {
    let old = items.get( item.key);
    items.set( item.key, item);

    if (old) {
        ui.replaceNodeItem( dirView, old, item);
    } else if (!ui.sortInTreeItem( dirView, item, item.key)) {
        setItems( Array.from( items.values()).sort( (a,b) => a.key.localeCompare(b.key)));
    }

    if (pendingSavedKeys.has( item.key)) {
        pendingSavedKeys.delete( item.key);
        showItemEntity( item);
        ui.selectNodePath( dirView, item.key);
        odinCesium.requestRender();
    } else if (old && isItemShowing( old)) {
        showItemEntity( item); // update rendering
        odinCesium.requestRender();
    }

    if (selItem && selItem.key == item.key) selItem = item;
}

function itemRemoved (key) {
    if (items.delete( key)) {
        if (selItem && selItem.key == key) selItem = undefined;
        ui.removeTreeItemPath( dirView, key);
        shareDataSource.entities.removeById( key);
        odinCesium.requestRender();
    }
}

//--- item selection and editing

// tree list selection in dirView
function selectShareEntry(event) {
    let e = ui.getSelectedListItem(dirView);
    if (e && e.type) { // data item selected
        selItem = e;
        ui.setField( keyEntry, e.key);
        ui.selectChoiceItem( typeChoice, e.type);
        ui.setCheckBox( localCb, e.isLocal == true);
        ui.setField( commentEntry, e.comment);
        setDataEntry( JSON.stringify(e.data, 0, 2));
        updateEditorChoices();
        return;
    }

    selItem = null;
    let node = ui.getSelectedTreeNode( dirView);
    if (node) { // parent (non-data) node selected - use as key prefix
        ui.setField( keyEntry, node.collectNamesUp('/') + '/');
        ui.setField( commentEntry, null);
        setTemplate();
    }
}

function selectType (event) {
    if (!selItem || selItem.type != selectedType()) setTemplate();
    updateEditorChoices();
}

function selectedType () {
    return ui.getSelectedChoiceValue( typeChoice);
}

function setTemplate () {
    let type = selectedType();
    if (type) setDataEntry( main.typeTemplate( type));
}

function setDataEntry (src) {
    ui.setTextAreaContent( dataEntry, src);
}

// triggered when keyEntry changed
function keyChanged (event) {
    let key = main.canonicalShareKey( ui.getFieldValue(keyEntry));
    let item = key ? items.get( key) : null;
    if (item) {
        ui.selectNodePath( dirView, key);
    } else {
        selItem = null;
        ui.setField( commentEntry, null);
    }
}

function updateEditorChoices () {
    let type = selectedType();
    let editors = type ? main.getShareEditorEntriesForItemType( type) : null;
    if (editors && editors.length > 0)  {
        ui.setChoiceItems( editorChoice, editors, 0);
    } else {
        ui.clearChoiceItems( editorChoice);
    }
}

// triggered when pressing "del" button
async function removeItem (event) {
    let key = main.canonicalShareKey( ui.getFieldValue(keyEntry));
    let item = key ? items.get(key) : null;
    if (item) {
        if (await dialogs.confirm(`remove ${item.isLocal ? "local" : "shared"} item '${key}'?`)) {
            let res = await main.deleteSharedItem( key, item.isLocal);
            if (!res.ok) dialogs.alert( `failed to remove '${key}': ${res.error}`);
        }
    } else {
        dialogs.alert("missing key or unknown item");
    }
}

// triggered when pressing "save" button (or when an editor returns a value)
async function saveItem (event) {
    let key = main.canonicalShareKey( ui.getFieldValue(keyEntry));
    let comment = ui.getNonEmptyFieldValue(commentEntry);
    let dataSrc = ui.getTextAreaContent( dataEntry);
    let isLocal = ui.isCheckBoxSelected( localCb);
    let type = selectedType();

    if (!key) { dialogs.alert("missing or invalid item key"); return; }
    if (!type || !dataSrc || dataSrc.length == 0) { dialogs.alert("missing item type or data"); return; }

    let data;
    try {
        data = JSON.parse(dataSrc);
    } catch (error) {
        dialogs.alert("invalid JSON: " + error);
        return;
    }
    if (!main.checkType( type, data)) {
        dialogs.alert(`data is not a valid ${type} value`);
        return;
    }

    pendingSavedKeys.add(key);
    let res = await main.putSharedItem( key, type, data, { isLocal, comment, overwrite: true });
    if (!res.ok) {
        pendingSavedKeys.delete(key);
        dialogs.alert( `failed to save '${key}': ${res.error}`);
    }
}

async function saveLocalItems() {
    let localItems = (await main.queryShared()).filter( i => i.isLocal);
    localStorage.setItem( LOCAL_SHARE, JSON.stringify( localItems));
    dialogs.alert( `stored ${localItems.length} local items in browser storage`, "Store Local Items");
}

async function loadLocalItems() {
    let json = localStorage.getItem(LOCAL_SHARE);
    let stored = json ? JSON.parse(json) : [];
    for (let e of stored) {
        if (e.value) e = { key: e.key, type: e.value.type, data: e.value.data, comment: e.value.comment }; // old format
        await main.putSharedItem( e.key, e.type, e.data, { isLocal: true, comment: e.comment });
    }
    if (stored.length == 0) dialogs.alert("no stored local items", "Load Local Items");
}

async function clearLocalItems() {
    let localItems = (await main.queryShared()).filter( i => i.isLocal);
    if (localItems.length > 0 && await dialogs.confirm(`remove ${localItems.length} local items?`)) {
        for (let e of localItems) await main.deleteSharedItem( e.key, true);
    }
}

/* #endregion data window */

/* #region data entities ****************************************************************************/

function runSelectedEditor(event) {
    let key = main.canonicalShareKey( ui.getFieldValue(keyEntry));

    function valueCallback (data) {
        setDataEntry( JSON.stringify(data, 0, 2));
        saveItem(null);
    }

    if (key) {
        let e = ui.getSelectedChoiceValue(editorChoice);
        if (e) {
            shareDataSource.entities.removeById(key); // don't keep the entity while we are editing
            ui.selectChoiceItem(typeChoice, e.type); // if we run the editor we select a type
            e.editor( (selItem && selItem.type == e.type) ? selItem.data : null, valueCallback);
        } else {
            dialogs.alert("no editor selected");
        }
    } else {
        dialogs.alert("no valid item key to edit");
    }
}

function getItemLabelText (e) {
    let s = (renderOpts.labelPath ? e.key : main.shareKeyName(e.key));

    if (renderOpts.labelStats) {
        let data = e.data;
        switch (e.type) {
            case "GeoLine": s += lineStats(data); break;
            case "GeoLineString": s += polylineStats(data); break;
            case "GeoRect": s += rectStats(data); break;
            case "GeoPolygon": s += polygonStats(data); break;
            case "GeoCircle": s += circleStats(data); break;
        }
    }

    return s;
}

function lineStats (geoLine) {
    let dist = util.distanceBetweenGeoPoints( geoLine.start, geoLine.end);
    return `\n${util.lengthString( dist, odinCesium.isMetric)}`;
}

function polylineStats (geoLineString) {
    let dist = util.distanceOverGeoPoints(geoLineString.points);
    return `\n${util.lengthString( dist, odinCesium.isMetric)}`;
}

function rectStats (geoRect) {
    let isMetric = odinCesium.isMetric;
    let area = util.geoRectArea(geoRect);
    let h = util.distanceBetweenGeoPos( geoRect.west, geoRect.north, geoRect.west, geoRect.south);
    let w = area / h;
    let perim = 2 * (w + h);

    let as = util.areaString(area, isMetric);
    let ws = util.lengthString( w, isMetric);
    let hs = util.lengthString( h, isMetric);
    let ps = util.lengthString( perim, isMetric);

    return `\n${as}\n${ws} × ${hs}\n${ps}`;
}

function circleStats (geoCircle) {
    let rs = util.lengthString( geoCircle.radius, odinCesium.isMetric);
    let as = util.areaString( Math.PI * geoCircle.radius*geoCircle.radius, odinCesium.isMetric);
    let ps = util.lengthString( 2*Math.PI * geoCircle.radius, odinCesium.isMetric);

    return `\n${as}\n${rs}\n${ps}`;
}

function polygonStats (geoPolygon) {
    let perim = util.distanceOverGeoPoints(geoPolygon.exterior);
    let area = util.geoPolygonArea( geoPolygon.exterior);

    let as = util.areaString( area, odinCesium.isMetric);
    let ps = util.lengthString( perim, odinCesium.isMetric);

    return `\n${as}\n${ps}`;
}

function getItemEntity (e) {
    if (e.type) {
        switch (e.type) {
            case "GeoPoint": case "GeoPoint3": return createPointEntity(e);
            case "GeoLine": return createLineEntity(e);
            case "GeoLineString": return createLineStringEntity(e);
            case "GeoRect": return createRectEntity(e);
            case "GeoPolygon": return createPolygonEntity(e);
            case "GeoCircle": return createCircleEntity(e);
            default: return null;
        }
    }
}

function createPointEntity(e) {
    let d = e.data;
    return new Cesium.Entity({
        id: e.key,
        name: e.key,
        position: Cesium.Cartesian3.fromDegrees( d.lon, d.lat, 0),
        label: entityLabel( getItemLabelText(e)),
        point: {
            pixelSize: new Cesium.CallbackProperty( ()=>renderOpts.pointSize, false),
            color: new Cesium.CallbackProperty( ()=>renderOpts.color.withAlpha( renderOpts.fillAlpha), false),
            outlineColor: new Cesium.CallbackProperty( ()=>renderOpts.color, false),
            outlineWidth: 1,
            heightReference: Cesium.HeightReference.CLAMP_TO_GROUND
            //distanceDisplayCondition: config.pointDC,
        }
    });
}

function createLineEntity(e) {
    let d = e.data;
    let points = [
        Cesium.Cartesian3.fromDegrees( d.start.lon, d.start.lat),
        Cesium.Cartesian3.fromDegrees( d.end.lon, d.end.lat),
    ];
    let midPoint =  Cesium.Cartesian3.fromDegrees( (d.start.lon + d.end.lon)/2, (d.start.lat + d.end.lat)/2);

    let colorMaterial = new Cesium.ColorMaterialProperty();
    colorMaterial.color = new Cesium.CallbackProperty( ()=>renderOpts.color, false);

    return new Cesium.Entity({
        id: e.key,
        name: e.key,
        position: midPoint,
        label: entityLabel( getItemLabelText(e)),
        polyline: {
            positions: points,
            clampToGround: true,
            material: colorMaterial,
            width: new Cesium.CallbackProperty( ()=>renderOpts.lineWidth, false)
        }
    });
}

function createLineStringEntity(e){
    let d = e.data;
    let points = d.points.map( p=> Cesium.Cartesian3.fromDegrees( p.lon, p.lat));
    let idx = Math.floor(points.length/2);
    let pos = Cesium.Cartesian3.fromDegrees( (d.points[idx].lon + d.points[idx+1].lon)/2, (d.points[idx].lat + d.points[idx+1].lat)/2);

    let colorMaterial = new Cesium.ColorMaterialProperty();
    colorMaterial.color = new Cesium.CallbackProperty( ()=>renderOpts.color, false);

    return new Cesium.Entity({
        id: e.key,
        name: e.key,
        position: pos,
        label: entityLabel( getItemLabelText(e)),
        polyline: {
            positions: points,
            clampToGround: true,
            material: colorMaterial,
            width: new Cesium.CallbackProperty( ()=>renderOpts.lineWidth, false)
        }
    });
}

function createRectEntity(e) {
    let d = e.data;
    let center =  Cesium.Cartesian3.fromDegrees( (d.east + d.west)/2, (d.north + d.south)/2);

    let colorMaterial = new Cesium.ColorMaterialProperty();
    colorMaterial.color = new Cesium.CallbackProperty( ()=>renderOpts.color, false);

    let fillColorMaterial = new Cesium.ColorMaterialProperty();
    fillColorMaterial.color = new Cesium.CallbackProperty( ()=>renderOpts.color.withAlpha(renderOpts.fillAlpha), false);

    // Cesium rect properties do not support outlines that are clampToGround so we turn this into a polygon
    let points = [];
    points.push( Cesium.Cartesian3.fromDegrees( d.west, d.north));
    points.push( Cesium.Cartesian3.fromDegrees( d.east, d.north));
    points.push( Cesium.Cartesian3.fromDegrees( d.east, d.south));
    points.push( Cesium.Cartesian3.fromDegrees( d.west, d.south));
    points.push( points[0]);

    return new Cesium.Entity({
        id: e.key,
        name: e.key,
        position: center,
        label: entityLabel( getItemLabelText(e)),

        polygon: {
            hierarchy: points,
            heightReference: Cesium.CLAMP_TO_GROUND,
            fill: new Cesium.CallbackProperty( ()=>renderOpts.fill, false),
            material: fillColorMaterial,
            zIndex: 2,
        },
        polyline: {
            positions: points,
            clampToGround: true,
            material: colorMaterial,
            width: new Cesium.CallbackProperty( ()=>renderOpts.lineWidth, false)
        }
    });
}

function createCircleEntity(e) {
    let d = e.data;
    let center = Cesium.Cartesian3.fromDegrees( d.lon, d.lat);

    let colorMaterial = new Cesium.ColorMaterialProperty();
    colorMaterial.color = new Cesium.CallbackProperty( ()=>renderOpts.color, false);

    let fillColorMaterial = new Cesium.ColorMaterialProperty();
    fillColorMaterial.color = new Cesium.CallbackProperty( ()=>renderOpts.color.withAlpha(renderOpts.fillAlpha), false);

    let outline = odinCesium.circleOutline( center, d.radius);

    return new Cesium.Entity( {
        id: e.key,
        name: e.key,
        position: center,
        label: entityLabel( getItemLabelText(e)),
        point: {
            pixelSize: new Cesium.CallbackProperty( ()=>renderOpts.pointSize, false),
            color: new Cesium.CallbackProperty( ()=>renderOpts.color.withAlpha( renderOpts.fillAlpha), false),
            outlineColor: new Cesium.CallbackProperty( ()=>renderOpts.color, false),
            outlineWidth: 1,
            heightReference: Cesium.HeightReference.CLAMP_TO_GROUND
            //distanceDisplayCondition: config.pointDC,
        },
        polyline: {
            positions: outline,
            clampToGround: true,
            material: colorMaterial,
            width: new Cesium.CallbackProperty( ()=>renderOpts.lineWidth, false)
        },
        polygon: {
            hierarchy: outline,
            heightReference: Cesium.CLAMP_TO_GROUND,
            fill: new Cesium.CallbackProperty( ()=>renderOpts.fill, false),
            material: fillColorMaterial,
        }
        //ellipse: {
        //    heightReference: Cesium.HeightReference.CLAMP_TO_GROUND,
        //    height: 0,
        //    fill: new Cesium.CallbackProperty( ()=>renderOpts.fill, false),
        //    material: fillColorMaterial,
        //    semiMajorAxis: d.radius,
        //    semiMinorAxis: d.radius
        //}
    });
}

function createPolygonEntity(e){
    let d = e.data;
    let exterior = d.exterior.map( p=> Cesium.Cartesian3.fromDegrees( p.lon, p.lat));
    exterior.push( exterior[0]); // close the polygon

    let cp = util.centerLonLat(d.exterior);
    let center = Cesium.Cartesian3.fromDegrees( cp.lon, cp.lat);

    let colorMaterial = new Cesium.ColorMaterialProperty();
    colorMaterial.color = new Cesium.CallbackProperty( ()=>renderOpts.color, false);

    let fillColorMaterial = new Cesium.ColorMaterialProperty();
    fillColorMaterial.color = new Cesium.CallbackProperty( ()=>renderOpts.color.withAlpha(renderOpts.fillAlpha), false);

    return new Cesium.Entity({
        id: e.key,
        name: e.key,
        position: center,
        label: entityLabel( getItemLabelText(e)),
        polygon: {
            hierarchy: exterior,
            heightReference: Cesium.CLAMP_TO_GROUND,
            fill: new Cesium.CallbackProperty( ()=>renderOpts.fill, false),
            material: fillColorMaterial,
            zIndex: 2,
        },
        polyline: {
            positions: exterior,
            clampToGround: true,
            material: colorMaterial,
            width: new Cesium.CallbackProperty( ()=>renderOpts.lineWidth, false)
        }
    });
}

function entityLabel (key) {
    return {
        text: key,
        scale: 0.8,
        heightReference: Cesium.HeightReference.CLAMP_TO_GROUND,
        horizontalOrigin: Cesium.HorizontalOrigin.LEFT,
        verticalOrigin: Cesium.VerticalOrigin.TOP,
        font: renderOpts.labelFont,
        fillColor: renderOpts.color,
        showBackground: false,
        backgroundColor: renderOpts.labelBackground,
        pixelOffset: renderOpts.labelOffset,
        distanceDisplayCondition: renderOpts.labelDC,
        disableDepthTestDistance: Number.POSITIVE_INFINITY
    };
}

/* #endregion data entities */

/* #region websocket messages ***********************************************************************/


/* #endregion data entities */

/* #region role messages *****************************************************************************/

function handleRoleMessages (msgType, msg) {
    switch (msgType) {
        // own roles
        case "roleAccepted": handleRoleAccepted(msg); break;
        case "roleRejected": handleRoleRejected(msg); break;

        // ext roles
        case "initExtRoles": handleInitExtRoles(msg); break;
        case "extRoleAdded": handleExtRoleAdded(msg); break;

        case "rolesDropped": handleRolesDropped(msg); break;

        case "startPublish": handleExtRolePublished(msg, true); break;
        case "publishCmd": handlePublishCmd(msg); break;
        case "publishMsg": handlePublishMsg(msg); break;
        case "stopPublish": handleExtRolePublished(msg, false); break;

        case "updateRole": handleUpdateRole(msg); break;

        default: console.log("ignoring unknown share message of type: ", msgType);
    }
}

function handleRoleAccepted (roleEntry) {
    share._roleAccepted( roleEntry ); // we still get a separate 'rolePublished' when that happens
    ui.setListItems( ownRoleList, share._ownRolesList());
    ui.setField( addRoleEntry, null);
}

function handleRoleRejected (newRole) {
    dialogs.alert("user role rejected: " + newRole);
}

function handleInitExtRoles (roleEntries) {
    share._initExtRoles(roleEntries);
    ui.setListItems( extRoleList, share._extRolesList());
}

function handleExtRoleAdded (roleEntry) {
    share._extRoleAdded( roleEntry);
    ui.setListItems( extRoleList, share._extRolesList());
}

function handleUpdateRole (roleEntry) {
    let res = share._updateRole(roleEntry);
    if (res.ownRolesChanged){
        let e = share._getOwnRole(roleEntry.role);
        ui.updateListItem( ownRoleList, e);
    }
    if (res.extRolesChanged) {
        let e = share._getExtRole(roleEntry.role);
        ui.updateListItem( extRoleList, e);
    }
}

function handleRolesDropped (droppedRoles) {
    let res = share._dropRoles(droppedRoles);

    if (res.ownRolesChanged){
        ui.setListItems( ownRoleList, share._ownRolesList());
    }
    if (res.extRolesChanged) {
        ui.setListItems( extRoleList, share._extRolesList());
    }
}

function handleExtRolePublished(role, isPublishing) {
    let e = share._setExtRolePublished(role,isPublishing);
    if (e) {
        ui.updateListItem( extRoleList, e);
    }
}

// handle incoming publish cmd if we are subscribed to that role and have explicitly enabled its commands
function handlePublishCmd (publishedCmd) {
    if (share._acceptsCmdsFromExtRole( publishedCmd.role)) {
        main.notifySyncHandlers( JSON.parse(publishedCmd.cmd));
    }
}

function handlePublishMsg (publishedMsg){
    if (messages.length >= config.maxMessages) {
        messages.splice(0,1);
    }
    messages.push( publishedMsg);

    // don't auto-select (i.e. show content of) our own messages or new messages while the user is composing one
    let isOwnMsg = share._getOwnRole( publishedMsg.role) != undefined;
    let autoSelect = !isOwnMsg && (isShowingMsgContent() || !isComposingMsg());

    ui.setListItems( msgList, messages); // this clears the selection
    if (autoSelect) {
        ui.selectLastListItem( msgList);
    } else {
        ui.getList( msgList).lastElementChild?.scrollIntoView({ block: "nearest" });
    }
}

/* #endregion role messages */
