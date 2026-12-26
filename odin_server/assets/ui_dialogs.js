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

// themed replacements for the native browser alert(), confirm() and prompt() dialogs plus portable file open/save
// functions. Dialogs are HTML <dialog> elements shown with showModal(), i.e. they are centered, modal and in the
// top layer (above all windows, regardless of z-index). All functions are async - callers have to await the result:
//
//     if (await dialogs.confirm("remove entry?")) { ... }
//
// Note this is only meant for dialogs with simple elements (text, text input, buttons, lists). Tooltips and popup menus
// of ui.js widgets are not rendered on top of modal dialogs.

// note ui.js also imports this module - the cycle is safe since we only use ui functions when a dialog is shown
import * as ui from "./ui.js";
import * as data from "./ui_data.js";
import * as main from "./main.js";

var openDialogs = [];

export function isModalDialogOpen() {
    return openDialogs.length > 0;
}

/// show a message. Resolves once the dialog is closed
export async function alert (msg, title="Alert") {
    let okButton = createButton("OK", "ok");
    let dlg = createDialog( title, [createMessage(msg)], [okButton]);
    await runDialog( dlg, okButton);
}

/// ask for confirmation. Resolves to true if the user clicked "OK", false otherwise (including Escape)
export async function confirm (msg, title="Confirm", okLabel="OK", cancelLabel="Cancel") {
    let okButton = createButton(okLabel, "ok");
    let dlg = createDialog( title, [createMessage(msg)], [createButton(cancelLabel, "cancel"), okButton]);
    return (await runDialog( dlg, okButton)) === "ok";
}

/// ask for a text input. Resolves to the entered text or null if the dialog was cancelled
export async function prompt (msg, defaultValue="", title="Input") {
    let input = createTextInput(defaultValue);
    let dlg = createDialog( title, [createMessage(msg), input], [createButton("Cancel", "cancel"), createButton("OK", "ok")]);
    onEnterKey( input, () => dlg.close("ok"));

    return (await runDialog( dlg, input)) === "ok" ? input.value : null;
}

//--- authentication dialogs (used by auth.js). These only collect input - the protocol is implemented by auth.js

const LOGIN_LABELS = { passkey: "Use passkey", totp: "Login with code", password: "Login with password" };
const ENROLL_LABELS = { passkey: "Passkey", totp: "Authenticator app", password: "Password" };

/// login dialog. `opts.methods` is an array of enabled methods ("passkey", "totp", "password") in order of
/// preference. Optional `opts.username` (initial user name), `opts.message` and `opts.error` (shown in alert color).
/// The dialog can't be cancelled. Resolves to `{method, username, secret}` with `secret` being the TOTP code or the
/// password (undefined for passkeys)
export async function loginDialog (opts={}) {
    let methods = (opts.methods && opts.methods.length) ? opts.methods : ["password"];
    let contents = [];
    if (opts.message) contents.push( createMessage( opts.message));
    if (opts.error) contents.push( createError( opts.error));

    let user = createField( "user", "text", opts.username || "", "username webauthn");
    contents.push( user.row);
    let code = methods.includes("totp") ? createField( "code", "text", "", "one-time-code", {inputmode: "numeric", maxlength: "8"}) : null;
    if (code) contents.push( code.row);
    let pw = methods.includes("password") ? createField( "password", "password", "", "current-password") : null;
    if (pw) contents.push( pw.row);

    let buttons = methods.map( m => createButton( LOGIN_LABELS[m] || m, m));
    let dlg = createDialog( opts.title || "Login", contents, buttons);
    preventCancel( dlg);

    // Enter submits with the method of the respective field
    onEnterKey( user.input, () => dlg.close( methods[0]));
    if (code) onEnterKey( code.input, () => dlg.close("totp"));
    if (pw) onEnterKey( pw.input, () => dlg.close("password"));

    let focus = user.input.value ? (code ? code.input : (pw ? pw.input : buttons[0])) : user.input;
    let method = await runDialog( dlg, focus);
    let secret = (method == "totp") ? code.input.value.trim() : (method == "password") ? pw.input.value : undefined;
    return { method, username: user.input.value.trim(), secret };
}

/// let the user choose which credential to register. `opts.user` is the user name, `opts.methods` the available
/// methods. Resolves to the selected method or null if cancelled (only possible if `opts.cancelable` is set)
export async function enrollDialog (opts={}) {
    let methods = opts.methods || [];
    let contents = [ createMessage( opts.message || `register a credential for user '${opts.user}':`) ];
    if (opts.error) contents.push( createError( opts.error));
    let buttons = methods.map( m => createButton( ENROLL_LABELS[m] || m, m));
    if (opts.cancelable) buttons.unshift( createButton("Cancel", "cancel"));
    let dlg = createDialog( opts.title || "Register Credential", contents, buttons);
    if (!opts.cancelable) preventCancel( dlg);

    let method = await runDialog( dlg, buttons[ opts.cancelable ? 1 : 0]);
    return methods.includes( method) ? method : null;
}

/// show the QR code / key of a new TOTP secret and ask for the first code. `opts.qrPng` is the base64 encoded PNG
/// of the QR code, `opts.secret` the base32 encoded key. Resolves to the entered code or null if cancelled
export async function totpSetupDialog (opts={}) {
    let contents = [ createMessage("scan the QR code with your authenticator app (or enter the key manually), then enter the current code:") ];
    if (opts.error) contents.push( createError( opts.error));
    let img = document.createElement("IMG");
    img.classList.add("ui_dialog_qr");
    img.src = "data:image/png;base64," + opts.qrPng;
    img.alt = "TOTP QR code";
    contents.push( img);
    let key = document.createElement("DIV");
    key.classList.add("ui_dialog_code");
    key.textContent = (opts.secret || "").replace(/(.{4})/g, "$1 ").trim();
    contents.push( key);
    let code = createField( "code", "text", "", "one-time-code", {inputmode: "numeric", maxlength: "8"});
    contents.push( code.row);

    let dlg = createDialog( opts.title || "Authenticator App", contents, [createButton("Cancel", "cancel"), createButton("Verify", "ok")]);
    onEnterKey( code.input, () => dlg.close("ok"));
    return (await runDialog( dlg, code.input)) === "ok" ? code.input.value.trim() : null;
}

/// ask for a new password (entered twice). Resolves to the password or null if cancelled
export async function newPasswordDialog (opts={}) {
    let minLength = opts.minLength || 12;
    let error = opts.error;
    while (true) {
        let contents = [ createMessage( `new password (at least ${minLength} characters):`) ];
        if (error) contents.push( createError( error));
        let pw = createField( "password", "password", "", "new-password");
        let pw2 = createField( "repeat", "password", "", "new-password");
        contents.push( pw.row, pw2.row);
        let dlg = createDialog( opts.title || "Password", contents, [createButton("Cancel", "cancel"), createButton("OK", "ok")]);
        onEnterKey( pw2.input, () => dlg.close("ok"));

        if ((await runDialog( dlg, pw.input)) !== "ok") return null;
        if (pw.input.value.length < minLength) error = `password too short (min ${minLength} characters)`;
        else if (pw.input.value !== pw2.input.value) error = "passwords do not match";
        else return pw.input.value;
    }
}

/// open the system file picker and resolve to an array of selected File objects (empty if cancelled).
/// `accept` is a comma separated list of extensions and/or mime types (e.g. ".json,image/*").
/// Note this has to be called from a user action (click or keydown handler) or browsers will ignore it
export function openFiles (accept=undefined, multiple=false) {
    return new Promise( (resolve) => {
        let input = document.createElement("INPUT");
        input.type = "file";
        if (accept) input.accept = accept;
        input.multiple = multiple;
        input.style.display = "none";

        let done = (files) => { input.remove(); resolve(files); };
        input.addEventListener("change", () => done( Array.from(input.files)), {once: true});
        input.addEventListener("cancel", () => done( []), {once: true});

        document.body.appendChild(input); // Safari needs it to be in the document
        input.click();
    });
}

/// save `data` as a local file. `data` can be a Blob, string, ArrayBuffer, typed array, a plain object
/// (saved as JSON) or a Promise for any of these (e.g. from canvas.toBlob(), which can be started before calling us).
/// Unless `opts.prompt` is false this first shows a dialog to edit the filename.
/// The file is saved as a download (i.e. location depends on browser settings) unless `opts.native` is set and the
/// browser supports `showSaveFilePicker()` (only Chromium based browsers), in which case the system save dialog is used.
/// Resolves to the name of the saved file or null if the user cancelled
export async function saveFile (data, filename, opts={}) {
    let title = opts.title || "Save File";

    if (opts.native && window.showSaveFilePicker) {
        try {
            let handle = await window.showSaveFilePicker({ suggestedName: filename });
            let writable = await handle.createWritable();
            await writable.write( await toBlob( data, opts.mimeType));
            await writable.close();
            return handle.name;
        } catch (e) {
            if (e.name == "AbortError") return null; // user cancelled
            // SecurityError: no user activation (e.g. after other async ops) - fall back to dialog + download
            if (e.name != "SecurityError") throw e;
        }
    }

    if (opts.prompt !== false) {
        filename = await prompt( "file name:", filename, title);
        if (!filename) return null;
    }

    let blob = await toBlob( data, opts.mimeType);
    let url = URL.createObjectURL(blob);
    let a = document.createElement("A");
    a.href = url;
    a.download = filename;
    a.style.display = "none";
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout( () => URL.revokeObjectURL(url), 10000); // give the browser time to start the download

    return filename;
}

/// ask for a logical pathname of a file to be stored on the server (this is not a replacement for the native, client
/// side file dialog - see `saveFile(..)` for that). The dialog shows a tree with the subdirectories of the logical
/// `root`, which are obtained from the GetPaths endpoint of the server side `service` (`get-paths/<service>/<root>`,
/// `service` being the MOD_PATH of the SpaService that provides the root, see `odin_server::add_get_paths_route`),
/// and a text input for the
/// filename (initialized with `filename`). The filename can have prepended path elements ("a/b/file.txt"), which are
/// appended to the (optional) tree selection. Clicking on the root label (or Escape in the tree) clears the selection.
/// Resolves to the root relative logical path ("<selected-dir>/<filename-dirs>/<filename>") or null if cancelled.
/// `opts.title`, `opts.message` and `opts.rows` (max visible tree rows) are optional
export async function savePath (service, root, filename="", opts={}) {
    let contents = [];
    if (opts.message) contents.push( createMessage( opts.message));

    let error = createError("");
    error.style.display = "none";
    let showError = (msg) => { error.textContent = msg || ""; error.style.display = msg ? "" : "none"; };

    let rootLabel = document.createElement("DIV");
    rootLabel.classList.add("ui_dialog_path_root");
    rootLabel.textContent = root + "/";
    rootLabel.title = "click to clear directory selection";

    let treeContainer = document.createElement("DIV");
    treeContainer.classList.add("ui_dialog_path_tree");
    let tree = ui.TreeList( null, opts.rows || 12, "100%");
    treeContainer.appendChild( tree);

    let file = createField( "file", "text", filename || "", "off");
    let preview = document.createElement("DIV");
    preview.classList.add("ui_dialog_path_preview");

    contents.push( rootLabel, treeContainer, file.row, preview, error);

    let saveButton = createButton("Save", "ok");
    let dlg = createDialog( opts.title || "Save Path", contents, [createButton("Cancel", "cancel"), saveButton]);

    let selectedDir = () => { let node = ui.getSelectedTreeNode( tree); return node ? node.data : null; };
    let result = null;
    let update = () => {
        result = joinLogicalPath( selectedDir(), file.input.value);
        let valid = typeof result === "string";
        preview.textContent = valid ? `${root}/${result}` : result.error;
        preview.classList.toggle( "invalid", !valid);
        saveButton.disabled = !valid;
    };

    tree.addEventListener( "click", update);
    tree.addEventListener( "selectionChanged", update);
    tree.addEventListener( "keydown", (event) => {
        if (event.key == "Escape") { // only clear the selection, don't cancel the dialog
            event.preventDefault();
            ui.clearSelectedListItem( tree);
            update();
        }
    });
    rootLabel.addEventListener( "click", () => { ui.clearSelectedListItem( tree); update(); });
    file.input.addEventListener( "input", update);
    onEnterKey( file.input, () => { if (!saveButton.disabled) dlg.close("ok"); });

    ui.initializeElement( treeContainer); // ui.js lists need a parent to initialize (wrapper)
    update();

    let done = runDialog( dlg, file.input); // show it before we have the paths so that the user can already type
    try {
        let paths = await getPaths( service, root);
        ui.setTree( tree, data.ExpandableTreeNode.from( paths, (p) => p, (p) => false, (p) => false, 0)); // only top level dirs shown
    } catch (e) {
        showError( `cannot get directories of '${root}': ${e.message}`);
    }

    return (await done) === "ok" && typeof result === "string" ? result : null;
}

/// fetch the subdirectory paths ('/' separated, relative to `root`) of a logical root of a server side `service`
/// (MOD_PATH). Note the service is not URI encoded since route paths contain its literal "::" separators
export async function getPaths (service, root) {
    let response = await fetch( `./get-paths/${service}/${encodeURIComponent( root)}`);
    if (!response.ok) throw new Error( `${response.status} ${await response.text()}`);
    return await response.json();
}

/// combine an (optional) directory and a filename with optional prepended path elements into a normalized logical
/// path. Returns the path string or `{error: msg}` if the filename is empty or the path is not valid
export function joinLogicalPath (dir, filename) {
    let fn = (filename || "").trim();
    if (!fn || fn.endsWith("/")) return { error: "no filename" };

    let parts = [];
    for (const s of [dir, fn]) {
        if (s) parts.push( ...s.split("/").map( p => p.trim()).filter( p => p && p != "."));
    }
    if (parts.some( p => p == ".." || p.includes("\\"))) return { error: "invalid path element" };

    return parts.join("/");
}

//--- shared item dialogs (using the main.js query API, i.e. these work with or without a server side share store)

/// let the user select a shared item. `opts`:
///   title, message   - dialog title and optional message
///   key              - key pattern (glob) of selectable items (default all)
///   types            - array of accepted type names (default all)
///   bbox             - optional {west,south,east,north} the item bounds have to intersect
///   validate(item)   - optional (async) callback that can reject a selection by returning an error message string
///                      (anything else accepts the selection)
///   rows             - number of visible tree rows
/// Resolves to the selected item `{key, type, data, comment?, owner?, ..}` or null if cancelled
export async function selectShared (opts={}) {
    let query = { key: opts.key || undefined, types: opts.types || undefined, bbox: opts.bbox || undefined };
    let contents = [];
    if (opts.message) contents.push( createMessage( opts.message));
    contents.push( createMessage( queryDescription( query)));

    let treeContainer = document.createElement("DIV");
    treeContainer.classList.add("ui_dialog_path_tree");
    let tree = ui.TreeList( null, opts.rows || 12, "100%");
    treeContainer.appendChild( tree);

    let details = document.createElement("DIV");
    details.classList.add("ui_dialog_item_details");

    let error = createError("");
    let showError = (msg) => { error.textContent = msg || ""; error.style.display = msg ? "" : "none"; };
    showError(null);

    contents.push( treeContainer, details, error);

    let selectButton = createButton("Select", "select", true);
    let dlg = createDialog( opts.title || "Select Shared Item", contents, [createButton("Cancel", "cancel"), selectButton]);

    let selectedItem = () => { let node = ui.getSelectedTreeNode( tree); return node ? node.data : null; };
    let update = () => {
        let item = selectedItem();
        details.textContent = item ? itemDescription( item) : "";
        selectButton.disabled = !item;
        showError(null);
    };

    let result = null;
    let trySelect = async () => {
        let item = selectedItem();
        if (item) {
            let rejected = opts.validate ? await opts.validate( item) : null;
            if (typeof rejected === "string" && rejected.length > 0) {
                showError( rejected);
            } else {
                result = item;
                dlg.close("select");
            }
        }
    };

    selectButton.addEventListener( "click", trySelect);
    tree.addEventListener( "click", update);
    tree.addEventListener( "selectionChanged", update);
    tree.addEventListener( "dblclick", () => { update(); trySelect(); });
    onEnterKey( tree, trySelect);

    ui.initializeElement( treeContainer); // ui.js lists need a parent to initialize (wrapper)
    update();

    let done = runDialog( dlg, tree);
    try {
        let items = await main.queryShared( query);
        if (items.length == 0) {
            showError("no matching items");
        } else {
            let expand = items.length <= 20 ? 10 : 1;
            ui.setTree( tree, data.ExpandableTreeNode.from( items, (item) => item.key, (item) => false, (item) => false, expand));
        }
    } catch (e) {
        showError( `cannot get shared items: ${e.message}`);
    }

    await done;
    return result;
}

/// let the user store a value as a shared item. `opts`:
///   title, message   - dialog title and optional message
///   type             - type name of the value (required)
///   data             - the value (required)
///   key              - key suggestion
///   comment          - comment suggestion
///   isLocal          - initial state of the "local" checkbox (default true: only shared between modules of this document)
///   overwrite        - initial state of the "overwrite" checkbox (default false: fail if there is an item with that key)
/// The update is performed when the "Share" button is pressed, the dialog stays open to show the result.
/// Resolves to the result of the last successful update `{ok, key, isLocal}` or null if nothing was stored
export async function saveShared (opts={}) {
    let contents = [];
    if (opts.message) contents.push( createMessage( opts.message));

    let value = document.createElement("DIV");
    value.classList.add("ui_dialog_item_details");
    value.textContent = `${opts.type}: ${main.formatShareValue( opts.type, opts.data)}`;

    let key = createField( "key", "text", opts.key || "", "off");
    let comment = createField( "comment", "text", opts.comment || "", "off");

    let isLocal = createCheckBox( "local (only shared within this document)", opts.isLocal === undefined ? true : opts.isLocal);
    let overwrite = createCheckBox( "overwrite existing item", opts.overwrite || false);
    if (!main.hasShareBackend()) { // there is no server store, all items are local
        isLocal.input.checked = true;
        isLocal.input.disabled = true;
    }

    let status = createMessage("");
    status.classList.add("ui_dialog_status");
    let error = createError("");
    let showStatus = (msg, isError) => {
        status.textContent = isError ? "" : (msg || "");
        error.textContent = isError ? msg : "";
        status.style.display = (!isError && msg) ? "" : "none";
        error.style.display = (isError && msg) ? "" : "none";
    };
    showStatus(null);

    contents.push( value, key.row, comment.row, isLocal.row, overwrite.row, status, error);

    let shareButton = createButton("Share", "share", true);
    let closeButton = createButton("Cancel", "cancel");
    let dlg = createDialog( opts.title || "Share Item", contents, [closeButton, shareButton]);

    let result = null;
    let checkKey = () => {
        let k = main.canonicalShareKey( key.input.value);
        shareButton.disabled = !k;
        return k;
    };

    let share = async () => {
        let k = checkKey();
        if (!k) { showStatus( "invalid key", true); return; }

        shareButton.disabled = true;
        showStatus( "sharing..");
        let res;
        try {
            res = await main.putSharedItem( k, opts.type, opts.data, {
                isLocal: isLocal.input.checked,
                comment: comment.input.value.trim() || null,
                overwrite: overwrite.input.checked
            });
        } catch (e) {
            res = { ok: false, error: e.message };
        }

        if (res.ok) {
            result = res;
            showStatus( `stored ${res.isLocal ? "local" : "shared"} item '${res.key}'`);
            closeButton.value = "Close";
        } else {
            showStatus( res.error || "failed", true);
        }
        checkKey();
    };

    shareButton.addEventListener( "click", share);
    key.input.addEventListener( "input", () => { checkKey(); showStatus(null); });
    key.input.addEventListener( "keydown", (e) => { if (e.key == "Enter" && !shareButton.disabled) share(); });
    checkKey();

    let done = runDialog( dlg, key.input);
    let n = key.input.value.length;
    key.input.setSelectionRange( n, n); // the key suggestion is usually a prefix that has to be completed - don't select it
    await done;
    return result;
}

function queryDescription (query) {
    let parts = [];
    parts.push( `key: ${query.key || "*"}`);
    if (query.types && query.types.length > 0) parts.push( `type: ${query.types.join(" | ")}`);
    if (query.bbox) parts.push( `within: ${main.formatShareValue( main.GEO_RECT, query.bbox)}`);
    return parts.join(",  ");
}

function itemDescription (item) {
    let s = `${item.type}${item.isLocal ? " (local)" : ""}: ${main.formatShareValue( item.type, item.data)}`;
    if (item.comment) s += `\n${item.comment}`;
    if (item.owner) s += `\nowner: ${item.owner}`;
    return s;
}

//--- internal functions

async function toBlob (data, mimeType) {
    data = await data;
    if (data instanceof Blob) return data;
    if (typeof data === "string") return new Blob( [data], {type: mimeType || "text/plain"});
    if (data instanceof ArrayBuffer || ArrayBuffer.isView(data)) return new Blob( [data], {type: mimeType || "application/octet-stream"});
    return new Blob( [JSON.stringify(data, null, 2)], {type: mimeType || "application/json"});
}

function createDialog (title, contents, buttons) {
    let dlg = document.createElement("DIALOG");
    dlg.classList.add("ui_dialog");

    let tb = document.createElement("DIV");
    tb.classList.add("ui_titlebar");
    tb.textContent = title;
    dlg.appendChild(tb);

    let content = document.createElement("DIV");
    content.classList.add("ui_dialog_content");
    contents.forEach( e => content.appendChild(e));
    dlg.appendChild(content);

    let buttonBar = document.createElement("DIV");
    buttonBar.classList.add("ui_dialog_buttons");
    buttons.forEach( b => {
        if (!b._noClose) b.addEventListener("click", () => dlg.close(b.dataset.result));
        buttonBar.appendChild(b);
    });
    buttonBar.addEventListener("keydown", (event) => { // Left/Right arrows move focus between buttons
        if (event.key == "ArrowLeft") moveButtonFocus( buttons, -1);
        else if (event.key == "ArrowRight") moveButtonFocus( buttons, 1);
    });
    onEnterKey( buttonBar, () => { // Enter activates the focused button
        if (buttons.includes( document.activeElement)) document.activeElement.click();
    });
    dlg.appendChild(buttonBar);

    // keep keys from reaching global (document/window) key handlers - the Escape default action (cancel) still works
    dlg.addEventListener("keydown", (event) => event.stopPropagation());

    return dlg;
}

// resolves to the returnValue of the dialog ("" if cancelled with Escape)
function runDialog (dlg, focusElement) {
    return new Promise( (resolve) => {
        dlg.addEventListener("close", () => {
            let idx = openDialogs.indexOf(dlg);
            if (idx >= 0) openDialogs.splice(idx, 1);
            dlg.remove();
            resolve(dlg.returnValue);
        }, {once: true});

        if (focusElement) focusElement.autofocus = true; // picked up by showModal() instead of the first focusable element

        document.body.appendChild(dlg);
        dlg.showModal();
        openDialogs.push(dlg);

        if (focusElement) {
            focusElement.focus(); // in case the browser does not honor autofocus for dynamically created dialogs
            if (focusElement.type == "text") focusElement.select();
        }
    });
}

function moveButtonFocus (buttons, delta) {
    let idx = buttons.indexOf( document.activeElement);
    if (idx >= 0) {
        let n = buttons.length;
        buttons[(idx + delta + n) % n].focus();
    }
}

function createMessage (msg) {
    let e = document.createElement("DIV");
    e.classList.add("ui_dialog_msg");
    e.textContent = msg;
    return e;
}

function createError (msg) {
    let e = document.createElement("DIV");
    e.classList.add("ui_dialog_error");
    e.textContent = msg;
    return e;
}

// a labeled input row. Returns {row, input}
function createField (label, type, value, autocomplete, attrs={}) {
    let row = document.createElement("DIV");
    row.classList.add("ui_dialog_field");
    let id = "ui_dialog_" + label.replace(/\W/g, "_");

    let le = document.createElement("LABEL");
    le.textContent = label;
    le.htmlFor = id;
    row.appendChild(le);

    let input = document.createElement("INPUT");
    input.id = id;
    input.type = type;
    input.classList.add("ui_field", "input", "ui_dialog_input");
    input.value = value;
    if (autocomplete) input.autocomplete = autocomplete;
    input.spellcheck = false;
    for (const [k,v] of Object.entries(attrs)) input.setAttribute(k, v);
    row.appendChild(input);

    return {row, input};
}

// dialogs that can't be dismissed with Escape
function preventCancel (dlg) {
    dlg.addEventListener("cancel", (event) => event.preventDefault());
}

function createTextInput (value) {
    let e = document.createElement("INPUT");
    e.type = "text";
    e.classList.add("ui_field", "input", "ui_dialog_input");
    e.value = value;
    return e;
}

// run `action` on the keyup of an Enter key that was pressed (keydown) within `elem`. Acting on keydown would close
// the dialog before the keypress, which would then go to the element that gets the focus back after the dialog is
// closed - usually the button that opened the dialog, i.e. Enter would immediately re-open it. Checking for a
// preceding keydown keeps the keyup of an Enter that opened the dialog from closing it right away
function onEnterKey (elem, action) {
    let isEnterDown = false;
    elem.addEventListener("keydown", (e) => {
        if (e.key == "Enter") { e.preventDefault(); isEnterDown = true; }
    });
    elem.addEventListener("keyup", (e) => {
        if (e.key == "Enter" && isEnterDown) { isEnterDown = false; e.preventDefault(); action(e); }
    });
}

// `noClose` buttons don't close the dialog when clicked (the caller has to add a click handler)
function createButton (label, result, noClose=false) {
    let e = document.createElement("INPUT");
    if (noClose) e._noClose = true;
    e.type = "button";
    e.tabIndex = 0; // make button tab-traversable (not default on Safari)
    e.classList.add("ui_button");
    e.value = label;
    e.dataset.result = result;
    return e;
}

// a labeled checkbox row. Returns {row, input}
function createCheckBox (label, isChecked) {
    let row = document.createElement("DIV");
    row.classList.add("ui_dialog_checkbox");
    let id = "ui_dialog_cb_" + label.replace(/\W/g, "_");

    let input = document.createElement("INPUT");
    input.type = "checkbox";
    input.id = id;
    input.checked = isChecked;
    row.appendChild(input);

    let le = document.createElement("LABEL");
    le.textContent = label;
    le.htmlFor = id;
    row.appendChild(le);

    return {row, input};
}
