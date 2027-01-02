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
import * as main from "./main.js";
import * as util from "./ui_util.js";
import { ExpandableTreeNode, HMValue } from "./ui_data.js";
import * as dialogs from "./ui_dialogs.js";


//--- module initialization
// (note that the moduleInitializers are executed on window.onload - after all modules and elements have been loaded and pre-initialized)
// NOTE - this does not hold in case of toplevel awaits - onload might get executed before toplevel awaits return

var loadFunctions = [];
var unloadFunctions = [];
var postLoadFunctions = [];  // called after all loadFunctions have been executed

window.addEventListener('load', e => { // note the load event is dispatched on window, not document
    loadFunctions.forEach(f => f());
    postLoadFunctions.forEach(f => f());
});

// 'pagehide' is the reliable page termination event ('visibilitychange' also fires when switching tabs, 'unload' is deprecated)
window.addEventListener('pagehide', e => {
    unloadFunctions.forEach(f => f());
    console.log("modules terminated.");
});

export function registerLoadFunction(func) {
    loadFunctions.push(func);
}

export function registerUnloadFunction(func) {
    unloadFunctions.push(func);
}

export function registerPostLoadFunction(func) {
    postLoadFunctions.push(func);
}

var themeChangeHandlers = [];

//--- user authorization (only relevant if the server uses authentication)
// servers with authentication embed the user of the document as `window.odinUser = {name, roles, services}`, i.e. the info is
// available synchronously during module initialization. If it is not set the server does not use authentication and
// everything is authorized. Note these checks are only for the UI (e.g. to disable widgets or hide functions) -
// authorization is always enforced by the server

var userInfo = window.odinUser || null;
var userChangeHandlers = [];

document.addEventListener("odin-user-changed", () => refreshUserInfo()); // dispatched by ws.js on server notification

/// is the user authorized for `role` (a role name) or any of the roles if `role` is an array of names. Without
/// argument this checks if there is an authenticated user. Always true if the server does not use authentication
export function isUserAuthorized (role=undefined) {
    if (!userInfo) return true; // no authentication
    if (role === undefined || role === null) return !!userInfo.name;
    let roles = Array.isArray(role) ? role : [role];
    return roles.some( r => userInfo.roles.includes(r));
}

/// is the user authorized for the protected service `mod` (the `MOD_PATH` of the JS module, i.e. the `mod_path` of the
/// associated SpaService). Use this to decide if icons and windows of a service should be created at all - the server
/// does not send data of protected services to unauthorized users. `user` defaults to the current user info (pass the
/// argument of user change handlers to re-evaluate after role changes). This does not require a server round trip
/// since the server embeds the roles of protected services in the document. Always true if the server does not use
/// authentication or the service is not protected
export function isServiceAuthorized (mod, user=userInfo) {
    if (!user) return !userInfo; // no authentication (true), or the session ended (false)
    let required = user.services ? user.services[mod] : undefined;
    if (!required) return true; // not a protected service
    if (!user.name) return false;
    return required.length == 0 || required.some( r => user.roles.includes(r)); // empty: any authenticated user
}

/// does the server use authentication
export function isAuthenticationEnabled() { return userInfo != null; }

/// name of the authenticated user (null if the server does not use authentication)
export function getUserName() { return userInfo ? userInfo.name : null; }

/// role names of the authenticated user (null if the server does not use authentication)
export function getUserRoles() { return userInfo ? [...userInfo.roles] : null; }

/// handler functions are called with the new user info `{name,roles,services}` (or null if the session ended)
export function registerUserChangeHandler (handler) {
    userChangeHandlers.push(handler);
}

/// update the user info from the server (`GET auth/user`) and notify user change handlers if it has changed
export async function refreshUserInfo() {
    if (!userInfo) return; // no authentication
    try {
        let response = await fetch("auth/user", {cache: "no-store"});
        let newInfo = response.ok ? await response.json() : (response.status == 401 ? {name: null, roles: []} : userInfo);
        if (JSON.stringify(newInfo.roles) != JSON.stringify(userInfo.roles) || newInfo.name != userInfo.name) {
            userInfo = {name: newInfo.name, roles: newInfo.roles || [], services: userInfo.services}; // services don't change
            userChangeHandlers.forEach( h => h(userInfo.name ? userInfo : null));
        }
    } catch (e) {
        console.log("failed to refresh user info: ", e);
    }
}

//--- fullScreen support

var isFullScreen = false;

export function enterFullScreen() {
    if (!isFullScreen) {
        isFullScreen = true;

        var e = document.documentElement;
        if (e.requestFullscreen) {
            e.requestFullscreen();
        } else if (e.webkitRequestFullscreen) { /* Safari */
            e.webkitRequestFullscreen();
        }
    }
}

export function exitFullScreen() {
    if (isFullScreen) {
        isFullScreen = false;
        if (document.exitFullscreen) {
            document.exitFullscreen();
        } else if (document.webkitExitFullscreen) { /* Safari */
            document.webkitExitFullscreen();
        }
    }
}

export function toggleFullScreen() {
    if (isFullScreen) exitFullScreen();
    else enterFullScreen();
}

//--- theme change support

var themeChangeHandlers = [];

export function registerThemeChangeHandler(handler) {
    if (handler instanceof Function) {
        themeChangeHandlers.push(handler);
    }
}

export function notifyThemeChangeHandlers() {
    themeChangeHandlers.forEach(h => h())
}

//--- MoveableCanvas

export function MoveableCanvas (extraCls, opts) {
    let e = createElement("CANVAS", "ui_moveable_canvas");
    extraCls.forEach( cls=> e.classList.add(cls));

    if (opts.draw) e._uiDraw = opts.draw;
    setStyle(e, opts);
    makeMoveableCanvasDraggable(e);

    document.body.appendChild(e);
    return e;
}

export function showMoveableCanvas (o) {
    let e = getMoveableCanvas(o);
    if (e)  {
        if (e._uiDraw) e._uiDraw(e);
        addClass(e, "show");
    }
}

export function hideMoveableCanvas (o) {
    let e = getMoveableCanvas(o);
    if (e)  removeClass(e, "show");
}

export function closeMoveableCanvas (o) {
    let e = getMoveableCanvas(o);
    if (e) {
        removeClass(e, "show");
        e.parentElement.removeChild(e);
    }
}

function makeMoveableCanvasDraggable(e) {
    var p1 = e.offsetLeft,
        p2 = e.offsetTop,
        p3 = p1,
        p4 = p2;

    e.addEventListener("mousedown", startDragCanvas);

    function startDragCanvas(mouseEvent) {
        e.style.cursor = "move";
        p3 = mouseEvent.clientX;
        p4 = mouseEvent.clientY;

        document.onmouseup = stopDragCanvas;
        document.onmousemove = dragCanvas;
    }

    function dragCanvas(mouseEvent) {
        mouseEvent.preventDefault();

        p1 = p3 - mouseEvent.clientX;
        p2 = p4 - mouseEvent.clientY;
        p3 = mouseEvent.clientX;
        p4 = mouseEvent.clientY;

        e._uiTop = e.offsetTop - p2;
        e._uiLeft = e.offsetLeft - p1;

        e.style.top = e._uiTop + "px";
        e.style.left = e._uiLeft + "px";
    }

    function stopDragCanvas() {
        e.style.cursor = "default";
        document.onmouseup = null;
        document.onmousemove = null;
    }
}

export function updateMoveableCanvas (o) {
    let e = getMoveableCanvas(o);
    if (e && e._uiDraw) {
        e._uiDraw(e);
    }
}

export function getMoveableCanvas (o) {
    let e = elementOf(o);
    if (e) {
        if (e.classList.contains("ui_moveable_canvas")) return e;
    }
    return null;
}

//--- windows

var topWindowZ = rootVarInt('--window-z');
var spotlightZ = rootVarInt('--spotlight-z');
var windows = [];

document.addEventListener('keydown', (event) => {
    if (event.altKey) {
        switch (event.code) {
            case "KeyE": closeWindow(topWindow()); break;
            case "KeyX": closeWindow(topWindow()); break;
            case "KeyL": moveWindowLeft(topWindow()); break;
            case "KeyR": moveWindowRight(topWindow()); break;
            case "KeyB": moveWindowBottom(topWindow()); break;
            case "KeyC": centerWindow(topWindow()); break;
            case "KeyT": moveWindowTop(topWindow()); break;
            case "KeyN": cycleTopWindow(false); break;
            case "KeyP": cycleTopWindow(true); break;
            case "KeyU": clearTopWindowSelections(); break;
        }
    }
});

export function topWindow() {
    return (windows.length > 0) ? windows[windows.length - 1] : null;
}

export function Window (title, eid, icon) {
    return function (...children) {
        let e = createElement("DIV", "ui_window");

        e.setAttribute("data-title", title);
        if (eid) e.setAttribute("id", eid);
        if (icon) e.setAttribute("data-icon", icon);

        for (const c of children) e.appendChild(c);

        initializeWindow(e); // we have to do this ourselves here
        return e;
    }
}

// this is only called for server-created elements that are already in the DOM
function initializeWindows() {
    for (const e of getDocumentElementsByClassName("ui_window")) initializeWindow(e);
}

export function initializeWindow(e) {
    console.log("initializing window: ", e.id);

    if (e.children.length == 0 || !e.children[0].classList.contains("ui_titlebar")) {
        createWindowComponents(e, e.dataset.title, true, e.dataset.icon); // document windows are always permanent
    }
    setWindowEventHandlers(e);

    if (e.dataset.onclose) w.closeAction = new Function(e.dataset.onclose);

    for (let c of getChildren(e)) initializeRecursive(c);
    addWindow(e);

    return e;
}

// we use a map ui_class -> initializeFunc so that we can extend ui components without a single bottleneck function (and outside ui.js)
var uiClassInitializers = new Map();

export function registerUiClassInitializer(uiClass, f) {
    uiClassInitializers.set(uiClass, f);
}

// initialize ui components of (and within) an element that is added to an already initialized window
export function initializeElement(e) {
    initializeRecursive(e);
}

// note this only guarantees that elements added *after* the currently processed one get initialized
let level = 0;
function initializeRecursive(e) {
    level++;
    if (!e._uiInitialized) {
        e._uiInitialized = true;

        let uiCls = getUiClass(e);
        if (uiCls) {
            let initializer = uiClassInitializers.get(uiCls);
            if (initializer) {
                initializer(e);
            }
        }

        for (const c of e.children) initializeRecursive(c);
    }
    level--;
}

export function createWindow(title, isPermanent, closeAction, icon) {
    let w = createElement("DIV", "ui_window");
    createWindowComponents(w, title, isPermanent, icon);
    setWindowEventHandlers(w);

    if (closeAction) w.closeAction = closeAction;

    return w;
}

export function addWindow(w) {
    document.body.appendChild(w);
}

// this also moves already added child elements
function createWindowComponents(e, title, isPermanent, icon) {
    let tb = createElement("DIV", "ui_titlebar", title);

    if (icon) {
        let img = createElement("IMG", "ui_titlebar_icon");
        img.src = icon;
        tb.appendChild(img);
    }

    let cb = createElement("BUTTON", "ui_close_button", "⛌");
    cb.onclick = async (event) => {
        let w = event.target.closest('.ui_window');
        if (w) {
            // optional async veto (e.g. to confirm discarding unsaved changes), set by window owners as `w.closeCheck`
            if (w.closeCheck && !(await w.closeCheck())) return;
            if (isPermanent) closeWindow(w);
            else removeWindow(w);
        }
    };
    cb.setAttribute("tabindex", "-1");
    tb.appendChild(cb);

    // titlebar shortcuts
    tb.addEventListener("mouseup", (event) => {
        if (event.altKey) {
            moveWindowLeft(e);
        }
    });

    let wndContent = createElement("DIV", "ui_window_content");
    moveChildElements(e, wndContent);

    e.appendChild(tb);
    e.appendChild(wndContent);
}

export function getWindowContent (o) {
    let w = getWindow(o);
    if (w) {
        return nthChildOf(w,1);
    }
}

function setWindowEventHandlers(e) {
    makeWindowDraggable(e);

    e.addEventListener("mousedown", (event) => raiseWindowToTop(e));
}

function makeWindowDraggable(e) {
    var p1 = e.offsetLeft,
        p2 = e.offsetTop,
        p3 = p1,
        p4 = p2;

    let titlebar = e.getElementsByClassName("ui_titlebar")[0];
    titlebar.onmousedown = startDragWindow;

    function startDragWindow(mouseEvent) {
        raiseWindowToTop(e);
        p3 = mouseEvent.clientX;
        p4 = mouseEvent.clientY;
        document.onmouseup = stopDragWindow;
        document.onmousemove = dragWindow;
    }

    function dragWindow(mouseEvent) {
        mouseEvent.preventDefault();

        p1 = p3 - mouseEvent.clientX;
        p2 = p4 - mouseEvent.clientY;
        p3 = mouseEvent.clientX;
        p4 = mouseEvent.clientY;

        e.style.top = (e.offsetTop - p2) + "px";
        e.style.left = (e.offsetLeft - p1) + "px";
    }

    function stopDragWindow() {
        document.onmouseup = null;
        document.onmousemove = null;
    }
}

// we have two categories of windows that each maintain their own z-index hierarchy: spotlight and normal
// make sure spotlights always stay on top of normal
function updateWindowZorder() {
    let z = topWindowZ;
    let zSpot = spotlightZ;

    for (let i = windows.length - 1; i >= 0; i--) {
        let w = windows[i];
        if (!containsClass(w, "spotlight")){
            w.style.zIndex = z;
            z--;
        } else {
            w.style.zIndex = zSpot;
            zSpot--;
        }
    }
}

function addWindowOnTop(w) {
    windows.push(w);
    updateWindowZorder();
}

export function raiseWindowToTop(o) {
    let w = getWindow(o);
    if (w) {
        var idx = windows.indexOf(w);
        let iTop = windows.length - 1;

        if (idx >= 0 && idx < iTop) {
            for (let i = idx; i < iTop; i++) {
                windows[i] = windows[i + 1];
            }
            windows[iTop] = w;
            updateWindowZorder();
        }
    }
}

export function isTopWindow(w) {
    return (windows.length > 0) && Object.is(windows[windows.length-1], w);
}

function cycleTopWindow(isBackwards) {
    let n = windows.length;
    if (n > 1) {
        if (isBackwards) {
            let w = windows[0];
            for (let i = 0; i < n - 1; i++) {
                windows[i] = windows[i + 1];
            }
            windows[n - 1] = w;

        } else {
            let w = windows[n - 1];
            for (let i = n - 1; i > 0; i--) {
                windows[i] = windows[i - 1];
            }
            windows[0] = w;
        }

        updateWindowZorder();
    }
}

function removeWindowFromStack(w) {
    var idx = windows.indexOf(w);
    if (idx >= 0) {
        windows.splice(idx, 1);
        updateWindowZorder();
        w.style.zIndex = -1;
    }
}

function clearTopWindowSelections() {
    let w = topWindow();
    if (w) {
        clearSelectionsRecursive(w);
    }
}

function clearSelectionsRecursive(e) {
    let uiCls = getUiClass(e);
    if (uiCls && uiCls == "ui_list") {
        clearSelectedListItem(e);
    } else {
        for (const c of e.children) clearSelectionsRecursive(c);
    }
}

export function setWindowSpotlight(o,isSpotlight) {
    let w = getWindow(o);
    if (w) {
        if (isSpotlight) {
            addClass(w, "spotlight");
            addClass(w.firstChild, "spotlight"); // the titlebar
        }
        else {
            removeClass( w, "spotlight");
            removeClass(w.firstChild, "spotlight"); // the titlebar
        }
    }
}

export function showWindow(o) {
    let e = getWindow(o);
    if (e) {
        addClass(e, "show");
        addWindowOnTop(e);
    }
}

export function closeWindow(o) {
    let e = getWindow(o);
    if (e) {
        removeClass(e, "show");
        removeWindowFromStack(e);
        if (e.closeAction) e.closeAction();
    }
}

export function removeWindow(o) {
    let e = getWindow(o);
    if (e) {
        removeClass(e, "show");
        removeWindowFromStack(e);
        e.parentElement.removeChild(e);
        if (e.closeAction) e.closeAction();
    }
}

export function toggleWindow(event, o) {
    let e = elementOf(o);
    if (e) {
        if (!containsClass(e, "show")) {
            if (window.getComputedStyle(e).left == 'auto') { // no placement specified in CSS
                let r = event.target.getBoundingClientRect();
                setWindowLocation(e, r.left, r.bottom);
            }
            showWindow(e);
        } else {
            closeWindow(e);
        }
    }
}
main.exportFuncToMain(toggleWindow);

export function setWindowLocation(o, x, y) {
    let e = getWindow(o);
    if (e) {
        // top right should always be visible so that we can move/hide
        let w = e.offsetWidth;
        let h = e.offsetHeight;
        let sw = window.innerWidth;
        let sh = window.innerHeight;

        if ((x + w) > sw) x = sw - w;
        if ((y + h) > sh) y = sh - h;
        if (y < 0) y = 0;

        e.style.left = x + "px";
        e.style.top = y + "px";
    }
}

// change the title text of a window (without affecting titlebar icon and close button)
export function setWindowTitle(o, title) {
    let e = getWindow(o);
    if (e) {
        let tb = firstChildWithClass(e, "ui_titlebar");
        if (tb && tb.firstChild && tb.firstChild.nodeType === Node.TEXT_NODE) {
            tb.firstChild.nodeValue = title;
        }
    }
}

export function getWindowRect(o) {
    let e = getWindow(o);
    if (e) {
        // top right should always be visible so that we can move/hide
        return e.getBoundingClientRect();
    } else {
        return null;
    }
}

const WINDOW_MOVE_OPTS = {
    duration: 500,
    fill: 'forwards',
    easing: 'cubic-bezier(0.25, 0.8, 0.25, 1)'
};

export function centerWindow(o) {
    let e = getWindow(o);
    if (e) {
        let rect = getWindowRect(e);
        let width = window.innerWidth;
        let height = window.innerHeight;

        // make sure we always show top right so that we can close the window
        let x = Math.min( (width - rect.width) / 2, (width - rect.width));
        let y = Math.max((height - rect.height) / 2, 0);

        let animation = e.animate([
            { transform: 'translate(0,0)' },
            { transform: 'translate(' + (x - rect.x) + 'px,' + (y - rect.y) + 'px)' }
        ], WINDOW_MOVE_OPTS);
        safelyApplyStylesPostAnimation(animation, e, { left: x + 'px', top: y + 'px' });
    }
}

export function moveWindowLeft(o) {
    let e = getWindow(o);
    if (e) {
        let rect = getWindowRect(e);

        let animation = e.animate([
            { transform: 'translate(0,0)' },
            { transform: 'translate(' + -rect.x + 'px, 0px)' }
        ], WINDOW_MOVE_OPTS);
        safelyApplyStylesPostAnimation(animation, e, { left: '0px' });
    }
}

export function moveWindowRight(o) {
    let e = getWindow(o);
    if (e) {
        let rect = getWindowRect(e);
        let width = window.innerWidth;
        let newX = width - rect.width;
        let dx = newX - rect.x;

        let animation = e.animate([
            { transform: 'translate(0,0)' },
            { transform: 'translate(' + dx + 'px, 0px)' }
        ], WINDOW_MOVE_OPTS);
        safelyApplyStylesPostAnimation(animation, e, { left: newX + 'px' });
    }
}

export function moveWindowBottom(o) {
    let e = getWindow(o);
    if (e) {
        let rect = getWindowRect(e);
        let height = window.innerHeight;
        let newY = height - rect.height;
        let dy = newY - rect.y;

        let animation = e.animate([
            { transform: 'translate(0,0)' },
            { transform: 'translate(0px,' + dy + 'px)' }
        ], WINDOW_MOVE_OPTS);
        safelyApplyStylesPostAnimation(animation, e, { top: newY + 'px' });
    }
}

export function moveWindowTop(o) {
    let e = getWindow(o);
    if (e) {
        let rect = getWindowRect(e);

        let animation = e.animate([
            { transform: 'translate(0,0)' },
            { transform: 'translate(0px,' + -rect.y + 'px)' }
        ], WINDOW_MOVE_OPTS);
        safelyApplyStylesPostAnimation(animation, e, { top: '0px' });
    }
}

export function placeWindow (o, x, y) {
    let e = elementOf(o);
    if (e) {
        let w = e.offsetWidth;
        let h = e.offsetHeight;

        let wWindow = window.innerWidth;
        let hWindow = window.innerHeight;

        if (typeof x !== 'undefined') {
            if (x + w > wWindow) { x = wWindow - w; }
        } else {
            x = (wWindow - w) / 2;
        }

        if (typeof y !== 'undefined') {
            if (y + h > hWindow) { y = hWindow - h; }
        } else {
            y = (hWindow - h) / 2;
        }
        setWindowLocation(e, x, y);
    }
}

export function setWindowSize(o, w, h) {
    let e = getWindow(o);
    if (e) {
        // if dimensions are given as numbers we assume pixel
        if (util.isNumber(w)) w = w.toString() + "px";
        if (util.isNumber(h)) h = h.toString() + "px";

        e.style.width = w;
        e.style.height = h;
    }
}

export function setWindowResizable(o, isResizable) {
    let e = getWindow(o);
    if (e) {
        if (isResizable) {
            addClass(e, "resizable");
        } else {
            removeClass(e, "resizable");
        }
    }
}

export function resetWindowSize (o) {
    let e = getWindow(o);
    if (e) {
        o.style.width = "";
        o.style.height = "";

        let content = firstChildWithClass(o, "ui_window_content");
        content.style.width = "";
        content.style.height = "";
    }
}

export function addWindowContent(o, ce) {
    let e = getWindow(o);
    if (e) {
        let wc = firstChildWithClass(e, "ui_window_content");
        if (wc) {
            wc.appendChild(ce);
        }
    }
}

export function getWindow(o) {
    let e = elementOf(o);
    if (e) {
        return nearestElementWithClass(e, "ui_window");
    } else {
        return undefined;
    }
}

//--- tabbed containers

export function TabbedContainer (eid,width) {
    return function (...children) {
        let e = createElement("DIV", "ui_tab_container_wrapper");
        if (eid) e.setAttribute("id", eid);
        if (width) e.style.minWidth = width;

        for (const c of children) e.appendChild(c);

        return e;
    }
}

// the optional selectTab(event,tabContainer) callback is called when the user clicks on this tab and it was not already showing.
// The label of the selected tab is available as tabContainer.dataset.label
export function Tab (label,show,eid,selectTab=null) {
    return function (...children) {
        let e = createElement("DIV", "ui_tab_container");
        e.setAttribute("data-label", label);
        if (show) e.classList.add("show");
        if (eid) e.setAttribute("id", eid);
        if (selectTab instanceof Function) e._uiSelectTab = selectTab;

        for (const c of children) e.appendChild(c);

        return e;
    }
}

function initializeTabbedContainer (e) {
    if (!e._uiIsInitialized) {
        let thdr = undefined;
        let showTab = undefined;
        let showTc = undefined;
        let fit = e.classList.contains("fit");

        for (let tc of e.children) { // those are the tab_containers
            let show = tc.classList.contains("show");
            if (fit) tc.classList.add("fit");

            let tab = createElement("DIV","ui_tab");
            tab._uiContainer = tc;
            tab.innerText = tc.dataset.label;
            tc._uiTab = tab;
            tab.addEventListener("click", clickTab);

            if (show) { // last one wins
                if (showTab) showTab.classList.remove("show");
                if (showTc) showTc.classList.remove("show");
                showTab = tab;
                showTc = tc;
                tab.classList.add("show");
                e._uiShowing = tc;
            }

            if (!thdr) thdr = createElement("DIV", "ui_tab_header");
            thdr.appendChild(tab);
        }

        if (thdr) e.insertBefore(thdr, e.firstChild);
        e._uiIsInitialized = true;
    }

    return e;
}
registerUiClassInitializer("ui_tab_container_wrapper", initializeTabbedContainer);


function clickTab(event) {
    let tab = event.target;
    let tc = tab._uiContainer;
    if (tc) {
        let tcw = tc.parentElement;
        if (tcw._uiShowing !== tc) {
            let prevTc = tcw._uiShowing;
            if (prevTc) { // there might not have been a showing tab
                prevTc.classList.remove("show");
                prevTc._uiTab.classList.remove("show");
            }

            tc.classList.add("show");
            tc._uiTab.classList.add("show");
            tcw._uiShowing = tc;

            if (tc._uiSelectTab) tc._uiSelectTab(event, tc);
        }
    }
}

export function getShowingTabName (o) {
    let e = getTabbedContainer(o);
    if (e) {
        if (e._uiShowing) {
            return e._uiShowing.getAttribute("data-label");
        }
    }
    return null;
}

export function getTabbedContainer(o) {
    let e = elementOf(o);
    if (e) {
        return nearestElementWithClass(e, "ui_tab_container_wrapper");
    } else {
        return undefined;
    }
}

//--- containers

function genContainer (containerCls, align, eid, title, isBordered, children, width=undefined) {
    let e = createElement("DIV", "ui_container");

    e.classList.add(containerCls);
    if (title) e.classList.add("titled");
    if (isBordered) e.classList.add("bordered");
    if (align) e.style.alignItems = align;

    if (eid) e.setAttribute("id", eid);
    if (title) e.setAttribute("data-title", title);

    if (width) e.style.width = width;

    for (const c of children) e.appendChild(c);

    return e;
}

export function RowContainer (align=null, eid=null, title=null, isBordered=false, width=undefined) {
    return function (...children) {
        return genContainer( "row", align, eid, title, isBordered, children, width);
    };
}

export function ColumnContainer (align=null, eid=null, title=null, isBordered=false) {
    return function (...children) {
        return genContainer( "column", align, eid, title, isBordered, children);
    };
}

function initializeContainer (e) {
    let pe = e.parentElement;
    if (e.dataset.title && !containsClass(pe, "ui_container_wrapper")) {
        let title = e.dataset.title;
        let cwe = createElement("DIV","ui_container_wrapper");
        let te = createElement("DIV", "ui_container_title");
        //te.setHTML(title); // not yet supported by Firefox
        te.innerHTML = title;
        cwe.appendChild(te);
        pe.replaceChild(cwe,e);
        cwe.appendChild(e);
    }
}
registerUiClassInitializer("ui_container", initializeContainer);

//--- panels

export function Panel (title, isExpanded=false, eid=null, cb) {
    return function (...children) {
        let e = createElement("DIV", "ui_panel");

        e.classList.add(isExpanded ? "expanded" : "collapsed");

        e.setAttribute("data-title", title);
        if (eid) e.setAttribute("id", eid);

        e._uiPanelCb = cb; // store optional CheckBoxes to initialize

        e.addEventListener("transitionend", expandComplete);

        for (const c of children) e.appendChild(c);

        return e;
    }
}

function initializePanel (e) {
    let isExpanded = e.classList.contains("expanded");

    let prev = e.previousElementSibling;
    if (!prev || !prev.classList.contains("ui_panel_header")) {
        let panelTitle = e.dataset.title;
        let panelHeader = createElement("DIV", "ui_panel_header", panelTitle);
        panelHeader.classList.add( isExpanded ? "expanded" : "collapsed");
        panelHeader.addEventListener("click", togglePanelExpansion);
        if (e.id) panelHeader.id = e.id + "-header";

        if (e._uiPanelCb) {
            let cb = e._uiPanelCb;
            positionRight(cb, 0);
            initializeCheckBox(cb);
            panelHeader.appendChild(cb);
        }

        e.parentElement.insertBefore(panelHeader, e);
    }

    if (!isExpanded) e.style.maxHeight = 0; // make sure setting content does not show
}
registerUiClassInitializer("ui_panel", initializePanel);


function expandComplete(event) {
    let panel = event.target;
    if (panel.classList.contains("expanded")) {
        panel.style.maxHeight = ''; // make sure setting content does show
    }
}

// a programmatic way to expand/collapse panels
export function expandPanel (o, cond) {
    let e = getPanel(o);
    if (e) {
        let panelHeader = e.previousElementSibling;
        if (panelHeader) {
            if (cond != panelHeader.classList.contains("expanded")) {
                togglePanelExpansion( { target: panelHeader });
            }
        }
    }
}

export function togglePanelExpansion(event) {
    const panelHeader = nearestElementWithClass( event.target, "ui_panel_header");
    const panel = panelHeader.nextElementSibling;

    if (panelHeader.classList.contains("expanded")) { // collapse
        swapClass(panelHeader, "expanded", "collapsed");
        swapClass(panel, "expanded", "collapsed");

        panel.style.maxHeight = panel.scrollHeight + "px"; // set the transition start value
        setTimeout(() => { panel.style.maxHeight = 0; }, 50 ) // set the end value (but not in this cycle)

    } else { // expand
        swapClass(panelHeader, "collapsed", "expanded");
        swapClass(panel, "collapsed", "expanded");

        panel.style.visibility = "hidden"; // make sure we reflow but don't show
        panel.style.maxHeight = ''; // make sure we honor current content
        let scrollHeight = panel.scrollHeight;

        panel.style.maxHeight = 0; // set transition start value
        panel.style.visibility = "visible";
        setTimeout(() => { panel.style.maxHeight = scrollHeight + "px"; }, 50); // set transition end (will be reset by end event)
    }
}

export function getPanel(o) {
    let e = elementOf(o);
    if (e) {
        if (e.classList.contains("ui_panel")) {
            return e;
        } else {
            return nearestElementWithClass( e, "ui_panel");
        }
    }
    return undefined;
}

//--- icon functions

const iconBox = getIconBox();

export function Icon (src, action, tip=null, eid=null) {
    let e = createElement( "DIV", "ui_icon");

    e.setAttribute("data-src", src);
    if (eid) e.setAttribute("id", eid);
    if (tip) createTooltip(e, tip);

    if (action instanceof Function) e.addEventListener("click", action); else e.onclick = action;

    initializeIcon(e);
    return e;
}

function initializeIcon (e) {
    if (e.children.length == 0) {
        // if icon is not positioned add it to the iconBox
        if (!iconBox) iconBox = getIconBox();
        let parent = e.parentElement;
        if (parent) parent.removeChild(e);
        iconBox.appendChild(e);

        let src = e.dataset.src;

        let svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
        e.appendChild(svg);
        svg.setAttribute("viewBox", "0 0 32 32");

        let use = document.createElementNS('http://www.w3.org/2000/svg', 'use');
        use.classList.add("ui_icon_svg");
        use.setAttribute("href", src + "#layer1");
        svg.appendChild(use);
    }
}

function initializeIcons() {
    for (const icon of getDocumentElementsByClassName("ui_icon")) initializeIcon(icon);
}

export function setIconOn(event) {
    event.target.classList.add("on");
}

export function setIconOff(event) {
    event.target.classList.remove("on");
}

export function toggleIcon(event) {
    toggleClass(event.target, "on");
}

function getIconBox() {
    let iconBox = document.getElementById("icon_box");
    if (!iconBox) {
        iconBox = createElement("div", "icon_box");
        iconBox.id = "icon_box";
        document.body.appendChild(iconBox);
    }

    let top = getRootVar("--icon-box-top");
    if (!iconBox.style.top && top) iconBox.style.top = top;

    let right = getRootVar("--icon-box-right");
    if (!iconBox.style.right && right) iconBox.style.right = right;

    let bottom = getRootVar("--icon-box-bottom");
    if (!iconBox.style.bottom && bottom) iconBox.style.bottom = bottom;

    let left = getRootVar("--icon-box-left");
    if (!iconBox.style.left && left) iconBox.style.left = left;

    return iconBox;
}

//--- input element functions

export function Button (value, action, minWidth=null, eid=null) {
    let e = createElement("INPUT", "ui_button");
    if (eid) e.setAttribute("id", eid);

    e.type = "button";
    e.tabIndex = 0; // make button tab-traversable (not default on Safari)
    e.value = value;

    if (minWidth) setWidthStyle(e,minWidth);

    if (action instanceof Function) {
        e.addEventListener("click", action);
    } else {
        e.onclick = action;
    }

    return e;
}

export function setInputDisabled(o, isDisabled) {
    let e = elementOf(o);
    if (e) {
        if (e.tagName == "INPUT") { // buttons
            e.disabled = isDisabled;
        }
    }
}

export function setButtonDisabled(o, isDisabled) {
    setInputDisabled(o, isDisabled);
}

export function setButtonActive(o, isActive) {
    let e = getButton(o);
    if (e) {
        if (isActive) {
            addClass(e, "active");
        } else {
            removeClass(e, "active");
        }
    }
}

export function setButtonValue(o, newValue) {
    let e = getButton(o);
    if (e) {
        e.value = newValue;
    }
}

export function getButton (o) {
    let e = elementOf(o);
    if (e) {
        let eCls = e.classList;
        if (eCls.contains("ui_button")) return e;
    }
    return undefined;
}

// for inline rendered buttons (e.g. in Lists)
export function createInlineButton(label, action, width) {
    let e = createElement("DIV", "ui_inline_btn");
    e.addEventListener("click", (e) => action());
    e.innerText = label;
    if (width) e.style.width = width;
    return e;
}

//--- passive text (no user input, only programmatic)

// static label that is not associated with another element
export function Label (text, eid=null, minWidth=0, maxWidth=0) {
    let e = createElement("DIV", "ui_label");
    if (eid) e.setAttribute("id", eid);
    e.innerText = text;

    setWidthStyle(e, minWidth, maxWidth);
    setLineHeight(e, true); // labels should always have height

    return e;
}

function setLineHeight(e, forceHeight=false) {
    if (e.innerText || forceHeight) {
        let h = getRootVar("--field-height");
        e.style.height = h;
        e.style.lineHeight = h;
    } else {
        e.style.height = 0;
        e.style.lineHeight = 0;
    }
}

// non-interactive variable text element that can be set progrmmatically and has zero height if empty
export function VarText (text=null, eid=null, minWidth=0, maxWidth=0, opts={}) {
    let e = createElement("DIV", "ui_text");

    if (eid) e.setAttribute("id", eid);
    setWidthStyle(e, minWidth, maxWidth);

    if (opts.isPermanent) e.classList.add("permanent");
    if (opts.isFixed) e.classList.add("fixed");
    if (opts.alignRight) e.classList.add("align_right");

    if (text) e.innerText = text;
    setLineHeight(e, false); // VarText only has height if it has content

    return e;
}

export function getVarText(o) {
    let e = elementOf(o);
    if (e && e.classList.contains("ui_text")) {
        return e;
    }
    throw "not a text";
}

export function setVarText(o, text) {
    let e = getVarText(o);
    if (e) {
        e.innerText = text;

        if (!containsClass(e, "permanent")) {
            setLineHeight(e);
        }
    }
}

export function clearVarText(o) {
    setVarText(o, null);
}

//--- text area


//--- fields

function genField (inputType, extraCls, label, eid, opts) {
    let e = createElement("DIV", "ui_field");
    extraCls.forEach( cls=> e.classList.add(cls));

    if (label && label.length > 0) {
        e.setAttribute("data-label", label);
        if (opts && opts.labelWidth) e.setAttribute("data-labelwidth", opts.labelWidth);
    }

    e.setAttribute("data-type", inputType);
    if (eid) e.setAttribute("data-id", eid);

    if (opts && opts.placeHolder) e.setAttribute('data-placeholder', opts.placeHolder);
    if (opts && opts.noAutocomplete) e.setAttribute("data-autocomplete", "off");

    if (opts && opts.changeAction) {
        let action = opts.changeAction;
        if (action instanceof Function) e.addEventListener("change", action); else e.onchange= action;
    }

    return e;
}

export function noChangeAction(event){}


/** width is in CSS units (rem etc), opts = {isFixed: false, alignRight: false, isDisabled: false, placeHolder: null, changeAction: null} */
export function TextInput (label, eid, width, opts = {}) {
    let extraCls = !opts.isDisabled ? ["input"] : [];
    if (opts.isFixed) extraCls.push("fixed");
    if (opts.alignRight) extraCls.push("align_right");
    let e = genField("text", extraCls, label, eid, opts);

    if (width) e.setAttribute("data-width", width);
    if (!label || label.length == 0) e.style.width = width;

    return e;
}

//--- path inputs

// canonical relative paths of server side directories and filename stems consist of 1..maxDepth '/' separated components
// that only contain ASCII alphanumeric chars, '_' and '-' (server side check is odin_common::fs::is_canonical_rel_path).
// This excludes whitespace, '.' (no "..", hidden files and only file extensions have a '.' - see the data file name
// pattern convention), '\' and absolute paths

// input normalization that does not interfere with typing: whitespace runs become '_' and '\' becomes '/'
export function normalizePathInput (s) {
    return (s || "").replace( /\s+/g, "_").replace( /\\/g, "/");
}

// check (normalized) input `s` for a canonical path with max `maxDepth` components. Leading, trailing and repeated '/'
// are removed. Returns `{path}` or `{error}`
export function checkCanonicalPath (s, maxDepth=1) {
    let comps = normalizePathInput( s).split("/").filter( c => c.length > 0);
    if (comps.length == 0) return { error: "empty" };
    if (comps.length > maxDepth) return { error: (maxDepth == 1) ? "no '/' allowed" : `max ${maxDepth} levels` };
    for (const c of comps) {
        let m = c.match( /[^A-Za-z0-9_-]/);
        if (m) return { error: `invalid char '${m[0]}' (only A-Z a-z 0-9 _ -)` };
    }
    return { path: comps.join("/") };
}

/** a TextInput for canonical relative paths (`opts.maxDepth` levels, default 1 for filename stems). Input is
 * normalized while typing (see normalizePathInput) and fields with invalid content get the "invalid" class. `opts` are
 * TextInput opts plus `inputAction(path,error)` which is called after each input with the canonical path (or null) and
 * the error message (or null). Use `getPathInputValue(o)` to get the canonical path */
export function PathInput (label, eid, width, opts = {}) {
    let e = TextInput( label, eid, width, Object.assign( { isFixed: true, noAutocomplete: true }, opts));
    e._uiMaxDepth = opts.maxDepth || 1;
    e.classList.add("ui_path_input");

    e.addEventListener( "input", (event) => {
        let input = event.target;
        let v = input.value;
        let nv = normalizePathInput( v);
        if (nv !== v) {
            let caret = normalizePathInput( v.substring( 0, input.selectionStart || 0)).length;
            input.value = nv;
            input.setSelectionRange( caret, caret);
        }
        let res = updatePathInput( e);
        if (opts.inputAction) opts.inputAction( res.path || null, res.error || null);
    });
    return e;
}

function pathInputElement (o) {
    let e = elementOf(o);
    if (e && e.tagName == "INPUT") e = e.parentElement;
    return (e && e.classList.contains("ui_path_input")) ? e : null;
}

function updatePathInput (e) {
    let input = getField(e);
    let res = (input.value.length > 0) ? checkCanonicalPath( input.value, e._uiMaxDepth) : { error: "empty" };
    input.classList.toggle( "invalid", input.value.length > 0 && !!res.error); // don't flag empty fields
    return res;
}

// the canonical path of a PathInput or null if it is empty or invalid
export function getPathInputValue (o) {
    let e = pathInputElement(o);
    return e ? (checkCanonicalPath( getField(e).value, e._uiMaxDepth).path || null) : null;
}

// the error of a PathInput value or null if it is valid
export function getPathInputError (o) {
    let e = pathInputElement(o);
    return e ? (checkCanonicalPath( getField(e).value, e._uiMaxDepth).error || null) : null;
}

export function setPathInputValue (o, s) {
    let e = pathInputElement(o);
    if (e) {
        getField(e).value = normalizePathInput( s);
        updatePathInput( e);
    }
}

export function setPathInputMaxDepth (o, maxDepth) {
    let e = pathInputElement(o);
    if (e) {
        e._uiMaxDepth = maxDepth;
        updatePathInput( e);
    }
}

export function DateTimeInput(label, eid, width, opts = {}) {
    let extraCls = !opts.isDisabled ? ["input"] : [];
    if (opts.isFixed) extraCls.push("fixed");
    let e = genField("datetime-local", extraCls, label, eid, opts);

    if (width) e.setAttribute("data-width", width);
    if (!label || label.length == 0) e.style.width = width;

    return e;
}

export function TimeInput(label, eid, width, opts = {}) {
    let extraCls = !opts.isDisabled ? ["input"] : [];
    if (opts.isFixed) extraCls.push("fixed");
    let e = genField("time", extraCls, label, eid, opts);

    if (width) e.setAttribute("data-width", width);
    if (!label || label.length == 0) e.style.width = width;

    return e;
}

export function TextField(label, eid, isInput, opts = {}) {
    let extraCls = isInput ? ["input"] : [];
    return genField("text", extraCls, label, eid, opts);
}

export function NumField(label, eid, isInput, width, opts = {}) {
    let extraCls = isInput ? ["fixed", "input", "align_right"] : ["fixed", "align_right"];
    let e = genField("text", extraCls, label, eid, opts);
    if (width) e.setAttribute("data-width", width);
    return e;
}

export function ColorField(label, eid, isInput, width, opts = {}){
    let extraCls = isInput ? ["input"] : [];
    let e = genField("color", extraCls, label, eid, opts);
    if (width) e.setAttribute("data-width", width);
    return e;
}
//////////////////


function initializeField (e) {
    if (e.tagName == "DIV" && e.children.length == 0) {
        let id = e.dataset.id;
        let labelText = e.dataset.label;
        let inputType = e.dataset.type ? e.dataset.type : "text";
        let autocomplete = e.dataset.autocomplete;

        //let dataWidth = inheritableData(e, 'width');
        //let labelWidth = inheritableData(e, 'labelWidth');
        let dataWidth = e.dataset.width;
        let labelWidth = e.dataset.labelwidth; // attribute names are lowercased, i.e. "data-labelWidth" -> dataset.labelwidth

        if (id) {
            if (labelText) {
                let label = createElement("DIV", "ui_field_label", labelText);
                if (labelWidth) label.style.width = labelWidth;
                e.appendChild(label);
            }

            let field = createElement("INPUT", e.classList);
            field.id = id;
            field.type = inputType;
            field.autocomplete = autocomplete;

            if (hasBorderedParent(e)) {
                field.style.border = 'none';
                e.style.margin = '0';
            }
            if (dataWidth) field.style.width = dataWidth;
            e.appendChild(field);

            if (e.classList.contains("input")) {
                if (inputType == "text") {
                    field.setAttribute("placeholder", e.dataset.placeholder);
                    field.addEventListener("keypress", checkKeyEvent);
                } else if (inputType == "datetime-local" || inputType == "date" || inputType == "time") {
                    // nothing - the calendar icon would disappear if set readonly
                } else {
                    field.readOnly = true;
                }
            }
        }
    }
}
registerUiClassInitializer("ui_field", initializeField);

function checkKeyEvent(event) {
    if (event.key == "Enter") {
        document.activeElement.blur();
    }
}

export function isFieldDisabled(o) {
    let e = getField(o);
    if (e) {
        return e.childNodes[1].disabled;
    }
}

export function setFieldDisabled(o, isDisabled) {
    let e = getField(o);
    if (e) {
        e.childNodes[1].disabled = isDisabled;
    }
}

export function setField(o, newContent) {
    let e = getField(o);
    if (e) {
        //console.log("## ", newContent, new Error().stack);
        e.value = newContent ? newContent : "";
    }
}

export function clearField(o) {
    let e = getField(o);
    if (e) {
        e.value = "";
    }
}

export function getFieldValue(o) {
    let e = getField(o);
    if (e) {
        return e.value;
    }
    return undefined;
}

export function getNonEmptyFieldValue(o) {
    let e = getField(o);
    return (e && e.value && e.value.length > 0) ? e.value : null;
}

export function getFloatNumFieldValue(o) {
    let e = getField(o);
    if (e && e.value && e.value.length > 0) {
        return Number.parseFloat(e.value);
    } else {
        return Number.NaN;
    }
}

export function getIntNumFieldValue(o) {
    let e = getField(o);
    if (e && e.value && e.value.length > 0) {
        return Number.parseInt(e.value);
    } else {
        return Number.NaN;
    }
}

export function focusField (o) {
    let e = getField(o);
    if (e) e.focus();
}

export function selectFieldRange(o, i0, i1) {
    let e = getField(o);
    if (e) {
        e.setSelectionRange(i0, i1);
    }
}

export function triggerFieldChange(o) {
    let e = getField(o);
    if (e) {
        let event = new Event('change', { bubbles: true });
        e.dispatchEvent(event);
    }
}

export function getField(o) {
    let e = elementOf(o);
    if (e && e.classList.contains("ui_field")) {
        if (e.tagName == "INPUT") return e;
        else if (e.tagName == "DIV") return e.lastElementChild;
    }
    throw "not a field";
}

/// this can be used for both text input and textarea elements to trigger 'input' event processing
/// (those are not sent when setting values programmatically)
export function triggerInputEvent(o) {
    let e = elementOf(o);
    if (e) {
        let event = new Event('input', {
            bubbles: true,
            cancelable: true
        });

        e.dispatchEvent(event);
    }
}

//--- HMEntry

export function HMEntry(label, eid, opts = null) {
    let e = createElement("DIV", "ui_hm_entry");
    if (label) e.setAttribute("data-label", label);
    if (eid) e.setAttribute("id", eid);

    if (opts && opts.isTime) {
        e._isTime = opts.isTime; // restrict hours to 0..23
    }

    return e;
}

function initializeHMEntry(e) {
    if (e.tagName == "DIV" && e.children.length == 0) {
        let id = e.dataset.id;
        let labelText = e.dataset.label;

        if (labelText) {
            let label = createElement("DIV", "ui_field_label", labelText);
            e.appendChild(label);
        }

        let wrapper = createElement("DIV", "ui_dtg_wrapper");

        let eHour = createElement("INPUT", "ui_dtg_field ui_dtg_2 input");
        setDtgFieldAttrs(eHour, "HH", 2, (e._isTime ? 23 : 99));
        eHour.value = '00';
        wrapper.appendChild(eHour);
        e._uiHour = eHour;

        wrapper.append(':');
        let eMin = createElement("INPUT", "ui_dtg_field ui_dtg_2 input");
        setDtgFieldAttrs(eMin, "MM", 2, 59);
        eMin.value = '00';
        wrapper.appendChild(eMin);
        e._uiMinute = eMin;

        let dialBtn = createElement("DIV", "ui_dtg_btn");
        dialBtn.append("↕︎");
        wrapper.appendChild(dialBtn);
        dialBtn.addEventListener("wheel", (event) => {
            handleWheelEvent(e, event);
        });
        dialBtn.addEventListener("click", (event) => {
            eHour.value = '00';
            eMin.value = '00';
        });

        e.appendChild(wrapper);
    }
}
registerUiClassInitializer("ui_hm_entry", initializeHMEntry);

function handleWheelEvent(e, event) {
    let h = parseInt(e._uiHour.value, 10);
    let m = parseInt(e._uiMinute.value, 10);

    if (event.deltaY < 0) {
        if (m == 59) {
            if (!e._isTime || h < 24) {
                m = 0;
                h += 1;
            }
        } else {
            m += 1;
        }
    } else {
        if (m == 0 && h > 0) {
            m = 59;
            h -= 1;
        } else {
            if (m > 0) {
                m -= 1;
            }
        }
    }

    e._uiHour.value = leadZero(h);
    e._uiMinute.value = leadZero(m);
}

export function getHMEntry(o) {
    let e = elementOf(o);
    if (e && e.classList.contains("ui_hm_entry")) {
        return e;
    }
    throw "not a HM entry";
}

export function getHMValue(o) {
    let e = getHMEntry(o);
    if (e) {
        return new HMValue(e._uiHour.value, e._uiMinute.value);
    }
}

export function setHMValue(o, newHM) {
    let e = getHMEntry(o);
    if (e) {
        if (Object.hasOwn("hours") && Object.hasOwn("minutes")) {
            let h = e._isTime ? Math.min(23, Math.abs(newHM.hours)) : Math.min(99, Math.abs(newHM.hours));
            let m = Math.min(59, Math.abs(newHM.minutes));
            e._uiHour.value = leadZero(h);
            e._uiMinute.value = leadZero(m);
        }
    }
}


//--- DTGEntry

export function DTGEntry(label, eid, opts = {}) {
    let e = createElement("DIV", "ui_dtg_entry");
    if (label) e.setAttribute("data-label", label);
    if (opts.labelWidth) e.setAttribute("data-labelwidth", opts.labelWidth);
    if (eid) e.setAttribute("id", eid);

    return e;
}

function initializeDTGEntry(e) {
    if (e.tagName == "DIV" && e.children.length == 0) {
        let id = e.dataset.id;
        let labelText = e.dataset.label;
        let labelWidth = e.dataset.labelwidth;

        if (labelText) {
            let label = createElement("DIV", "ui_field_label", labelText);
            if (labelWidth) label.style.width = labelWidth;
            e.appendChild(label);
        }

        let wrapper = createElement("DIV", "ui_dtg_wrapper");

        let dateBtn = createElement("DIV", "ui_dtg_btn");
        dateBtn.append("▤");
        wrapper.appendChild(dateBtn);
        dateBtn.addEventListener("click", (e) => {
            // TODO - needs a hidden date input
        });

        let eYear = createElement("INPUT", "ui_dtg_field ui_dtg_4 input");
        setDtgFieldAttrs(eYear, "yyyy", 4);
        wrapper.appendChild(eYear);
        e._uiYear = eYear;

        wrapper.append('–');
        let eMon = createElement("INPUT", "ui_dtg_field ui_dtg_2 input");
        setDtgFieldAttrs(eMon, "mm", 2, 12);
        wrapper.appendChild(eMon);
        e._uiMonth = eMon;

        wrapper.append('–');
        let eDay = createElement("INPUT", "ui_dtg_field ui_dtg_2 input");
        setDtgFieldAttrs(eDay, "dd", 2, 31);
        wrapper.appendChild(eDay);
        e._uiDay = eDay;

        let timeBtn = createElement("DIV", "ui_dtg_btn");
        timeBtn.append("T");
        wrapper.appendChild(timeBtn);
        timeBtn.addEventListener("click", (e) => {
            // TODO - needs a hidden time input
        });

        let eHour = createElement("INPUT", "ui_dtg_field ui_dtg_2 input");
        setDtgFieldAttrs(eHour, "HH", 2, 23);
        wrapper.appendChild(eHour);
        e._uiHour = eHour;

        wrapper.append(':');
        let eMin = createElement("INPUT", "ui_dtg_field ui_dtg_2 input");
        setDtgFieldAttrs(eMin, "MM", 2, 59);
        wrapper.appendChild(eMin);
        e._uiMinute = eMin;

        let nowBtn = createElement("DIV", "ui_dtg_btn");
        nowBtn.append("⦿");
        wrapper.appendChild(nowBtn);
        nowBtn.addEventListener("click", (e) => {
            let now = new Date();
            eYear.value = now.getFullYear();
            eMon.value = leadZero(now.getMonth() + 1);
            eDay.value = leadZero(now.getDate());
            eHour.value = leadZero(now.getHours());
            eMin.value = leadZero(now.getMinutes());
        });

        e.appendChild(wrapper);
    }
}
registerUiClassInitializer("ui_dtg_entry", initializeDTGEntry);

function setDtgFieldAttrs(e, placeholder, length, max=null) {
    e.setAttribute("placeholder", placeholder);
    e.setAttribute("maxlength", length);
    e.setAttribute("inputmode", "numeric");
    e.setAttribute("pattern", "[0-9]*");
    //e.setAttribute("type", "number");
    //e.setAttribute("min", min);
    //e.setAttribute("max", max);

    if (max) {
        e.addEventListener( 'change', (event) => {
            let val = event.target.value;
            if (val > max) {
                e.value = null;
                beep();
            } else if (val < 10) {
                e.value = leadZero(val);
            }
        });
        e.addEventListener('keydown', (event) => {
            switch (event.code) {
                case 'ArrowUp': {
                    let v = parseInt(e.value) + 1;
                    e.value = leadZero( v <= max ? v : 0);
                    break;
                }
                case 'ArrowDown': {
                    let v = parseInt(e.value) - 1;
                    e.value = leadZero( v < 0 ? max : v);
                    break;
                }
            }
        })
    }
}

export function getDTGEntry(o) {
    let e = elementOf(o);
    if (e && e.classList.contains("ui_dtg_entry")) {
        return e;
    }
    throw "not a DTG entry";
}

export function getDTGEntryDate(o) {
    let e = getDTGEntry(o);
    if (e) {
        let year = e._uiYear.value;
        let month = e._uiMonth.value;
        let day = e._uiDay.value;
        let hour = e._uiHour.value;
        let minute = e._uiMinute.value;

        if (year == "" || month == "" || day == "" || hour == "" || minute == "") return null;
        if (month > 12 || day > 31 || hour > 24 || minute > 60) {
            dialogs.alert("invalid DTG Entry input");
            return null;
        }

        return new Date(year, month-1, day, hour, minute);
    }
    return null;
}

export function getDTGEntryEpochMillis(o) {
    let dtg = getDTGEntryDate(o);
    return dtg ? dtg.getTime() : 0;
}

export function setDTGEntryEpochMillis(o, t) {
    setDTGEntryDate(o, t);
}

export function setDTGEntryDate(o, d) {
    let e = getDTGEntry(o);
    if (e) {
        if (typeof d === "number") d = new Date(d);

        if (d instanceof Date) {
            e._uiYear.value = d.getFullYear();
            e._uiMonth.value = leadZero(d.getMonth() + 1);
            e._uiDay.value = leadZero(d.getDate());
            e._uiHour.value = leadZero(d.getHours());
            e._uiMinute.value = leadZero(d.getMinutes());
        }
    }
}

export function clearDTGEntry(o) {
    let e = getDTGEntry(o);
    if (e) {
        e._uiYear.value = "";
        e._uiMonth.value = "";
        e._uiDay.value = "";
        e._uiHour.value = "";
        e._uiMinute.value = "";
    }
}

function leadZero(n) {
    return (n < 10) ? '0' + n : n;
}

//--- Location input

export function LocationEntry(label, eid, pickHandler, opts = {}) {
    let e = createElement("DIV", "ui_loc_entry");
    if (label) e.setAttribute("data-label", label);
    if (opts.labelWidth) e.setAttribute("data-labelwidth", opts.labelWidth);
    if (eid) e.setAttribute("id", eid);

    if (pickHandler) e._uiPick = pickHandler;

    return e;
}

function initializeLocationEntry(e) {
    if (e.tagName == "DIV" && e.children.length == 0) {
        function pasteHandler(event) {
            event.preventDefault();
            let s = event.clipboardData.getData('text/plain');
            let a = s.split(/[, ]+/);

            if (a.length == 1) {
                let n = Number.parseFloat(a[0]);
                if (!isNaN(n)) {
                    let limit = Object.is(event.target, eLon) ? 180.0 : 90.0;
                    if (Math.abs(n) > limit) {
                        beep();
                    } else {
                        event.target.value = n;
                    }
                } else { beep(); }
            } else if (a.length == 2) {
                let n1 = Number.parseFloat(a[0]);
                let n2 = Number.parseFloat(a[1]);
                if (isNaN(n1) || isNaN(n2)) { beep(); return; }

                if (Math.abs(n1) > 180.0) { beep(); return;}
                if (Math.abs(n2) > 90.0) { beep(); return; }

                e._uiLon.value = n1;
                e._uiLat.value = n2;
            }
        }

        let labelText = e.dataset.label;
        let labelWidth = e.dataset.labelwidth;
        if (labelText) {
            let label = createElement("DIV", "ui_field_label", labelText);
            if (labelWidth) label.style.width = labelWidth;
            e.appendChild(label);
        }

        let wrapper = createElement("DIV", "ui_loc_wrapper");

        let eLon = createElement("INPUT", "ui_loc_field ui_loc_lon_field input");
        setLocFieldAttrs(eLon, "-180..180", 10, -180, 180);
        wrapper.appendChild(eLon);
        eLon.addEventListener("paste", pasteHandler);
        e._uiLon = eLon;
        wrapper.append("°λ");

        let eLat = createElement("INPUT", "ui_loc_field ui_loc_lat_field input");
        setLocFieldAttrs(eLat, "-90..90", 9, -90, 90);
        wrapper.appendChild(eLat);
        eLat.addEventListener("paste", pasteHandler);
        e._uiLat = eLat;
        wrapper.append("°φ");

        let pickBtn = createElement("DIV", "ui_loc_btn");
        pickBtn.append("⨁");
        wrapper.appendChild(pickBtn);
        pickBtn.addEventListener("click", (event) => {
            if (e._uiPick) e._uiPick(event);
        });

        e.appendChild(wrapper);
    }
}
registerUiClassInitializer("ui_loc_entry", initializeLocationEntry);

function setLocFieldAttrs(e, placeholder, length, min, max) {
    e.setAttribute("placeholder", placeholder);
    e.setAttribute("maxlength", length);
    e.setAttribute("inputmode", "numeric");
    e.setAttribute("pattern", "-?[0-9]\.?[0-9]*");
    //e.setAttribute("type", "number");
    //e.setAttribute("min", min);
    //e.setAttribute("max", max);

    e.onchange = (event) => {
        let val = event.target.value;
        if (val > max || val < min) {
            event.target.value = null;
            beep();
        }
    };
}

export function getLocationEntry(o) {
    let e = elementOf(o);
    if (e && e.classList.contains("ui_loc_entry")) {
        return e;
    }
    throw "not a location entry";
}

export function setLocation(o, loc) {
    let e = getLocationEntry(o);
    if (e) {
        if (loc) {
            if (Math.abs(loc.lon) > 180.0 || Math.abs(loc.lat) > 90.0) return;
            e._uiLon.value = loc.lon;
            e._uiLat.value = loc.lat;
        } else {
            e._uiLon.value = "";
            e._uiLat.value = "";
        }
    }
}

export function clearLocation(o) {
let e = getLocationEntry(o);
    if (e) {
        e._uiLon.value = null;
        e._uiLat.value = null;
    }
}

export function getLocation(o) {
    let e = getLocationEntry(o);
    if (e) {
        let lon = Number.parseFloat(e._uiLon.value);
        let lat = Number.parseFloat(e._uiLat.value);
        if (isNaN(lon) || isNaN(lat)) return null;

        return { lon, lat };
    } else return null;
}

//--- TextArea

// TODO - this should also support labels, like TextInput (which would also require a wrqpping DIV plus init)
export function TextArea (eid, width, height, opts) {
    let e = createElement("TEXTAREA", "ui_textarea");
    if (eid) e.id = eid;
    if (opts.isDisabled) {
        e.classList.add("readonly");
        e.disabled = true;
    }
    if (opts.isVResizable) e.classList.add("vresize");
    if (opts.isFixed) e.classList.add("fixed");

    if (opts.changeAction) {
        e.addEventListener("change", opts.changeAction);
    }

    e.style.minWidth = width;
    e.style.minHeight = height;

    if (opts.readonly) e.setAttribute("readonly", true);

    return e;
}

export function setTextContent(o,newContent) {
    let e = getText(o);
    if (e) {
        //e.setHTML(newContent); // use the sanitizer to avoid XSS (allow static html such as links) - not yet supported by Firefox
        e.innerHTML = newContent;
    }
}

export function clearTextContent(o) {
    setTextContent(o,null);
}

export function getText(o) {
    let e = elementOf(o);
    if (e && e.classList.contains("ui_text")) {
        return e;
    }
    throw "not a text";
}

export function getTextArea(o) {
    let e = elementOf(o);
    if (e && e.classList.contains("ui_textarea")) {
        return e;
    }
    return undefined;
}

export function setTextAreaContent(o,text) {
    let v = getTextArea(o);
    if (v) {
        v.value = text;
    }
}

export function clearTextAreaContent(o){
    let v = getTextArea(o);
    if (v) {
        v.value = null;
    }
}

export function getTextAreaContent(o) {
    let v = getTextArea(o);
    if (v) {
        return v.value;
    }
}

// this is a more general version for anything that has a 'value' property
export function setValue(o, text) {
    let e = elementOf(o);
    if ('value' in e) {
        e.value = text;
    }
}

//--- time & date widgets

var timer = undefined;
const timerClients = [];

const MILLIS_IN_DAY = 86400000;

export function Clock (label, eid, tz) {
    let e = createElement("DIV", "ui_clock");
    if (label) e.setAttribute("data-label", label);
    if (eid) e.setAttribute("data-id", eid);
    if (tz) e.setAttribute("data-tz", tz);
    return e;
}

export function Timer (label, eid) {
    let e = createElement("DIV", "ui_timer");
    if (label) e.setAttribute("data-label", label);
    if (eid) e.setAttribute("data-id", eid);
    return e;
}

document.addEventListener("visibilitychange", function() {
    if (document.visibilityState === 'visible') {
        if (timerClients.length > 0) startTime();
    } else {
        stopTime();
    }
});

function addTimerClient(e) {
    timerClients.push(e);
}

export function startTime() {
    if (!timer) {
        let t = Date.now();
        for (let e of timerClients) {
            e._uiUpdateTime(t);
        }

        timer = setInterval(timeTick, 1000);
    }
}

function timeTick() {
    if (timerClients.length == 0) {
        clearInterval(timer);
        timer = undefined;
    } else {
        let t = Date.now();
        for (let client of timerClients) {
            client._uiUpdateTime(t);
        }
    }
}

export function stopTime() {
    if (timer) {
        clearInterval(timer);
        timer = undefined;
    }
}

function initializeTimer(e) {
    if (e.tagName == "DIV" && e.children.length == 0) {
        let id = e.dataset.id;
        let labelText = e.dataset.label;

        if (labelText) {
            let label = createElement("DIV", "ui_field_label", labelText);
            e.appendChild(label);
        }

        let tc = createElement("DIV", "ui_timer_value");
        tc.id = id;
        tc.innerText = "0:00:00";
        e.appendChild(tc);

        tc._uiT0 = 0; // elapsed
        tc._uiTimeScale = 1;
        tc._uiUpdateTime = (t) => { updateTimer(tc, t); };
        addTimerClient(tc);
    }
}
registerUiClassInitializer("ui_timer", initializeTimer);

function updateTimer(e, t) {
    if (e._uiT0 == 0) e._uiT0 = t;

    if (isShowing(e)) {
        let dt = Math.round((t - e._uiT0) * e._uiTimeScale);
        let s = Math.floor(dt / 1000) % 60;
        let m = Math.floor(dt / 60000) % 60;
        let h = Math.floor(dt / 3600000);

        let elapsed = h.toString();
        elapsed += ':';
        if (m < 10) elapsed += '0';
        elapsed += m;
        elapsed += ':';
        if (s < 10) elapsed += '0';
        elapsed += s;

        e.innerText = elapsed;
    }
}

export function getTimer(o) {
    let e = elementOf(o);
    if (e && e.tagName == "DIV") {
        if (e.classList.contains("ui_timer_value")) return e;
        else if (e.classList.contains("ui_timer")) return firstChildWithClass("ui_timer_value");
    }
    throw "not a timer";
}

export function resetTimer(o, timeScale) {
    let e = getTimer(o);
    if (e) {
        e._uiT0 = 0;
        if (timeScale) e._uiTimeScale = timeScale;
    }
}

function initializeClock(e) {
    if (e.tagName == "DIV" && e.children.length == 0) {
        let id = e.dataset.id;
        let labelText = e.dataset.label;

        if (labelText) {
            let label = createElement("DIV", "ui_field_label", labelText);
            e.appendChild(label);
        }

        let tc = createElement("DIV", "ui_clock_wrapper");
        tc.id = id;

        let dateField = createElement("DIV", "ui_clock_date");
        let timeField = createElement("DIV", "ui_clock_time");

        tc.appendChild(dateField);
        tc.appendChild(timeField);

        e.appendChild(tc);

        var tz = e.dataset.tz;
        if (!tz) tz = 'UTC';
        else if (tz == "local") tz = Intl.DateTimeFormat().resolvedOptions().timeZone;

        let dateOpts = {
            timeZone: tz,
            weekday: 'short',
            year: 'numeric',
            month: 'numeric',
            day: 'numeric'
        };
        tc._uiDateFmt = new Intl.DateTimeFormat('en-US', dateOpts);

        let timeOpts = {
            timeZone: tz,
            hour: 'numeric',
            minute: 'numeric',
            second: 'numeric',
            hourCycle: 'h23',
            timeZoneName: 'short'
        };
        tc._uiTimeFmt = new Intl.DateTimeFormat('en-US', timeOpts);

        tc._uiW0 = 0; // ref wall clock
        tc._uiS0 = 0; // ref sim clock
        tc._uiSday = 0; // last sim clock day displayed
        tc._uiStopped = false;
        tc._uiTimeScale = 1;
        tc._isSet = false;

        tc._uiUpdateTime = (t) => { updateClock(tc, t); };
        addTimerClient(tc);
    }
}
registerUiClassInitializer( "ui_clock", initializeClock);


function updateClock(e, t) {
    if (e._uiS0 == 0) { // first time initialization w/o previous uiSetClock
        e._uiS0 = t;
        e._uiSday = t / MILLIS_IN_DAY;
        e._uiW0 = t;

        let date = new Date(t);
        let doy = util.dayOfYear(date);
        e._uiDate = date;
        e.children[0].innerText = e._uiDateFmt.format(date).replaceAll("/","-") + " : " + doy;
        e.children[1].innerText = e._uiTimeFmt.format(date);

    } else {
        if (e._uiW0 == 0) { // first time init with previous uiSetClock
            e._uiW0 = t;
        }

        let s = e._uiS0 + (t - e._uiW0) * e._uiTimeScale;
        let date = new Date(s);
        e._uiDate = date;

        // this means we are lagging behind 1 sec with visible update but save a constant stream of
        // allocations if the clock window is not showing
        if (isShowing(e)) {
            let day = s / MILLIS_IN_DAY;
            if (day != e._uiSday) {
                let doy = util.dayOfYear(date);
                e.children[0].innerText = e._uiDateFmt.format(date).replaceAll("/","-") + " : " + doy;
                e._uiLastDay = day;
            }
            e.children[1].innerText = e._uiTimeFmt.format(date);
        }
    }
}

export function getClockDate(o) {
    let e = getClock(o);
    if (e) {
        updateClock(e, Date.now()); // make sure _uiDate is updated
        return e._uiDate;
    }
    return undefined;
}

export function getClockEpochMillis(o) {
    let e = getClock(o);
    if (e && e._uiDate) {
        updateClock(e, Date.now()); // make sure _uiDate is updated
        return e._uiDate.getTime();
    }
    return 0;
}

export function isClockSet(o) {
    let e = getClock(o);
    return (e && e._isSet);
}

export function setClock(o, dateSpec, timeScale, notifyClockMonitors=false) {
    let e = getClock(o);
    if (e) {
        if (typeof dateSpec === "number" && !isNaN(dateSpec) &&dateSpec > 0) {
            let date = new Date(dateSpec);
            if (date) {
                if (date.valueOf() == dateSpec) {
                    e._isSet = true;
                    e._uiDate = date;
                    e._uiS0 = date.valueOf();
                    e._uiSday = e._uiS0 / MILLIS_IN_DAY;

                    e.children[0].innerText = e._uiDateFmt.format(date);
                    e.children[1].innerText = e._uiTimeFmt.format(date);

                    if (timeScale){
                        if (typeof timeScale === "number" && timeScale > 0) {
                            e._uiTimeScale = timeScale;
                        } else {
                            console.log("warning: ignore invalid setClock timeScale ", timeScale);
                            e._uiTimeScale = 1;
                        }
                    }
                    if (notifyClockMonitors) clockMonitors.forEach( func=> func(e));
                } else {
                    console.log("warning: ignore setClock with invalid date/time spec ", dateSpec);
                }
            }
        } else {
            console.log("warning: ignore setClock with invalid date/time spec ", dateSpec);
        }
    }
}

export function getClock(o) {
    let e = elementOf(o);
    if (e && e.tagName == "DIV") {
        if (e.classList.contains("ui_clock_wrapper")) return e;
        else if (e.classList.contains("ui_clock")) return firstChildWithClass(e, "ui_clock_wrapper");
    }
    throw "not a clock field";
}

const clockMonitors = [];

export function registerClockMonitor(func) {
    clockMonitors.push(func);
}

export function releaseClockMonitor(func) {
    let i = clockMonitors.findIndex( (f)=> Object.is(f, func));
    if (i >= 0) {
        clockMonitors.splice(i, 1);
    }
}

//--- slider widgets

const sliderResizeObserver = new ResizeObserver(entries => {
    for (let re of entries) { // this is a ui_slider_track
        let e = re.target;
        let trackRect = e.getBoundingClientRect();
        let rangeRect = e._uiRange.getBoundingClientRect();

        e._uiRangeWidth = rangeRect.width;
        e._uiScale = (e._uiMaxValue - e._uiMinValue) / rangeRect.width;
        e._uiRangeOffX = (trackRect.width - rangeRect.width) / 2; // left offset of range in track

        positionLimits(e, trackRect, rangeRect);
        positionThumb(e);
    }
});

export function initSlider(name, elementId, changeAction, min, max, step, fmt, value) {
    let attrs = { min, max, step, fmt, value };
    return Slider(name, elementId, changeAction, attrs);
}

export function Slider (label, eid, changeAction, initAttrs=undefined, trackWidth=undefined) {
    let e = createElement( "DIV", "ui_slider");

    if (eid) e.setAttribute("data-id", eid);
    if (label) e.setAttribute("data-label", label);
    if (trackWidth) e.setAttribute("data-width", trackWidth);
    if (changeAction instanceof Function) {
        e.addEventListener("change", changeAction);
    } else {
        e.onchange = changeAction;
    }

    e._uiInitAttrs = initAttrs; // if set this overrides HTML attributes

    return e;
}

function initializeSlider (e) {
    if (e.children.length == 0) {
        let id = e.dataset.id;
        let labelText = e.dataset.label;

        // default init - likely to be set by subsequent uiSetSliderRange/Value calls
        let minValue = e._uiInitAttrs?.min ?? parseIntOr(e.dataset.min, 0);
        let maxValue = e._uiInitAttrs?.max ?? parseIntOr(e.dataset.max, 100);
        let step = e._uiInitAttrs?.step ?? parseNumber(e.dataset.step);
        let value = e._uiInitAttrs?.value ?? parseIntOr(e.dataset.value, minValue);
        let fmt = e._uiInitAttrs?.fmt ?? null;

        let trackWidth = e.dataset.width;

        if (maxValue > minValue) {
            if (labelText) {
                let label = createElement("DIV", "ui_field_label", labelText);
                e.appendChild(label);
            }

            let track = createElement("DIV", "ui_slider_track");
            track.id = id;
            track._uiMinValue = minValue;
            track._uiMaxValue = maxValue;
            track._uiStep = step;
            track._uiNumFormatter = fmt;
            track.addEventListener("click", clickTrack);

            let range = createElement("DIV", "ui_slider_range");
            track._uiRange = range;
            track.appendChild(range);

            let left = createElement("DIV", "ui_slider_limit", minValue);
            left.addEventListener("click", clickMin);
            track._uiLeftLimit = left;
            track.appendChild(left);

            let thumb = createElement("DIV", "ui_slider_thumb", "▲");
            track._uiThumb = thumb;
            thumb.addEventListener("mousedown", startDrag);
            track.appendChild(thumb);

            let num = createElement("DIV", "ui_slider_num");
            num.addEventListener("click", clickNum);
            track._uiNum = num;
            track.appendChild(num);

            let right = createElement("DIV", "ui_slider_limit", maxValue);
            right.addEventListener("click", clickMax);
            track._uiRightLimit = right;
            track.appendChild(right);

            if (trackWidth) {
                track.style.width = trackWidth;
            }

            setSliderValue( track, value);

            e.appendChild(track);
            sliderResizeObserver.observe(track);
        } else {
            console.log("illegal range for slider " + id);
        }
    }
}
registerUiClassInitializer("ui_slider", initializeSlider);

// slider callbacks

function startDrag(event) {
    let offX = event.offsetX; // cursor offset within thumb
    let track = event.target.parentElement;
    let lastValue = track._uiValue;
    let trackRect = track.getBoundingClientRect();

    track.style.cursor = "ew-resize";
    track.addEventListener("mousemove", drag);
    document.addEventListener("mouseup", stopDrag);
    consumeEvent(event);

    function drag(event) {
        let e = event.currentTarget; // ui_slider_track

        let x = event.clientX - offX - trackRect.x;
        if (x < 0) x = 0;
        else if (x > e._uiRangeWidth) x = e._uiRangeWidth;

        let v = e._uiMinValue + (x * e._uiScale);
        let vv = computeSliderValue(e, v);
        if (vv != lastValue) {
            lastValue = vv;
            setSliderValue(e, vv);
        }
        consumeEvent(event);
    }

    function stopDrag(event) {
        track.style.cursor = "default";
        track.removeEventListener("mousemove", drag);
        document.removeEventListener("mouseup", stopDrag);
        consumeEvent(event);
    }
}

function clickTrack(event) {
    let e = event.target;
    if (e.classList.contains("ui_slider_track")) { // ignore drags causing clicks with the wrong target
        let x = event.offsetX - e._uiRangeOffX;
        let v = e._uiMinValue + (x * e._uiScale);
        let vv = computeSliderValue(e, v);
        setSliderValue(e, vv);
        consumeEvent(event);
    }
}

function clickMin(event) {
    let e = event.target.parentElement;
    setSliderValue(e, e._uiMinValue);
    consumeEvent(event);
}

function clickMax(event) {
    let e = event.target.parentElement;
    setSliderValue(e, e._uiMaxValue);
    consumeEvent(event);
}

function clickNum(event) {
    let e = event.target;
    let track = e.parentElement;
    let x = event.offsetX + e.getBoundingClientRect().x - track.getBoundingClientRect().x - track._uiRangeOffX;
    let v = track._uiMinValue + (x * track._uiScale);
    let vv = computeSliderValue(track, v);
    setSliderValue(track, vv);
    consumeEvent(event);
}

//

function positionLimits(e, tr, rr) {
    let trackRect = tr ? tr : e.getBoundingClientRect();
    let rangeRect = rr ? rr : e._uiRange.getBoundingClientRect();
    let top = (rangeRect.height + 2) + "px";

    if (e._uiLeftLimit) {
        let style = e._uiLeftLimit.style;
        style.top = top;
        style.left = "4px";
    }

    if (e._uiRightLimit) {
        let rightRect = e._uiRightLimit.getBoundingClientRect();
        let style = e._uiRightLimit.style;
        style.top = top;
        style.left = (trackRect.width - rightRect.width - 4) + "px";
    }
}

function positionThumb(e) { // e is ui_slider_track
    let dx = ((e._uiValue - e._uiMinValue) / e._uiScale);
    e._uiThumb.style.left = dx + "px"; // relative pos

    if (e._uiNum && !isNaN(e._uiValue)) {
        if (e._uiValue > (e._uiMaxValue + e._uiMinValue) / 2) { // place left of thumb
            let w = e._uiNum.getBoundingClientRect().width;
            e._uiNum.style.left = (dx - w) + "px";
        } else {
            e._uiNum.style.left = (dx + e._uiThumb.offsetWidth) + "px";
        }
    }
}

function computeSliderValue(e, v) {
    let minValue = e._uiMinValue;
    let maxValue = e._uiMaxValue;

    if (v <= minValue) return minValue;
    if (v >= maxValue) return maxValue;

    let inc = e._uiStep;
    if (inc) {
        let vv = Math.min( minValue + Math.round( (v-minValue) / inc) * inc, maxValue);
        // avoid floating point artifacts such as 0.30000000000000004 for fractional steps
        return parseFloat( vv.toFixed( Math.max( numDecimals(inc), numDecimals(minValue))));
    } else {
        return v;
    }
}

function numDecimals(v) {
    let s = v.toString();
    if (s.includes('e')) return 10; // exponential notation - we don't use such small steps
    let i = s.indexOf('.');
    return (i < 0) ? 0 : s.length - i - 1;
}

export function setSliderRange(o, min, max, step, numFormatter) {
    let e = getSlider(o);
    if (e) {
        e._uiMinValue = min;
        e._uiMaxValue = max;
        if (step) e._uiStep = step;

        if (numFormatter) e._uiNumFormatter = numFormatter;
        if (e._uiLeftLimit) e._uiLeftLimit.innerText = formattedNum(min, e._uiNumFormatter);
        if (e._uiRightLimit) e._uiRightLimit.innerText = formattedNum(max, e._uiNumFormatter);

        if (hasDimensions(e)) {
            if (e._uiRangeWidth) e._uiScale = (max - min) / e._uiRangeWidth; // otherwise this is only updated on resize
            positionLimits(e);
            positionThumb(e);
        }
    }
}

export function setSliderValue(o, v) {
    let e = getSlider(o);
    if (e) {
        let newValue = computeSliderValue(e, v);
        if (newValue != e._uiValue) {
            e._uiValue = newValue;
            if (hasDimensions(e)) positionThumb(e);
            if (e._uiNum) e._uiNum.innerText = formattedNum(newValue, e._uiNumFormatter);

            let slider = e.parentElement;
            if (slider) slider.dispatchEvent(new Event('change'));
        }
    }
}

export function getSliderValue(o) {
    let e = getSlider(o);
    if (e) {
        return e._uiValue;
    }
}

export function getSlider(o) {
    let e = elementOf(o);
    if (e && e.tagName == "DIV") {
        if (e.classList.contains("ui_slider_track")) return e;
        else if (e.classList.contains("ui_slider")) return firstChildWithClass(e, "ui_slider_track");
        else if (e.parentElement.classList.contains("ui_slider_track")) return e.parentElement;
    }
    throw "not a slider";
}

//--- choices

export function Choice (label, eid, changeAction=null, width=null, labelWidth=null) {
    let e = createElement("DIV", "ui_choice");

    if (label) e.setAttribute("data-label", label);
    if (eid) e.setAttribute("data-id", eid);
    if (width) e.setAttribute("data-width", width);
    if (labelWidth) {
        e.setAttribute("data-labelWidth", labelWidth);
    }

    if (changeAction) {
        if (changeAction instanceof Function) {
            e.addEventListener("change", changeAction);
        } else {
            e.onclick = changeAction; // expr.
        }
    }

    return e;
}

// for list item initialization
export function createChoice(changeAction, width, items, selIdx=0, opts = {}) {
    let e = createElement("DIV", "ui_choice");
    e.setAttribute("data-width", width);

    if (changeAction instanceof Function) {
        e.addEventListener("change", changeAction);
    } else {
        e.onclick = changeAction; // expr.
    }

    if (opts.numeric) e.setAttribute("data-num", true);
    if (opts.pad) e.setAttribute("data-pad", opts.pad);

    initializeChoice(e);

    let cve = e.firstElementChild;
    cve.style.border = "none"; // don't show a border around the value if we are in a list item line
    cve.style.background = "inherit";

    setChoiceItems(e, items, selIdx);

    return e;
}

function initializeChoice (e) {
    if (e.tagName == "DIV" && e.children.length == 0) {
        let id = e.dataset.id;
        let labelText = e.dataset.label;
        let labelWidth = e.dataset.labelwidth;

        if (labelText) {
            let label = createElement("DIV", "ui_field_label", labelText);
            if (labelWidth) label.style.width = labelWidth;
            e.appendChild(label);
        }

        let field = createElement("DIV", "ui_choice_value");
        if (e.dataset.width) field.style.width = e.dataset.width;
        field.id = id;
        field._uiSelIndex = -1;
        field._uiItems = [];

        if (e.dataset.num) field.classList.add("num");
        if (e.dataset.pad) field._uiPad = e.dataset.pad;

        e.appendChild(field);
    }
}
registerUiClassInitializer("ui_choice", initializeChoice);

export function isChoiceDisabled(o) {
    return isDisabled(getChoice(o));
}

export function setChoiceDisabled(o, isDisabled) {
    setDisabled(getChoice(o), isDisabled);
}

export function setChoiceItems(o, items, selIndex = -1) {
    let e = getChoice(o);
    if (e) {
        let prevChoices = firstChildWithClass(e.parentElement, "ui_popup_menu");
        if (prevChoices) e.parentElement.removeChild(prevChoices);
        e._uiItems = items;
        e._uiSelIndex = -1;

        if (items && items.length > 0){
            let choice = e.parentElement;
            e._uiSelIndex = Math.min(selIndex, items.length-1);

            var i = 0;
            let menu = createElement("DIV", "ui_popup_menu");
            for (let item of items) {
                if (util.isString(item) && item.startsWith("---")) {
                    let sep = createElement("HR");
                    menu.appendChild(sep);
                } else if (util.isHtmlElementWithType(item, "HR")) {
                    menu.appendChild(item);

                } else {
                    let itemLabel = getItemLabel(item);
                    let idx = i;
                    let mi = createElement("DIV", "ui_menuitem", itemLabel);
                    mi.addEventListener("mouseenter", () => { // keyboard navigation continues from here
                        if (!isKbdNav()) setMenuHighlight(menu, mi);
                    });
                    mi.addEventListener("click", (event) => {
                        event.preventDefault();

                        e.innerText = e._uiPad ? padItem( mi.innerText, e._uiPad, ' ') : mi.innerText;

                        if (e._uiSelIndex >= 0) { menu.children[e._uiSelIndex].classList.remove('checked'); }
                        e._uiSelIndex = idx;
                        mi.classList.add('checked');
                        choice.dispatchEvent(new Event('change'));
                    });
                    if (selIndex == i) {
                        mi.classList.add('checked');
                        e.innerText = e._uiPad ? padItem( mi.innerText, e._uiPad, ' ') : mi.innerText;
                    }
                    menu.appendChild(mi);
                }
                i += 1;
            }

            choice.appendChild(menu);
            e.addEventListener("click", (event) => {
                closeAllActivePopups();
                event.stopPropagation();
                popupMenu(event, menu);
                event.preventDefault();
            });
        }
    }
}



function padItem(item, paddedLength, padChar) {
    if (paddedLength == 0) {
        return items;
    } else if (paddedLength < 0) {
        return item.toString().padStart(-paddedLength, padChar);
    } else {
        return item.toString().padEnd(paddedLength, padChar);
    }
}

export function clearChoiceItems(o) {
    let e = getChoice(o);
    if (e && e._uiItems.length > 0) {
        e._uiItems = [];
        e._uiSelIndex = -1;
        e.innerText = null;

        e.parentElement.removeChild( e.nextSibling); // this removes the popup menu
    }
}

export function getChoiceItems(o) {
    let e = getChoice(o);
    if (e) {
        return e._uiItems;
    }
}

export function selectChoiceItemIndex(o, selIndex) {
    let e = getChoice(o);
    if (e) {
        let menu = firstChildWithClass(e.parentElement, "ui_popup_menu");
        if (selIndex >= 0 && selIndex < menu.childNodes.length) {
            let mi = nthChildOf(menu, selIndex);
            if (e._uiSelIndex >= 0) { menu.children[e._uiSelIndex].classList.remove('checked'); }
            e._uiSelIndex = selIndex;
            mi.classList.add('checked');
            //e.innerText = mi.innerText;
            e.innerText = getItemLabel(e._uiItems[selIndex]);
            e.parentElement.dispatchEvent(new Event("change"));
        }
    }
}

export function getSelectedChoiceItem(o) {
    let e = getChoice(o);
    if (e) {
        if (e._uiSelIndex >= 0) {
            return e._uiItems[e._uiSelIndex];
        }
    }
}

export function selectChoiceItem(o, item) {
    let e = getChoice(o);
    if (e) {
        let idx = e._uiItems.findIndex( it=> it == item);
        if (idx >= 0) selectChoiceItemIndex(o,idx);
    }
}

// the value currently shown in the text field
export function getSelectedChoiceValue(o) {
    let e = getChoice(o);
    if (e) {
        let choiceName =  e.innerText.trim();
        return e._uiItems.find( it=> choiceName === getItemLabel(it));
    }
}

export function getChoice(o) { // TODO - do we really want the ui_choice_value?
    let e = elementOf(o);
    if (e) {
        if (e.classList.contains("ui_choice_value")) return e;
        else if (e.classList.contains("ui_choice")) return firstChildWithClass(e, 'ui_choice_value');
    }
    throw "not a choice";
}

//--- checkboxes

export function CheckBox (label, action, eid=null, isSelected=false, width=null, height=null) {
    let e = createElement("DIV", "ui_checkbox");

    if (isSelected) addClass(e, "checked");

    if (label) e.setAttribute("data-label", label);
    if (eid) e.setAttribute("id", eid);
    if (action instanceof Function) {
        e.addEventListener("click", action);
    } else {
        e.onclick = action;
    }

    if (width) setWidthStyle(e, width, width);
    if (height) setHeightStyle(e, height, height);

    return e;
}

function initializeCheckBox(e) {
    let labelText = e.dataset.label;
    if (labelText && hasNoChildElements(e)) {
        addCheckBoxComponents(e, labelText);
        e.setAttribute("tabindex", "0");
    }
}
registerUiClassInitializer( "ui_checkbox", initializeCheckBox);


function addCheckBoxComponents(e, labelText) {
    let btn = createElement("DIV", "ui_checkbox_button");
    btn.addEventListener("click", clickCheckBoxBtn);
    e.appendChild(btn);

    if (labelText) {
        let lbl = createElement("DIV", "ui_checkbox_label", labelText);
        lbl.addEventListener("click", clickCheckBoxBtn);
        e.appendChild(lbl);
    }
}

export function createCheckBox(initState, clickHandler) {
    let e = createElement("DIV", "ui_checkbox");
    if (initState) addClass(e, "checked");
    addCheckBoxComponents(e, ""); // no label for inline checkboxes

    if (clickHandler)  {
        e.addEventListener("click", clickHandler); // watch out - these don't get cloned
    }

    return e;
}

export function isCheckBoxDisabled(o) {
    return isDisabled(getCheckBox(o));
}

export function setCheckBoxDisabled(o, isDisabled) {
    setDisabled(getCheckBox(o), isDisabled);
}

function clickCheckBoxBtn(event) {
    let checkbox = getCheckBox(event);
    if (checkbox) {
        toggleClass(checkbox, "checked");
    }
}

export function toggleCheckBox(o) {
    let checkbox = getCheckBox(o);
    if (checkbox) {
        return toggleClass(checkbox, "checked");
    }
    throw "not a checkbox";
}

export function setCheckBox(o, check = true) {
    let e = getCheckBox(o);
    if (e) {
        if (check) addClass(e, "checked");
        else removeClass(e, "checked");
    }
}

export function triggerCheckBoxAction(o) {
    let e = getCheckBox(o);
    if (e) {
        let click = new CustomEvent("click", { target: e });
        e.dispatchEvent(click);
    }
}

export function getCheckBoxLabel (o) {
    let e = getCheckBox(o);
    return e ? e.dataset.label : undefined;
}

export function getCheckBox(o) {
    let e = elementOf(o);
    if (e) {
        let eCls = e.classList;
        if (eCls.contains("ui_checkbox")) return e;
        else if (eCls.contains("ui_checkbox_button")) return e.parentElement;
        else if (eCls.contains("ui_checkbox_label")) return e.parentElement;
    }
    return undefined;
}

export function isCheckbox(o) {
    let e = elementOf(o);
    return (e && e.classList.contains("ui_checkbox"));
}

export function isCheckBoxSelected(o) {
    let e = getCheckBox(o);
    if (e) {
        return e.classList.contains("checked");
    }
    throw "not a checkbox";
}

//--- radios

export function Radio (label,action,eid=null, isSelected=false) {
    let e = createElement("DIV", "ui_radio");
    if (isSelected) addClass(e, "selected");

    e.setAttribute("data-label", label);
    if (eid) e.setAttribute("id", eid);
    if (action instanceof Function) e.addEventListener("click", action); else e.onclick = action;
    return e;
}

function initializeRadio (e) {
    let labelText = e.dataset.label;
    if (hasNoChildElements(e)) {
        addRadioComponents(e, labelText);
        e.setAttribute("tabindex", "0");
    }
}
registerUiClassInitializer("ui_radio", initializeRadio);

function addRadioComponents(e, labelText) {
    let btn = createElement("DIV", "ui_radio_button");
    btn.addEventListener("click", clickRadio);
    e.appendChild(btn);

    if (labelText) {
        let lbl = createElement("DIV", "ui_radio_label", labelText);
        lbl.addEventListener("click", clickRadio);
        e.appendChild(lbl);
    }
}

export function createRadio(initState, clickHandler, labelText) {
    let e = createElement("DIV", "ui_radio");
    if (initState) addClass(e, "selected");
    addRadioComponents(e, labelText);
    if (clickHandler) e.addEventListener("click", clickHandler);
    return e;
}

export function isRadioBoxDisabled(o) {
    return isDisabled(getRadio(o));
}

export function setRadioDisabled(o, isDisabled) {
    setDisabled(getRadio(o), isDisabled);
}

function clickRadio(event) {
    let e = getRadio(event);
    if (e) {
        if (!e.classList.contains("selected")) {
            for (let r of e.parentElement.getElementsByClassName("ui_radio")) {
                if (r !== e) {
                    if (r.classList.contains("selected")) r.classList.remove("selected");
                }
            }
            e.classList.add("selected");
        }
    }
}

export function selectRadio(o) {
    let e = getRadio(o);
    if (e) {
        if (!e.classList.contains("selected")) {
            for (let r of e.parentElement.getElementsByClassName("ui_radio")) {
                if (r !== e) {
                    if (r.classList.contains("selected")) r.classList.remove("selected");
                }
            }
            addClass(e, "selected");
        }
        return true;
    } else {
        return false;
    }
}

export function isRadioSelected(o) {
    let e = getRadio(o);
    if (e) {
        return e.classList.contains("selected");
    }
    throw "not a radio";
}

export function getRadio(o) {
    let e = elementOf(o);
    if (e) {
        let eCls = e.classList;
        if (eCls.contains("ui_radio")) return e;
        else if (eCls.contains("ui_radio_button")) return e.parentElement;
        else if (eCls.contains("ui_radio_label")) return e.parentElement;
    }
    return undefined;
}

export function getRadioLabel(o) {
    let e = getRadio(o);
    return e ? e.dataset.label : undefined;
}

export function isRadio(o) {
    let e = elementOf(o);
    return (e && e.classList.contains("ui_radio"));
}

export function clearRadioGroup(o) {
    let e = elementOf(o);
    let n = 0;
    while (n == 0 && e) {
        for (let r of e.getElementsByClassName("ui_radio")) {
            r.classList.remove("selected");
            n++;
        }
        e = e.parentElement;
    }
}

//--- common interfact for checkboxes and radios

export function getSelector(o) {
    var e = getCheckBox(o);
    if (!e) e = getRadio(o);
    return e;
}

export function isSelector(o) {
    let e = elementOf(o);
    return (e && (e.classList.contains("ui_checkbox") || e.classList.contains("ui_radio")));
}

export function isSelectorSet(o) {
    let e = elementOf(o);
    if (e) {
        if (e.classList.contains("ui_checkbox")) return e.classList.contains("checked");
        else if (e.classList.contains("ui_radio")) return e.classList.contains("selected");
    }
    return false;
}

export function setSelector(o, newState) {
    let e = elementOf(o);
    if (e) {
        if (e.classList.contains("ui_checkbox")) {
            setCheckBox(e, newState);
        } else if (e.classList.contains("ui_radio")) {
            if (newState) selectRadio(e);
            else removeClass(e, "selected");
        }
    }
}

export function isSelectorDisabled(o) {
    return isDisabled(getSelector(o));
}

export function setSelectorDisabled(o, isDisabled) {
    setDisabled(getSelector(o), isDisabled);
}

export function getSelectorLabel(o) {
    let e = getSelector(o);
    return e ? e.dataset.label : undefined;
}

//--- key-value tables (2 column lists, first column contains right aligned labels)

export function KvTable(eid, maxRows, minWidth, maxWidth) {
    let e = createElement("DIV", "ui_kvtable");

    if (eid) e.setAttribute("id", eid);
    e.setAttribute("data-rows", maxRows.toString());
    setWidthStyle(e, minWidth, maxWidth);

    return e;
}

function initializeKvTable (e) {
    if (!e.style.maxHeight) {
        let itemHeight = getRootVar("--list-item-height");
        let itemPadding = getRootVar("--list-item-padding");

        let nRows = intDataAttrValue(e, "rows", 8);
        e.style.maxHeight = `calc(${nRows} * (${itemHeight} + ${itemPadding}))`; // does not include padding, borders or margin
    }
}
registerUiClassInitializer("ui_kvtable", initializeKvTable);

export function getKvTable(o) {
    return nearestElementWithClass(elementOf(o), "ui_kvtable");
}

export function setKvList (o, kvList, createValueElement = undefined) {
    let e = getKvTable(o);
    if (e) {
        removeChildrenOf(e);
        if (kvList) {
            kvList.forEach( kv=> {
                let tr = createElement("TR");
                let le = createElement("TD", "ui_field_label");
                le.innerText = kv[0];
                tr.appendChild(le);

                let ve = createElement("TD", "ui_field");
                if (createValueElement) {
                    let ce = createValueElement(kv[1]);
                    ve.appendChild(ce);
                } else {
                    if (util.isNumber(kv[1])) ve.classList.add("fixed");
                    ve.innerText = kv[1];
                }
                tr.appendChild(ve);

                e.appendChild(tr);
            });
        }
    }
}

export function clearKvList(o) {
    setKvList(o,null);
}

// no interaction for kv tables


//--- lists (with columns)

function genList (subCls, eid, maxRows, selectAction, clickAction, contextMenuAction, dblClickAction) {
    let e = createElement("DIV", "ui_list");

    if (subCls) e.classList.add(subCls);
    if (eid) e.setAttribute("id", eid);
    e.setAttribute("data-rows", maxRows.toString());

    if (selectAction) {
        e._uiSelectAction = selectAction; // don't use attribute here
        e.addEventListener("selectionChanged", selectAction);
    }

    if (clickAction instanceof Function) e.addEventListener("click",clickAction); else  e.onclick= clickAction;
    if (contextMenuAction instanceof Function) e.addEventListener("contextmenu",contextMenuAction); else e.oncontextmenu= contextMenuAction;
    if (dblClickAction instanceof Function) e.addEventListener("dblclick", dblClickAction); else e.ondblclick= dblClickAction;

    return e;
}

export function List (eid, maxRows, selectAction, clickAction, contextMenuAction, dblClickAction) {
    return genList(null, eid, maxRows, selectAction, clickAction, contextMenuAction, dblClickAction);
}

export function TreeList (eid, maxRows, minWidth, selectAction, clickAction, contextMenuAction, dblClickAction) {
    let e = genList("ui_tree", eid, maxRows, selectAction, clickAction, contextMenuAction, dblClickAction);
    setWidthStyle(e, minWidth);
    return e;
}

export function ListWithPopup (eid, maxRows, selectAction, clickAction, contextMenuAction, dblClickAction) {
    return function (...menuItems) {
        let e = genList(null, eid, maxRows, selectAction, clickAction, contextMenuAction, dblClickAction);
        addListPopup(e, menuItems, contextMenuAction);
        return e;
    }
}

export function TreeListWithPopup (eid, maxRows, minWidth, selectAction, clickAction, contextMenuAction, dblClickAction) {
    return function (...menuItems) {
        let e = TreeList(eid, maxRows, minWidth, selectAction, clickAction, contextMenuAction, dblClickAction);
        addListPopup(e, menuItems, contextMenuAction);
        return e;
    }
}

// the popup menu is hoisted out of the list when it is initialized (see initializeList)
function addListPopup (e, menuItems, contextMenuAction) {
    if (menuItems.length > 0) {
        let popup = PopupMenu()(menuItems);
        e.appendChild(popup);

        if (!contextMenuAction) {
            e.addEventListener("contextmenu", (event) => {
                popupMenu(event, popup);
            })
        }
    }
}

function initializeList (e) {
    if (!e._uiItemMap) {
        let nRows = intDataAttrValue(e, "rows", 8);
        setMaxHeight(e, nRows);

        e.setAttribute("tabindex", "0");
        if (e.firstElementChild && e.firstElementChild.classList.contains("ui_popup_menu")) hoistChildElement(e.firstElementChild);

        if (!e._uiSelectAction) {
            let selectAction = dataAttrValue(e, "onselect"); // single click or programmatic
            if (selectAction) {
                e._uiSelectAction = Function("event", selectAction);
                e.addEventListener("selectionChanged", e._uiSelectAction);
            }
        }

        e.addEventListener("keydown", listKeyDownHandler);

        // element state
        e._uiSelectedItemElement = null; // we add a property to keep track of selections
        e._uiMapFunc = item => item.toString(); // item => itemElement text
        e._uiItemMap = new Map(); // item -> itemElement

        addListWrapper(e); // reparent
    }
}
registerUiClassInitializer("ui_list", initializeList);

function setMaxHeight(e, nRows) {
    let itemHeight = getRootVar("--list-item-height");
    let itemPadding = getRootVar("--list-item-padding");

    e.style.maxHeight = `calc(${nRows} * (${itemHeight} + ${itemPadding}))`; // does not include padding, borders or margin
}

export function getMaxNumberOfListRows(o) {
    let e = getList(o);
    if (e) {
        return intDataAttrValue(e, "rows");
    }
}

export function setMaxNumberOfListRows(o, maxRows) {
    let e = getList(o);
    if (e) {
        e.setAttribute("data-rows", maxRows);
        setMaxHeight(e, maxRows);
    }
}

export function changeMaxNumberOfListRows(o, delta) {
    let e = getList(o);
    if (e) {
        let nRows = intDataAttrValue(e, "rows");
        let maxRows = Math.max(nRows + delta, 1);
        e.setAttribute("data-rows", maxRows);
        setMaxHeight(e, maxRows);
    }
}

function listKeyDownHandler(event) {
    let list = getList(event.target);
    if (event.key === 'Escape') {
        clearSelectedListItem(list);
        //stopAllOtherProcessing(event);
    } else if (event.key === 'ArrowDown' && !event.altKey) {
        if (list._uiSelectedItemElement) selectNextListItem(list); else selectFirstListItem(list);
        stopAllOtherProcessing(event);
    } else if (event.key === 'ArrowUp' && !event.altKey) {
        if (list._uiSelectedItemElement) selectPrevListItem(list); else selectLastListItem(list);
        stopAllOtherProcessing(event);
    } else if (event.key === '>') {
        changeMaxNumberOfListRows(list, 1);
    } else if (event.key === '<') {
        changeMaxNumberOfListRows(list, -1);
    } else if (event.key === 'E') { // expand-all tree list only
        if (list._uiRoot) expandAllNodes(list);
    } else if (event.key === 'C') { // collapse-all tree list only
        if (list._uiRoot) collapseAllNodes(list);
    }
}

// re-parent if not yet in a ui_list_wrapper - we need a parent if there are column headers but also to ensure layout if the content is changed
function addListWrapper(list) {
    let parent = list.parentElement;
    if (!parent.classList.contains("ui_list_wrapper")){
        let listWrapper = createElement("DIV", "ui_list_wrapper");
        parent.insertBefore(listWrapper, list);
        listWrapper.appendChild(list); // reparent
    }
}

// multi-column item display (this will override single column display)
export function setListItemDisplayColumns(o, listAttrs, colSpecs) {
    let e = getList(o);
    if (e) {
        let defaultWidth = getRootVar("--list-item-column-width", "5rem");
        let totalWidth = "";
        let re = createElement("DIV", "ui_list_item");
        let he = (listAttrs.includes("header")) ? createElement("DIV", "ui_list_header") : null;

        colSpecs.forEach((cs) => {
            let ce = createElement("DIV", "ui_list_subitem");

            ce._uiMapFunc = cs.map;

            let w = cs.width ? cs.width : defaultWidth;
            ce.style.width = w;
            ce.style.maxWidth = w;

            if (totalWidth) totalWidth += " + ";
            totalWidth += w;

            setAlignment(ce, cs.attrs);
            if (cs.attrs.includes("fixed")) addClass(ce, "fixed");
            if (cs.attrs.includes("small")) addClass(ce, "small");

            if (cs.edit) {
                addClass(ce, "edit");
                ce._uiEditFunc = cs.edit;
                // note we don't add an event listener here since ce is in the Row prototype
            }

            re.appendChild(ce);
            if (he) he.appendChild(createSubitemHeader(he, cs, w));
        });

        if (!containsClass(e, "ui_tree")) {
            e.style.width = `calc(${totalWidth} + var(--scrollbar-track-width) + 2*var(--border-width) + 2*var(--list-item-padding))`;
            if (listAttrs.includes("fit")) addClass(e, "fit");
        }

        e._uiRowPrototype = re;

        if (he) addListHeader(e,he);
    }
}

export function editListItemField (e, changeAction) {
    if (containsClass(e, "ui_list_subitem")) {
        const controller = new AbortController();
        const { signal } = controller;

        let input = createElement("INPUT", "ui_list_subitem input");
        input.type = 'text';
        input.value = e.innerText;

        if (containsClass(e, "fixed")) addClass(input, "fixed");
        if (containsClass(e, "align_right")) addClass(input, "align_right");
        if (containsClass(e, "num")) addClass(input, "num");
        //..and perhaps more

        function removeInput() {
            if (containsClass(e, "active") && Object.is(e.lastElementChild, input)) {
                removeClass(e, "active");
                controller.abort();
                //input.style.display = "none";
                e.removeChild(input);
            }
        }

        //function captureClicks(event) {
        //    if (Object.is(event.target, e) || Object.is(event.target,input)) {
        //        // nothing - we are already active
        //    } else {
        //        removeInput();
        //        document.removeEventListener("click", captureClicks);
        //    }
        //}
        //document.addEventListener("click", captureClicks);

        input.addEventListener("focus", () => {
            input.select();
        });
        input.addEventListener("blur", () => { // TODO - do we really want this?
            removeInput();
        });

        input.addEventListener("keydown", (event) => {
            event.stopPropagation();
            if (event.key === 'Escape') {
                removeInput();
            }
        }, { signal });

        input.addEventListener("change", (event) => {
            let item = e.parentNode._uiItem;
            let newValue = input.value;

            changeAction(item, newValue);

            removeInput();

            let list = getList(e.parentNode);
            if (list) {
                updateListItem( list, item)
            }
        }, { signal });

        addClass(e, "active");
        e.appendChild(input);
        input.focus();
    }
}

function createSubitemHeader(header, cs, w) {
    let e = createElement("DIV", "ui_list_subitem header");
    e.style.flexBasis = w;
    e.innerText = cs.name;
    setAlignment(e, cs.attrs);

    if (cs.tip) createTooltip(e, cs.tip);

    return e;
}

function addListHeader(list, header) {
    list.parentElement.insertBefore(header,list);
    list._uiHeader = header;
}

export function listItemSpacerColumn(remWidth = 1) {
    return { name: "", width: remWidth + "rem", attrs: [], map: e => " " };
}

// single column item display
export function setListItemDisplay(o, styleWidth, attrs, mapFunc) {
    let e = getList(o);
    if (e) {
        if (mapFunc) e._uiMapFunc = mapFunc;
        if (styleWidth) e.style.width = styleWidth;

        if (attrs.includes("alignLeft")) addClass(e, "align_left");
        else if (attrs.includes("alignRight")) addClass(e, "align_right");
        if (attrs.includes("fixed")) addClass(e, "fixed");
        if (attrs.includes("small")) addClass(e, "small");
    }
}

function setSubItemsOf(ie, item) {
    for (let i = 0; i < ie.childElementCount; i++) {
        let ce = ie.children[i];
        let v = ce._uiMapFunc(item);

        // remove old content (we don't accumulate)
        removeChildrenOf(ce);
        ce.innerText = "";

        if (v instanceof HTMLElement) {
            ce.appendChild(v);
        } else {
            ce.innerText = v;
        }
    }
}

function setListItem(e, ie, item) {
    if (ie.childElementCount > 0) {
        setSubItemsOf(ie, item);
    } else {
        ie.innerText = e._uiMapFunc(item,ie);
    }
    ie._uiItem = item;
    e._uiItemMap.set(item, ie);
}

export function getListItemOfElement(e) {
    let li = nearestParentWithClass(e, "ui_list_item");
    return li ? li._uiItem : null;
}

export function getElementOfListItem(o, item) {
    let e = getList(o);
    if (e) {
        return e._uiItemMap.get(item);
    } else return null;
}

export function getNthSubElementOfListItem(o, item, n) {
    let e = getList(o);
    if (e) {
        let it = e._uiItemMap.get(item);
        if (it) {
            let sub = nthChildOf(it, n);
            if (sub && sub.classList.contains("ui_list_subitem")) return sub;
            else return null;
        } else return null;
    } else return null;
}

function cloneRowPrototype(proto) {
    let e = proto.cloneNode(true);
    for (let i = 0; i < e.childElementCount; i++) {
        let ce = e.children[i];
        let pe = proto.children[i];

        ce._uiMapFunc = pe._uiMapFunc;

        if (pe._uiEditFunc) {
            ce._uiEditFunc = pe._uiEditFunc;
            ce.addEventListener("dblclick", (event) => {
                if (event.altKey) {
                    ce._uiEditFunc(event);
                    // don't stop propagation here since we might also select the item
                }
            });
        }
    }
    return e;
}

function createListItemElement(e, item, rowProto = undefined) {
    let ie = undefined;

    if (rowProto) {
        ie = cloneRowPrototype(rowProto);
        setSubItemsOf(ie, item);
    } else {
        ie = createElement("DIV", "ui_list_item", e._uiMapFunc(item));
    }
    ie._uiItem = item;
    e._uiItemMap.set(item, ie);
    ie.addEventListener("click", selectListItem);
    return ie;
}

export function setListItems(o, items) {
    let e = getList(o);
    if (e) {
        // TODO - do we have to store/restore scrollLeft/scrollTop ?
        setSelectedItemElement(e, null);

        // item elements are re-used, i.e. we have to rebuild the item map. Otherwise stale items would still map to
        // (re-used) elements and updateListItems() would render them in place of the current items
        if (e._uiItemMap) e._uiItemMap.clear();

        if (items && items.length > 0) {
            let i = 0;
            let ies = e.children; // the ui_list_item children
            let i1 = ies.length;
            let proto = e._uiRowPrototype;

            items.forEach(item => {
                if (i < i1) { // replace existing element
                    setListItem(e, ies[i], item);
                } else { // append new element
                    let ie = createListItemElement(e, item, proto);
                    e.appendChild(ie);
                }
                i++;
            });

            if (e.childElementCount > i) removeLastNchildrenOf(e, e.childElementCount - i);
        } else {
            clearList(e);
        }
    }
}

//--- tree list variation

// tree lists are normal lists in which we wrap item elements into tree node elements. Those
// tree node elements are the child elements of the list and are used to control expand/collapse
// This also means we have tree nodes without data (for each item element parent level)

export function setTree(o,root) {
    let e = getTreeList(o);
    if (e) {
        e._uiSelectedNodeElement = undefined; // node elements are re-created
        setSelectedItemElement(e, null);
        removeChildrenOf(e);

        if (root && root.constructor && root.constructor.name === 'ExpandableTreeNode') {
            e._uiRoot = root;

            root.expandedDescendants().forEach( node=>e.appendChild(createNodeElement(e, node)));
        }
    }
}

/// set a tree from directory paths `dirs` and data `items` with '/' separated path names (`pathOf(item)`), e.g. stored
/// files. Directories that don't contain items are shown as (greyed) nodes without data. If `dirs` should be selectable
/// items they have to be passed as `items` (e.g. `setPathTree(o, [], paths, p=>p)`). Expanded nodes and the selection
/// are kept if they still exist, otherwise nodes up to `expansionLevel` are expanded.
/// If `dirData(path)` is provided its result becomes the data of directory nodes (e.g. to show directory attributes or
/// summaries of their contents in list columns). Such nodes are still shown as directories (greyed names, `node.isDir`)
export function setPathTree (o, dirs, items, pathOf, expansionLevel=1, dirData=undefined) {
    let e = getTreeList(o);
    if (!e) return;

    let expanded = [];
    let selPath = undefined;
    if (e._uiRoot) {
        e._uiRoot.depthFirstChildren( n => { if (n.isExpanded && n.firstChild) expanded.push( n.collectNamesUp('/')); });
        let sel = getSelectedTreeNode( e);
        if (sel) selPath = sel.collectNamesUp('/');
    }

    let paths = items.map( pathOf);
    let isPrefix = (d) => { let p = d + "/"; return paths.some( ip => ip.startsWith(p)) || dirs.some( od => od.startsWith(p)); };
    let emptyDirs = dirs.filter( d => !paths.includes(d) && !isPrefix(d)).map( d => ({ _uiDirPath: d }));
    let all = [...items.map( (item,i) => ({ path: paths[i], item })), ...emptyDirs.map( d => ({ path: d._uiDirPath, item: null }))];
    all.sort( (a,b) => a.path.localeCompare( b.path)); // parents before children

    let root = ExpandableTreeNode.from( all, x => x.path, x => x.item === null, x => false, expansionLevel);
    root.depthFirstChildren( n => { if (n.data) n.data = n.data.item; }); // unwrap
    if (dirData) root.depthFirstChildren( n => { if (!n.data) { n.isDir = true; n.data = dirData( n.collectNamesUp('/')); } });
    if (e._uiRoot) root.depthFirstChildren( n => { n.isExpanded = false; }); // keep previous expansion state
    for (const p of expanded) { // expanded nodes need expanded parents to be visible
        let comps = p.split('/');
        for (let i = 1; i <= comps.length; i++) {
            let n = root.findNode( comps.slice(0,i).join('/'));
            if (n) n.isExpanded = true;
        }
    }

    setTree( e, root);
    if (selPath && root.findNode( selPath)) selectNodePath( e, selPath);
}

// this returns an ExpandableTreeNode
export function getRootNode(o) {
    let e = getTreeList(o);
    return e ? e._uiRoot : null;
}

function getNodeElement (e, node) {
    for (let ce = e.firstChild; ce; ce = ce.nextElementSibling) {
        if (Object.is(ce._uiNode,node)) return ce;
    }
    return null;
}

// TODO - this does not handle node item replacement for keys we already have. This currently has to be checked by the caller
export function sortInTreeItem (o, item, pathName, isSticky=false) {
    let e = getTreeList(o);
    if (e && e._uiRoot) {
        let root = e._uiRoot;
        let addedNodes = root.sortInPathName(pathName, item, isSticky);
        if (addedNodes.length > 0) {
            let firstNode = addedNodes[0];
            if (firstNode.parent.isExpanded) { // first added node is showing -> insert
                let i = firstNode.visibleIndex();
                let ne = e.firstElementChild;
                while (i--) ne = ne.nextElementSibling;

                let newElement = createNodeElement(e, firstNode); // the element to insert
                if (ne) {
                    e.insertBefore(newElement, ne);
                } else {
                    e.appendChild(newElement);
                }
            }
        }

        return addedNodes;
    }
    return null;
}

export function removeTreeItemPath(o, pathName) {
    let e = getTreeList(o);
    if (e && e._uiRoot) {
        let removedNodes = e._uiRoot.removePathName(pathName);
        for (let node of removedNodes) {
            let ce = getNodeElement(e, node);
            if (ce) { // it was visible
                if (e._uiSelectedNodeElement && Object.is( e._uiSelectedNodeElement._uiNode, node)) {
                    setSelectedItemElement(e, null);
                }
                e.removeChild(ce);
            }
        }
        if (removedNodes.length > 0) {
            let parentNode = removedNodes[0].parent;
            if (!parentNode.hasChildren()){ // happens if it is a sticky node
                let pe = getNodeElement(e, parentNode);
                if (pe) { // parent might not be visible (collapsed)
                    let prefixElem = pe.firstElementChild.firstElementChild; // ui_node { ui_node_header { ui_node_prefix, ui_node_name } }
                    if (prefixElem && containsClass( prefixElem, "ui_node_prefix")) {
                        prefixElem.innerText = parentNode.nodePrefix();
                    }
                }
            }
        }
        return removedNodes;
    }
    return null; // wasn't there
}

export function setNodeNameMap(o, mapFunc) {
    let e = getTreeList(o);
    if (e) {
        e._uiNodeNameMap = mapFunc;
        // should we redraw here?
    }
}

function createNodeElement(e, node) {
    let ne = createElement("DIV", "ui_node");
    ne._uiNode = node;

    let nHeader = createElement("DIV", "ui_node_header");
    let nPrefix = createElement("DIV", "ui_node_prefix", node.nodePrefix());
    nPrefix.addEventListener("click", clickNodePrefix);

    let name = node.name;
    if (e._uiNodeNameMap) name = e._uiNodeNameMap(name);
    let nName = createElement("DIV", "ui_node_name", name);

    nHeader.appendChild(nPrefix);
    nHeader.appendChild(nName);
    ne.appendChild(nHeader);

    let proto = e._uiRowPrototype;
    if (node.data) {
        if (proto) {
            ne.appendChild( createListItemElement(e, node.data, proto));
        } else { // create an invisible dummy element so that it can be selected
            let ie = createElement("DIV", "ui_list_item");
            ie.style.display = "none";
            ie._uiItem = node.data; // ? do we have to add this to the list._uiItemMap
            ne.appendChild( ie); // add a dummy element
        }
    } else {
        addClass(nName, "no_data");
    }
    if (node.isDir) addClass(nName, "no_data"); // directory node with data (see setPathTree)

    //nName.addEventListener("click", selectNode);  // ??   1x if clicked on name, 2x if outside
    ne.addEventListener("click", selectNode);

    return ne;
}

function selectNode (event) {
    let ne = nearestElementWithClass(event.target,"ui_node");
    if (ne) {
        let list = nearestParentWithClass(ne, "ui_list");
        selectNodeElement(list, ne);
    }
}

// select a (visible) tree node element. Nodes without data (path nodes) are selected nodes without selected item
function selectNodeElement (list, ne) {
    let selElem = null;
    if (ne._uiNode.data) {
        let ie = ne.firstChild.nextElementSibling;
        if (ie && containsClass(ie, "ui_list_item")) selElem = ie;
    }
    if (list._uiSelectedNodeElement) removeClass(list._uiSelectedNodeElement, "selected");
    setSelectedItemElement(list, selElem); // this would remove the "selected" class of data-less nodes
    list._uiSelectedNodeElement = ne;
    addClass(ne, "selected");
}

export function expandAllNodes (o) {
    let e = getTreeList(o);
    if (e && e._uiRoot) {
        e._uiRoot.firstChild.expandAll();
        repopulateNodes(e);
    }
}

export function collapseAllNodes (o) {
    let e = getTreeList(o);
    if (e && e._uiRoot) {
        e._uiRoot.firstChild.collapseAll();
        repopulateNodes(e);
    }
}

function repopulateNodes (e) {
    setSelectedItemElement(e, null);
    removeChildrenOf(e);
    e._uiRoot.expandedDescendants().forEach( node=>e.appendChild(createNodeElement(e, node)));
}

function clickNodePrefix(event) {
    function collapse (e, ne) {
        let node = ne._uiNode;
        let lvl = node.level();
        for (let nne = ne.nextElementSibling; nne && nne._uiNode.level() > lvl; nne = ne.nextElementSibling) {
            if (nne._uiNode.data) { e._uiItemMap.delete(nne._uiNode.data) }
            if (Object.is(nne, e._uiSelectedItemElement)) { clearSelectedListItem(e) }
            nne._uiNode.collapse();
            e.removeChild(nne);
        }
        node.collapse();
    }

    function expand (e, ne) {
        let node = ne._uiNode;
        let nne = ne.nextElementSibling;
        node.expandedDescendants().forEach( dn=> {
            let dne = createNodeElement(e, dn, e._uiRowPrototype);
            if (nne) e.insertBefore(dne, nne);
            else e.appendChild(dne);
        });
    }

    let ne = nearestElementWithClass(event.target,"ui_node");
    let e = ne.parentElement;
    consumeEvent(event);

    if (ne) {
        let node = ne._uiNode;
        if (node.hasChildren()){
            if (node.isExpanded) {
                if (event.shiftKey) { // expand all children
                    for (let cnode = node.firstChild; cnode; cnode = cnode.nextSibling) {
                        if (!cnode.isExpanded) {
                            let nne = findNodeElement(e, cnode);
                            cnode.expand();
                            cnode.expandAll();
                            expand(e, nne);
                        }
                    }
                } else { // collapse
                    if (event.metaKey) { // collapse all children
                        for (let cnode = node.firstChild; cnode; cnode = cnode.nextSibling) {
                            if (cnode.isExpanded) {
                                let nne = findNodeElement(e, cnode);
                                collapse( e, nne);
                            }
                        }
                    } else { // collapse node
                        collapse( e, ne);
                    }
                }

            } else { // is collapsed -> expand
                node.expand();
                if (event.metaKey) node.expandAll(); // expand whole subtree
                expand(e, ne);
            }

            let nPrefix = ne.firstElementChild.firstElementChild;
            nPrefix.innerText = node.nodePrefix();
        }
    }
}

export function getSelectedTreeNode (o) {
    let e = getTreeList(o);
    return (e && e._uiSelectedNodeElement) ? e._uiSelectedNodeElement._uiNode : null;
}

export function selectNodePath (o,path) {
    let e = getTreeList(o);
    if (e && e._uiRoot){
        let n = e._uiRoot.findNode(path);
        if (n) {
            let ne = findNodeElement(e, n);
            if (!ne) { // not visible - expand its parents
                for (let p = n.parent; p && p.parent; p = p.parent) p.isExpanded = true;
                repopulateNodes(e);
                ne = findNodeElement(e, n);
            }
            if (ne) {
                selectNodeElement(e, ne);
                scrollIntoListView(e, ne);
            }
            return true;

        } else {
            clearSelectedListItem(e);
        }
    }
    return false;
}

function findNodeElement (e, treeNode) {
    let nodeList = e.childNodes;
    for (let i=0; i<nodeList.length; i++) {
        let ne = nodeList[i];
        if (Object.is( treeNode, ne._uiNode)) return ne;
    }
    return null;
}

export function findNodeElementOfItem (e, item) {
    let nodeList = e.childNodes;
    for (let i=0; i<nodeList.length; i++) {
        let ne = nodeList[i];
        if (Object.is( item, ne._uiNode.data)) return ne;
    }
    return null;
}

export function replaceNodeItem (o, oldItem, newItem) {
    let e = getTreeList(o);
    if (e){
        let ne = findNodeElementOfItem(e, oldItem);
        if (ne) {
            ne._uiNode.data = newItem;

            let ie = ne.firstChild.nextElementSibling;
            if (ie && containsClass(ie, "ui_list_item")) {
                e._uiItemMap.delete( oldItem);
                setListItem(e, ie, newItem);
            }
        }
    }
}

export function getTreeList (o) {
    let e = getList(o);
    return (e && e.classList.contains("ui_tree")) ? e : null;
}

//--- end tree list


function selectAndShow(e, ie) {
    if (ie) {
        setSelectedItemElement(e, ie);
        scrollIntoListView(e, ie);
    }
}

// scroll the list (and only the list) so that the item element is centered. Element.scrollIntoView() would also scroll
// all scrollable ancestors - including the document if the list is (partially) outside of the viewport (e.g. in the
// lower part of a window that is taller than the browser window), which shifts the whole page including the globe
function scrollIntoListView(listBox, ie) {
    let lr = listBox.getBoundingClientRect();
    if (lr.height == 0) return; // list is collapsed or hidden
    let ir = ie.getBoundingClientRect();
    let delta = (ir.top + ir.height/2) - (lr.top + lr.height/2);
    if (Math.abs(delta) > 1) listBox.scrollBy({ top: delta, behavior: "smooth" });
}

export function setSelectedListItem(o, item) {
    let e = getList(o);
    if (e) {
        selectAndShow(e, e._uiItemMap.get(item));
    }
}

export function setSelectedListItemIndex(o, idx) {
    let listBox = getList(o);
    if (listBox) {
        selectAndShow(listBox, nthChildOf(listBox, idx));
    }
}

export function selectFirstListItem(o) {
    let listBox = getList(o);
    if (listBox) {
        selectAndShow(listBox, listBox.firstChild);
    }
}

export function selectLastListItem(o) {
    let listBox = getList(o);
    if (listBox) {
        selectAndShow(listBox, listBox.lastChild);
    }
}

export function selectNextListItem(o) {
    let listBox = getList(o);
    if (listBox) {
        let sel = listBox._uiSelectedItemElement;
        if (sel) {
            selectAndShow(listBox, nextItemElement(sel));
        }
    }
}

export function clearListItemCheckBoxes(o) {
    let listBox = getList(o);
    if (listBox) {
        for (let cb of listBox.getElementsByClassName("ui_checkbox")) {
            if (isCheckBoxSelected(cb)) {
                setCheckBox(cb, false);
                triggerCheckBoxAction(cb);
            }
        }
    }
}

export function setListItemCheckBox(o, item, cbIdx, newValue) {
    let e = getList(o);
    if (e) {
        let ie = e._uiItemMap.get(item);
        if (ie) {
            let i = 0;
            for (let cb of ie.getElementsByClassName("ui_checkbox")) {
                if (i == cbIdx) {
                    if (newValue != isCheckBoxSelected(cb)) {
                        setCheckBox(cb, newValue);
                        triggerCheckBoxAction(cb);
                    }
                    return;
                }
            }
        }
    }
}

function nextItemElement (ie) {
    if (containsClass(ie, "ui_list_item")) {
        let p = ie.parentElement;
        if (p.classList.contains("ui_node")) { // it's a tree list
            if (p.nextElementSibling ){
                let ne = p.nextElementSibling;
                return (ne.childElementCount > 1) ? ne.children[1] : ne;
            } else return null;
        } else {  // normal list
            return ie.nextElementSibling;
        }
    } else {
        let ne = ie.nextElementSibling;
        return (ne && ne.childElementCount > 1) ? ne.children[1] : ne;
    }
}

export function selectPrevListItem(o) {
    let listBox = getList(o);
    if (listBox) {
        let sel = listBox._uiSelectedItemElement;
        if (sel) {
            selectAndShow(listBox, prevItemElement(sel));
        }
    }
}

function prevItemElement (ie) {
    if (containsClass(ie, "ui_list_item")) {
        let p = ie.parentElement;
        if (p.classList.contains("ui_node")) { // it's a tree list
            if (p.previousElementSibling){
                let pe = p.previousElementSibling;
                return (pe.childElementCount > 1) ? pe.children[1] : pe; // could be a header node
            } else return null;
        } else { // normal list
            return ie.previousElementSibling;
        }
    } else {
        let pe = ie.previousElementSibling;
        return (pe && pe.childElementCount > 1) ? pe.children[1] : pe;
    }
}

export function getSelectedListItem(o) {
    let listBox = getList(o);
    if (listBox) {
        let sel = listBox._uiSelectedItemElement;
        if (sel) {
            return sel._uiNode ? sel._uiNode.data : sel._uiItem;
        } else return null;

    } else throw "not a list";
}

export function getSelectedListItemIndex(o) {
    let listBox = getList(o);
    if (listBox) {
        let sel = listBox._uiSelectedItemElement;
        if (sel) {
            return childIndexOf(sel);
        }
    }
    return -1;
}

export function appendListItem(o, item) {
    let e = getList(o);
    if (e) {
        let proto = e._uiRowPrototype;
        let ie = createListItemElement(e, item, proto);
        e.appendChild(ie);
    }
}

export function insertListItem(o, item, idx) {
    let e = getList(o);
    if (e) {
        let proto = e._uiRowPrototype;
        let ie = createListItemElement(e, item, proto);
        if (idx < e.childElementCount) {
            e.insertBefore(ie, e.children[idx]);
        } else {
            e.appendChild(ie);
        }
    }
}

export function removeListItemIndex (o, idx) {
    let e = getList(o);
    if (e) {
        if (idx >= 0 && idx < e.childElementCount) {
            let ie = e.children[idx];
            if (Object.is( ie, e._uiSelectedItemElement)){
                clearSelectedListItem(e);
            }
            e._uiItemMap.delete(ie._uiItem);
            e.removeChild(ie);
        }
    }
}

export function replaceListItemIndex(o, idx, item) {
    let e = getList(o);
    if (e) {
        if (idx >= 0 && idx < e.childElementCount) {
            let ie = e.children[idx];
            e._uiItemMap.delete(ie._uiItem);
            setListItem(e, ie, item);
        }
    }
}

export function replaceListItem(o, oldItem, newItem) {
    let e = getList(o);
    if (e) {
        let ie = e._uiItemMap.get(oldItem);
        if (ie) {
            e._uiItemMap.delete(ie._uiItem);
            setListItem(e, ie, newItem);

            if (Object.is( ie, e._uiSelectedItemElement)){
                clearSelectedListItem(e);
                setSelectedListItem(e, newItem); // this fires change events
            }
        }
    }
}


/*
export function updateSelectedListItem(o) {
    let e = getList(o);
    if (e) {
        let ie = e._uiSelectedItemElement;
        if (ie) {
            setListItem(e, ie, ie._uiItem);
        }
    }
}
*/

export function updateListItem(o, item) {
    let e = getList(o);
    if (e) {
        let ie = e._uiItemMap.get(item);
        if (ie) {
            setListItem(e, ie, item);
        }
    } else throw "not a list";
}

export function updateListItems(o) {
    let e = getList(o);
    if (e) {
        e._uiItemMap.forEach( (ie,item) => setListItem(e, ie, item));
    }
}

export function removeListItem(o, item) {
    let e = getList(o);
    if (e) {
        let ie = e._uiItemMap.get(item);
        if (ie) {
            if (e._uiSelectedItemElement === ie) setSelectedItemElement(e, null);
            e._uiItemMap.delete(item);
            if (Object.is( ie.parentNode, e)) e.removeChild(ie);
        }
    }
}

// convenience function - remove the selected or optionally the last item from this list and its underlying items array
export function removeListItemFromList(o, items, selectionOnly = false) {
    let e = getList(o);
    if (e) {
        let selIdx = getSelectedListItemIndex(e);
        if (selIdx == -1) { // nothing selected
            if (!selectionOnly) {
                let removedItem = items.pop();
                setListItems(e, items);
                return removedItem;
            }
        } else {
            let removedItem = items[selIdx];
            items.splice(selIdx, 1);
            setListItems(e, items);
            return removedItem;
        }
    }
    return null;
}

export function removeLastNListItems(o, n) {
    let e = getList(o);
    if (e) {
        removeLastNchildrenOf(e, n);
    }
}

// NOTE if this is a tree item elements hava a node element as parent (both are 'selected')
function setSelectedItemElement(listBox, itemElement, srcEvent) {
    let prevItem = null;
    let nextItem = null;

    let prevItemElem = listBox._uiSelectedItemElement;

    if (prevItemElem && itemElement && Object.is( prevItemElem,itemElement)) { // no changes of non-empty selection
        prevItem = itemElement._uiNode ? itemElement._uiNode.data : itemElement._uiItem;
        nextItem = prevItem;

    } else {
        // remove current selection attrs
        if (prevItemElem) removeClass( prevItemElem, "selected");
        if (listBox._uiSelectedNodeElement) removeClass( listBox._uiSelectedNodeElement, "selected");

        if (!Object.is( prevItemElem,itemElement)) {
            if (itemElement) {
                nextItem = itemElement._uiNode ? itemElement._uiNode.data : itemElement._uiItem;

                listBox._uiSelectedItemElement = itemElement;
                addClass( itemElement, "selected");

                if (containsClass( itemElement.parentElement, "ui_node")) {
                    listBox._uiSelectedNodeElement = itemElement.parentElement;
                    addClass( itemElement.parentElement, "selected");
                }
            } else {
                listBox._uiSelectedItemElement = null;
            }
        }
    }

    if (listBox._uiSelectAction) {
        let event = new CustomEvent("selectionChanged", {
            bubbles: true,
            detail: {
                curSelection: nextItem,
                prevSelection: prevItem,
                src: srcEvent
            }
        });

        listBox.dispatchEvent(event);
    }
}

function selectListItem(event) {
    let itemElement = event.currentTarget;
    if (itemElement.classList.contains("ui_list_item")) {
        let listBox = nearestParentWithClass(itemElement, "ui_list");
        if (listBox) {
            setSelectedItemElement(listBox, itemElement, event);
        }
    }
}

export function clearSelectedListItem(o) {
    let e = getList(o);
    if (e) {
        if (e._uiSelectedNodeElement) {
            removeClass(e._uiSelectedNodeElement, "selected");
            e._uiSelectedNodeElement = undefined;
        }
        setSelectedItemElement(e, null);
    }
}

export function clearList(o) {
    let e = getList(o);
    if (e) {
        setSelectedItemElement(e, null);
        removeChildrenOf(e);
        if (e._uiItemMap) e._uiItemMap.clear(); // otherwise updateListItems() would still render removed items
    }
}

export function getList(o) {
    let e = elementOf(o);
    if (e) {
        let eCls = e.classList;
        if (eCls.contains("ui_list")) return e;
        else if (eCls.contains("ui_list_item")) return e.parentElement;
        else if (eCls.contains("ui_list_subitem")) return e.parentElement.parentElement;
    }

    return undefined;
}

// this can be used from ui_list_subitem elements to get the containing list parent (e.g. to get the selected item)
export function getParentListOf(e) {
    return nearestParentWithClass(e, "ui_list");
}

export function getParentListItemOf(e) {
    let le = nearestParentWithClass(e, "ui_list_item");
    return le ? le._uiItem : null;
}

//--- list controls (first,up,down,last,clear buttons)

export function ListControls (listId, first=null,up=null,down=null,last=null,clear=null) {
    let e = createElement("DIV", "ui_listcontrols");

    // we can't use dataset for these as dataset values are stringified (we store funtions)
    e._listId = listId;
    if (first) e._first = first;
    if (up) e._up = up;
    if (down) e._down = down;
    if (last) e._last = last;
    if (clear) e._clear = clear;

    return e;
}

function initializeListControls(e) {
    if (e.tagName == "DIV" && hasNoChildElements(e)) {
        // note that this window might not yet be linked into the document so we have to dig the list up from our parent
        let w = getWindow(e); // this gets the nearest window
        if (w) {
            let le = findChildWithId(w, e._listId);
            if (le && le.classList.contains("ui_list")) {
                e.appendChild( createListControlButton("⊼", e._first ? e._first : ()=>selectFirstListItem(le)));
                e.appendChild( createListControlButton("⋀︎", e._up ? e._up : ()=>selectPrevListItem(le)));
                e.appendChild( createListControlButton("⋁︎", e._down ? e._down : ()=>selectNextListItem(le)));
                e.appendChild( createListControlButton("⊻", e._last ? e._last : ()=>selectLastListItem(le)));
                e.appendChild( createListControlButton("∅", e._clear ? e._clear : ()=>clearSelectedListItem(le))); // alternatives: ⌫ ∅ ⎚
            }
        }
    }
}
registerUiClassInitializer("ui_listcontrols", initializeListControls);


function createListControlButton ( text, onClickAction) {
    return Button(text,onClickAction);
}

//--- geo entry groups (text input plus pick/select/save/clear/zoom buttons for shared geo values)

// Entry of GeoRect, GeoPoint and GeoPoint3 values either as text, interactively (e.g. with the mouse on a globe), from
// shared items or by saving the current value as a shared item. Since this module does not depend on any rendering
// module, all view related actions have to be provided by the caller as `opts` callbacks:
//
//   label           - text field label
//   width           - text field width (CSS units, default "20rem")
//   placeHolder     - text field place holder (default is the type format, e.g. "west,south,east,north (degrees)")
//   pick(setValue)  - interactive entry. Either calls the provided `setValue(value)` or returns a value object (or a
//                     Promise of it). Other return values are ignored
//   extraButtons    - array of additional value producing buttons [{label, action(setValue)}] (same as pick)
//   key             - key pattern for selecting shared items (default "**")
//   validate(item)  - (async) check of a selected shared item. Returning a string rejects the selection with that error
//   keySuggestion   - key suggestion for saving (string or function(value) -> string)
//   onChange(value, source, item) - called whenever the value changes. `source` is "input", "pick", "select", "clear"
//                     or "set" (programmatic), `item` is the shared item for "select"
//   clear()         - additional clear action (also reported through onChange)
//   zoom(value)     - zoom action. The "zoom" button is only shown if this is set
//
// The value can be accessed with getGeoEntryValue(eid) / setGeoEntryValue(eid, value) (eid is the text field id).

var geoEntries = new Map(); // eid -> state

export function GeoRectEntryGroup (eid, opts={}) { return GeoEntryGroup( main.GEO_RECT, eid, Object.assign( {label: "area"}, opts)); }
export function GeoPointEntryGroup (eid, opts={}) { return GeoEntryGroup( main.GEO_POINT, eid, Object.assign( {label: "point"}, opts)); }
export function GeoPoint3EntryGroup (eid, opts={}) { return GeoEntryGroup( main.GEO_POINT3, eid, Object.assign( {label: "position"}, opts)); }

export function GeoEntryGroup (type, eid, opts={}) {
    let st = { type, eid, opts, value: null };
    geoEntries.set( eid, st);

    let shareType = main.getShareType(type) || {};
    let placeHolder = opts.placeHolder || shareType.placeHolder || type;

    let textInput = TextInput( opts.label, eid, opts.width || "24rem", {
        placeHolder, isFixed: true, changeAction: (event) => geoEntryInput( st, event.target.value)
    });

    let buttons = [];
    if (opts.pick) buttons.push( Button( "pick", () => geoEntryPick( st, opts.pick)));
    if (opts.extraButtons) {
        for (const eb of opts.extraButtons) buttons.push( Button( eb.label, () => geoEntryPick( st, eb.action)));
    }
    buttons.push( Button( "select", () => geoEntrySelect( st)));
    buttons.push( Button( "save", () => geoEntrySave( st)));
    buttons.push( Button( "clear", () => geoEntryClear( st)));
    if (opts.zoom) buttons.push( Button( "zoom", () => { if (st.value) opts.zoom( st.value); }));

    //let e = RowContainer()(textInput, ...buttons);
    let e = ColumnContainer('end')(
        textInput,
        RowContainer()(...buttons)
    );

    e.classList.add("ui_geo_entry");
    e._geoEntry = st;
    return e;
}

function geoEntryState (o) {
    if (typeof o === "string") return geoEntries.get(o);
    let e = elementOf(o);
    if (e) {
        if (e._geoEntry) return e._geoEntry;
        let ge = nearestParentWithClass( e, "ui_geo_entry");
        if (ge) return ge._geoEntry;
    }
    return undefined;
}

export function getGeoEntryValue (o) {
    let st = geoEntryState(o);
    return st ? st.value : undefined;
}

/// set the value programmatically. Calls onChange (with source "set") only if `notify` is true
export function setGeoEntryValue (o, value, notify=false) {
    let st = geoEntryState(o);
    if (st) setGeoEntry( st, value, notify ? "set" : null);
}

export function clearGeoEntry (o, notify=false) {
    let st = geoEntryState(o);
    if (st) setGeoEntry( st, null, notify ? "clear" : null);
}

/// release the state of a geo entry group that is not used anymore (e.g. of a closed transient window)
export function removeGeoEntryGroup (eid) {
    geoEntries.delete( eid);
}

function setGeoEntry (st, value, source, item=undefined) {
    st.value = value;
    let field = document.getElementById( st.eid);
    if (field) field.value = value ? main.formatShareValue( st.type, value) : "";
    if (source && st.opts.onChange) {
        try { st.opts.onChange( value, source, item); } catch (e) { console.error("geo entry onChange failed: ", e); }
    }
}

function geoEntryInput (st, text) {
    if (!text || text.trim().length == 0) {
        geoEntryClear( st);
    } else {
        let value = main.parseShareValue( st.type, text);
        if (value) {
            setGeoEntry( st, value, "input");
        } else {
            let shareType = main.getShareType( st.type);
            dialogs.alert( `invalid ${st.type} input, expected ${(shareType && shareType.placeHolder) || "JSON"}`);
            setGeoEntry( st, st.value, null); // restore the previous text
        }
    }
}

async function geoEntryPick (st, pickFunc) {
    let accepted = false;
    let setValue = (value) => {
        if (value && !accepted) {
            accepted = true;
            setGeoEntry( st, value, "pick");
        }
    };
    try {
        let res = pickFunc( setValue);
        if (res && typeof res.then === "function") res = await res;
        if (res && typeof res === "object") setValue( res); // ignore non-value returns (e.g. timer ids)
    } catch (e) {
        console.error("geo entry pick failed: ", e);
    }
}

async function geoEntrySelect (st) {
    let item = await dialogs.selectShared({
        title: `Select Shared ${st.type}`,
        key: st.opts.key || "**",
        types: [st.type],
        validate: st.opts.validate
    });
    if (item) setGeoEntry( st, item.data, "select", item);
}

async function geoEntrySave (st) {
    if (!st.value) {
        dialogs.alert( `no ${st.type} value to save`);
        return;
    }
    let ks = st.opts.keySuggestion;
    let key = (ks instanceof Function) ? ks( st.value) : (ks || "");
    await dialogs.saveShared({ title: `Share ${st.type}`, type: st.type, data: st.value, key });
}

function geoEntryClear (st) {
    setGeoEntry( st, null, "clear");
    if (st.opts.clear) {
        try { st.opts.clear(); } catch (e) { console.error("geo entry clear failed: ", e); }
    }
}

//--- tooltips

function createTooltip (e, text) {
    let ett = createElement("DIV", "ui_tooltip", text);
    document.body.appendChild(ett);
    e._uiTooltip = ett;

    addClass( e, "tooltipped");

    e.addEventListener("mouseenter", (event) =>{
        let e = event.target;
        let ett = e._uiTooltip;
        if (ett) {
            let cr = e.getBoundingClientRect(); // client rect
            let tcr = ett.getBoundingClientRect(); // tooltip client rect

            let x = cr.x + cr.width/2 - tcr.width/2; // center on client
            ett.style.left = x + "px";

            let y = cr.y - tcr.height - 8; // try above client
            if (y > 0) {
                addClass(ett, "above");
            } else {
                addClass(ett, "below");
                y = cr.y + cr.height + 8;
            }
            ett.style.top = y + "px";

            ett.style.visibility = "visible";

            tcr = ett.getBoundingClientRect();
        }
    });

    e.addEventListener("mouseleave", (event) =>{
        let e = event.target;
        let ett = e._uiTooltip;
        if (ett) {
            ett.style.visibility = "hidden";
            ett.style.left = "-1000px";
        }
    });
}

//--- menus

var uiActivePopupMenus = [];
window.addEventListener("click", windowPopupClickHandler);
window.addEventListener("keydown", popupKeyHandler, true); // capture phase so that we get keys before list handlers
window.addEventListener("mousemove", popupMouseMoveHandler, true);

// keyboard navigation mode: since browsers do not allow to move the mouse pointer we have to suppress CSS hover
// rendering while the user navigates popups with the keyboard (see ui.css). This ends with the next real mouse move
const KBD_NAV_CLS = "ui_popup_kbd_nav";
var lastMousePos = { x: -1, y: -1 };

export function PopupMenu (eid=null) {
    return function (children) {
        const e = createElement("DIV", "ui_popup_menu");
        if (eid) e.setAttribute("id", eid);

        for (const c of children) e.appendChild(c);

        //initializePopupMenu(e); // done by enclosing Window
        return e;
    }
}

function createMenuItem (text, action=null, eid=null, isChecked=false, isDisabled=false) {
    const e = createElement("DIV", "ui_menuitem");

    if (isDisabled) e.classList.add("disabled");
    if (isChecked) e.classList.add("checked");

    if (action) {
        e._uiAction = action;
        if (!isDisabled) {
            //e.addEventListener("click", action);
        }
    }
    if (eid) e.setAttribute("id", eid);

    e.addEventListener("mouseenter", (event) => { if (!isKbdNav()) menuItemHandler(event); }); // see popupMouseMoveHandler
    e._uiHoverHandler = menuItemHandler;

    e.addEventListener("click", (event) => {
        event.stopPropagation();
        if (e.classList.contains("disabled")) return;

        closeAllActivePopups();
        if (e._uiAction) { e._uiAction(event) }
    });

    e.appendChild( document.createTextNode(text));

    return e;
}

export function MenuItem (text, action=null, eid=null, isChecked=false, isDisabled=false) {
    return createMenuItem(text, action, eid, isChecked, isDisabled);
}

export function MenuItemSeparator() {
    return createElement("HR");
}

export function SubMenu (text, action=null, eid=null, isChecked=false, isDisabled=false) {
    return function (...subItems) {
        const e = createMenuItem(text, action, eid, isChecked, isDisabled);
        for (const c of subItems) e.appendChild(c);

        return e;
    }
}

// any click outside popup closes the whole chain
function windowPopupClickHandler(event) {
    closeAllActivePopups();
}

// keyboard navigation for the innermost active popup. Note that we only consume the keys we process
function popupKeyHandler(event) {
    let menu = peekTop(uiActivePopupMenus);
    if (!menu) return;

    switch (event.key) {
        case "Escape":
            closeAllActivePopups();
            break;
        case "ArrowDown":
            startKbdNav();
            moveMenuHighlight(menu, 1);
            break;
        case "ArrowUp":
            startKbdNav();
            moveMenuHighlight(menu, -1);
            break;
        case "ArrowRight": { // open submenu of highlighted item (no-op for items without submenu)
            startKbdNav();
            let mi = getMenuHighlight(menu);
            if (mi && firstChildWithClass(mi, "ui_popup_menu")) activateMenuItem(mi);
            break;
        }
        case "ArrowLeft": // close innermost submenu (no-op for top level popup)
            startKbdNav();
            closeTopSubmenu();
            break;
        case "Enter": {
            let mi = getMenuHighlight(menu);
            if (mi) activateMenuItem(mi);
            break;
        }
        default:
            return; // not for us
    }

    event.preventDefault();
    event.stopPropagation();
}

// the (direct) menuitems of a popup that can be selected - this skips separators and disabled items
function selectableMenuItems(menu) {
    return Array.from(menu.children).filter( c => c.classList.contains("ui_menuitem") && !c.classList.contains("disabled"));
}

function getMenuHighlight(menu) {
    return Array.from(menu.children).find( c => c.classList.contains("highlighted"));
}

function setMenuHighlight(menu, mi) {
    for (const c of menu.children) c.classList.remove("highlighted");
    if (mi) mi.classList.add("highlighted");
}

// move highlight up (dir < 0) or down (dir > 0) with wrap-around. If there is no highlight yet we start at the checked
// item (e.g. current choice), or the first/last item
function moveMenuHighlight(menu, dir) {
    let items = selectableMenuItems(menu);
    if (items.length == 0) return;

    let cur = getMenuHighlight(menu);
    let idx = items.indexOf(cur);
    if (idx < 0) {
        let checked = items.findIndex( c => c.classList.contains("checked"));
        idx = (checked >= 0) ? checked : (dir > 0 ? 0 : items.length - 1);
    } else {
        idx = (idx + dir + items.length) % items.length;
    }

    let mi = items[idx];
    setMenuHighlight(menu, mi);
    mi.scrollIntoView({ block: "nearest" });
}

// trigger the highlighted menuitem as if it was clicked. Items with a submenu open it (and highlight its first item)
function activateMenuItem(mi) {
    let sub = firstChildWithClass(mi, "ui_popup_menu");
    if (sub) {
        if (peekTop(uiActivePopupMenus) !== sub) menuItemHandler({ target: mi });
        moveMenuHighlight(sub, 1);
    } else {
        mi.click(); // this runs the click handlers which close all popups
    }
}

function closeAllActivePopups() {
    for (let p of uiActivePopupMenus) {
        p.style.visibility = "hidden";
    }
    uiActivePopupMenus = [];
    document.body.classList.remove(KBD_NAV_CLS);
}

// close the innermost submenu (if there is one). The highlight stays on the parent menuitem
function closeTopSubmenu() {
    if (uiActivePopupMenus.length > 1) {
        let sub = uiActivePopupMenus.pop();
        sub.style.visibility = "hidden";
        setMenuHighlight(sub, null);
    }
}

function startKbdNav() {
    document.body.classList.add(KBD_NAV_CLS);
}

function isKbdNav() {
    return document.body.classList.contains(KBD_NAV_CLS);
}

// a real mouse move ends keyboard navigation and applies the hover behavior to the menuitem under the pointer (mouseenter
// events are ignored during keyboard navigation and precede mousemove events). Note that browsers might send synthetic
// mouse events without position change (e.g. after scrolling), which we ignore
function popupMouseMoveHandler(event) {
    let moved = (event.clientX != lastMousePos.x || event.clientY != lastMousePos.y);
    lastMousePos.x = event.clientX;
    lastMousePos.y = event.clientY;

    if (moved && isKbdNav()) {
        document.body.classList.remove(KBD_NAV_CLS);

        let mi = event.target.closest ? event.target.closest("div.ui_menuitem") : null;
        if (mi && mi.parentNode) {
            if (mi._uiHoverHandler) mi._uiHoverHandler({ target: mi }); // highlight and (possibly) open/close submenus
            else setMenuHighlight(mi.parentNode, mi);
        }
    }
}

function menuItemHandler(event) {
    let mi = event.target;
    let sub = firstChildWithClass(mi, "ui_popup_menu");
    let currentTop = peekTop(uiActivePopupMenus);

    if (mi.parentNode) setMenuHighlight(mi.parentNode, mi); // keyboard navigation continues from here

    if (currentTop !== mi.parentNode) {
        uiActivePopupMenus.pop();
        currentTop.style.visibility = "hidden";
    }

    if (sub) {
        // compute position in viewport coordinates (to the right of the menu item if there is space, otherwise to the left)
        let rect = mi.getBoundingClientRect();
        let w = sub.offsetWidth;  // includes border (visibility:hidden still has layout)
        let h = sub.offsetHeight;
        let x = (rect.right + w <= window.innerWidth) ? rect.right : rect.left - w;
        let y = (rect.top + h <= window.innerHeight) ? rect.top : rect.bottom - h;

        // style.left/top are relative to the containing block, which is the enclosing (absolute positioned) popup
        setPopupPosition( sub, mi.parentNode, x, y);
        sub.style.visibility = "visible";

        uiActivePopupMenus.push(sub);
    }
}

// set the position of an absolute positioned popup from viewport coordinates x,y. Note that style.left/top are relative
// to the padding box of the containing block, i.e. we have to subtract its viewport position and border widths
function setPopupPosition (popup, containingBlock, x, y) {
    x = Math.max(0, x);
    y = Math.max(0, y);

    if (containingBlock) {
        let cr = containingBlock.getBoundingClientRect();
        x -= cr.left + containingBlock.clientLeft;
        y -= cr.top + containingBlock.clientTop;
    }

    popup.style.left = x + "px";
    popup.style.top = y + "px";
}

export function popupMenu(event, o) {
    event.preventDefault();
    let popup = getPopupMenu(o);
    if (popup) {
        // make sure we show the whole popup - this has to be computed in viewport coordinates
        let w = popup.offsetWidth;  // includes border (visibility:hidden still has layout)
        let h = popup.offsetHeight;
        let x = Math.min( event.clientX, window.innerWidth - w);
        let y = Math.min( event.clientY, window.innerHeight - h);

        // style.left/top are relative to the containing block, which is the enclosing (absolute positioned) window
        setPopupPosition( popup, nearestParentWithClass(event.target, "ui_window"), x, y);
        setMenuHighlight( popup, null); // keyboard navigation starts fresh
        popup.style.visibility = "visible";

        uiActivePopupMenus.push(popup);
    }
}
main.exportFuncToMain(popupMenu);


export function getPopupMenu(o) {
    let e = elementOf(o);
    if (e) {
        let eCls = e.classList;
        if (eCls.contains("ui_popup_menu")) return e;
        else if (eCls.contains("ui_popup_menu_item")) return e.parentNode;
    }

    throw "not a menu";
}

export function getMenuItem(o) {
    let e = elementOf(o);
    if (e) {
        let eCls = e.classList;
        if (eCls.contains("ui_menuitem")) return e;
    }
    throw "not a menuitem";
}

export function isMenuItemDisabled(o) {
    let e = getMenuItem(o);
    if (e) {
        return e.classList.contains("disabled");
    }
    throw "not a menuitem";
}

export function setMenuItemDisabled(o, isDisabled = true) {
    let e = getMenuItem(o);
    if (e) {
        // the click handler (see createMenuItem) and keyboard navigation check the "disabled" class
        if (isDisabled) {
            e.classList.add("disabled");
            e.classList.remove("highlighted");
        } else {
            e.classList.remove("disabled");
        }
    }
}

export function toggleMenuItemCheck(event) {
    let mi = event.target;
    if (mi && mi.classList.contains("ui_menuitem")) {
        return toggleClass(mi, "checked");
    } else {
        throw "not a menuitem";
    }
}

//--- color

export function createColorBox(clrSpec) {
    let e = createElement("DIV", "ui_color_box");
    e.style.backgroundColor = clrSpec;
    return e;
}

export function createColorInput(initClr, size, action) {
    let e = document.createElement("input");
    e.type = "color";
    e.setAttribute("value", initClr);
    e.style.width = size;
    e.style.height = size;
    e.style.backgroundColor = initClr;
    //e.onchange = action;
    e.oninput = action;
    return e;
}

//--- progress bars (simple nested DIVs)

export function createProgressBar (percent0=0, percent1=0) {
    let e = createElement("DIV", "ui_progress_bar");
    e._uiP0 = Math.round(percent0);
    e._uiP1 = Math.round(percent1);
    addProgressBarComponents(e);
    return e;
}

function addProgressBarComponents (e) {
    let e0 = createElement("DIV", "ui_progress_0");
    let p0 = e._uiP0;
    e0.style.width = `${e._uiP0}%`;
    e.appendChild(e0);

    let e1 = createElement("DIV", "ui_progress_1");
    e1.style.width = `${e._uiP1}%`;
    e0.appendChild(e1);
}

export function ProgressBar (eid,percent0=0,percent1=0) {
    let e = createProgressBar(percent0,percent1);
    if (eid) e.id = eid;
    return e;
}

function initializeProgressBar(e) {
    if (hasNoChildElements(e)) {
        addProgressBarComponents(e);
    }
}
registerUiClassInitializer("ui_progress_bar", initializeProgressBar);

export function setProgress2Bar (o, percent0=0, percent1=0) {
    let e = getProgressBar(o);
    if (e) {
        e._uiP0 = Math.round(percent0);
        e._uiP1 = Math.round(percent1);

        let p0 = e.firstElementChild;
        if (p0) {
            p0.style.width = `${e._uiP0}%`;
            let p1 = p0.firstElementChild;
            if (p1) p1.style.width = `${e._uiP1}%`;
        }
    }
}

export function getProgressBar(o) {
    let e = elementOf(o);
    if (e && e.tagName == "DIV") {
        if (e.classList.contains("ui_progress_bar")) return e;
        else if (e.classList.contains("ui_progress_0")) return e.parentElement;
        else if (e.classList.contains("ui_progress_1")) return e.parentElement.parentElement;
    }
    throw "not a progress bar";
}

//--- common panels

// note the layer visibility checkbox in the panel header is added by odin_cesium.initLayerPanel(windowId, config, showAction)
export function LayerPanel (windowId, isExpanded=false) {
    return Panel("layer", isExpanded, `${windowId}.layer`)(
        VarText( null, `${windowId}.layer-descr`)
    )
}

//--- images & ImageViewerWindow

export function createImage(src, placeholder, w, h) {
    let e = document.createElement("img");
    e.src = src;
    if (placeholder) e.alt = placeholder;
    if (w) e.width = w;
    if (h) e.height = h;
    return e;
}


//--- spacers

export function HorizontalSpacer (minWidth=2, maxWidth=undefined) {
    let e = createElement("DIV", "spacer");
    if (typeof minWidth === 'number') minWidth += "rem";
    if (maxWidth && typeof maxWidth === 'number') maxWidth += "rem";

    e.style.minWidth = minWidth;
    if (maxWidth) {
        e.style.maxWidth = maxWidth;
    }
    return e;
}

export function VerticalSpacer (minHeightInRem=2, maxHeightInRem=undefined) {
    let e = createElement("DIV", "spacer");
    e.style.minHeight = minHeightInRem + "rem";
    if (maxHeightInRem) {
        e.style.maxHeight = maxHeightInRem + "rem";
    }
    return e;
}

//--- general event processing

export function stopAllOtherProcessing(event) {
    event.stopImmediatePropagation();
    event.stopPropagation();
    event.preventDefault();
}

export function isShowing(e) {
    if ((e.offsetParent === null) /*|| (e.getClientRects().length == 0)*/ ) return false; // shortcut
    let style = window.getComputedStyle(e);
    if (style.visibility !== 'visible' || style.display === 'none') return false;

    e = e.parentElement;
    while (e) {
        style = window.getComputedStyle(e);
        if (style.visibility !== 'visible' || style.display === 'none') return false;

        // we could also check for style.maxHeight == 0
        if (e.classList.contains('collapsed')) return false;
        e = e.parentElement;
    }

    return true;
}

//--- general utility functions

export function elementOf(o) {
    if (typeof o === 'string' || o instanceof String) {
        return document.getElementById(o);
    } else if (o instanceof HTMLElement) {
        return o;
    } else {
        let tgt = o.target;
        if (tgt && tgt instanceof HTMLElement) return tgt;

        return undefined;
    }
}

function swapClass(element, oldCls, newCls) {
    element.classList.remove(oldCls);
    element.classList.add(newCls);
}

function toggleClass(element, cls) {
    if (element.classList.contains(cls)) {
        element.classList.remove(cls);
        return false;
    } else {
        element.classList.add(cls);
        return true;
    }
}

function addClass(element, cls) {
    if (!element.classList.contains(cls)) element.classList.add(cls);
}

function removeClass(element, cls) {
    element.classList.remove(cls);
}

function containsClass(element, cls) {
    return element.classList.contains(cls);
}

function getUiClass (e) {
    for (let c of e.classList) {
        if (c.startsWith("ui_")) return c;
    }
    return null;
}

function containsAnyClass(element, ...cls) {
    let cl = element.classList;
    for (c of cls) {
        if (cl.contains(c)) return true;
    }
    return false;
}

function setStyle (e, opts) {
    if (opts.color) e.style.color = opts.color;
    if (opts.background) e.style.background = opts.background;
    if (opts.border) e.style.border = opts.border;
    if (opts.left) e.style.left = numStyleValue( opts.left, "px");
    if (opts.top) e.style.top = numStyleValue( opts.top, "px");
    if (opts.right) e.style.right = numStyleValue( opts.right, "px");
    if (opts.bottom) e.style.bottom = numStyleValue( opts.bottom, "px");
    if (opts.width) e.style.width = numStyleValue(opts.width, "px");
    if (opts.height) e.style.height = numStyleValue(opts.height, "px");
}

function numStyleValue (v, suffix) {
    if (typeof v === 'number') return v +suffix;
    else return v;
}

function setWidthStyle (e, minWidth=null, maxWidth=null) {
    let style = e.getAttribute("style");
    if (!style) style = "";

    if (maxWidth) style += `max-width:${maxWidth};`;
    if (minWidth) style += `min-width:${minWidth};`;

    if (style.length > 0) e.setAttribute("style", style);
}

function setHeightStyle (e, minHeight=null, maxHeight=null) {
    let style = e.getAttribute("style");
    if (!style) style = "";

    if (maxHeight) style += `max-height:${maxHeight};`;
    if (minHeight) style += `min-height:${minHeight};`;
    if (style.length > 0) e.setAttribute("style", style);
}

function setAlignment(e, attrs) {
    if (attrs.includes("alignLeft")) {
        addClass(e, "align_left");
    } else if (attrs.includes("alignRight")) {
        addClass(e, "align_right");
    } else if (attrs.includes("alignCenter")) {
        addClass(e, "align_center");
    }
}

export function getRootVar(varName, defaultValue = undefined) {
    let v = getComputedStyle(document.documentElement).getPropertyValue(varName);
    if (v) return v;
    else return defaultValue;
}

function rootVarInt(varName, defaultValue = 0) {
    let v = getComputedStyle(document.documentElement).getPropertyValue(varName);
    if (v) {
        return parseInt(v, 10);
    } else {
        return defaultValue;
    }
}

function rootVarFloat(varName, defaultValue = 0.0) {
    let v = getComputedStyle(document.documentElement).getPropertyValue(varName);
    if (v) {
        return parseFloat(v);
    } else {
        return defaultValue;
    }
}

function dataAttrValue(element, varName, defaultValue = "") {
    let data = element.dataset;
    if (data) {
        let v = data[varName];
        if (v) return v;
    }
    return defaultValue;
}

function intDataAttrValue(element, varName, defaultValue = 0) {
    let data = element.dataset;
    if (data) {
        let v = data[varName];
        if (v) return parseInt(v);
    }
    return defaultValue;
}

function nearestElementWithClass(e, cls) {
    while (e) {
        if (e.classList.contains(cls)) return e;
        e = e.parentElement;
    }
    return undefined;
}

export function nearestParentWithClass(e, cls) {
    return nearestElementWithClass(e.parentElement, cls);
}

function getChildren(e){
    let list = Array(e.childElementCount);
    for (let i=0; i<e.childElementCount; i++) list[i] = e.children[i];
    return list;
}

function getDocumentElementsByClassName(cls) {
    let res = document.getElementsByClassName(cls);
    let list = Array(res.length);
    for (let i=0; i<res.length; i++) list[i] = res.item(i);
    return list;
}

function childIndexOf(element) {
    var i = -1;
    var e = element;
    while (e != null) {
        e = e.previousElementSibling;
        i++;
    }
    return i;
}

function firstChildWithClass(element, cls) {
    var c = element.firstChild;
    while (c) {
        if (c instanceof HTMLElement && c.classList.contains(cls)) {
            return c;
        }
        c = c.nextElementSibling;
    }
    return undefined;
}

function findChildWithId (e, id) {
    if (e.id == id) return e;

    var ce = e.firstChild;
    while (ce) {
        let ee = findChildWithId(ce, id);
        if (ee) return ee;

        ce = ce.nextElementSibling;
    }

    return null;
}

function nthChildOf(element, n) {
    if (n >= element.childNodes.length) return null;

    var i = 0;
    var c = element.firstChild;
    while (c) {
        if (c instanceof HTMLElement) {
            if (i == n) return c;
            i++;
        }
        c = c.nextElementSibling;
    }
    return null;
}

function indexOfElement (e) {
    let idx = 0;
    while (e.previousElementSibling) {
        idx++;
        e = e.previousElementSibling;
    }

    return idx;
}

function removeLastNchildrenOf(element, n) {
    let i = 0;
    while (i < n && element.firstChild) {
        let le = element.lastElementChild;
        element.removeChild(le);
        i++;
    }
}

function removeChildrenOf(element, keepFilter = undefined) {
    let keepers = [];

    while (element.firstElementChild) {
        let le = element.lastElementChild;
        if (keepFilter && keepFilter(le)) keepers.push(le);
        element.removeChild(le);
    }

    if (keepers.length > 0) {
        for (e of keepers.reverse()) {
            element.appendChild(e);
        }
    }
}

function isDisabled(e) {
    return containsClass(e, "disabled");
}

function setDisabled(e, isDisabled) {
    if (isDisabled) addClass(e, "disabled");
    else removeClass(e, "disabled");
}

export function stopEventPropagation(event) {
    if (event) event.stopPropagation();
}

function peekTop(array) {
    let len = array.length;
    return (len > 0) ? array[len - 1] : undefined;
}

function hasNoChildElements(element) {
    return element.children.length == 0;
}

export function createElement(tagName, clsList = undefined, txtContent = undefined) {
    let e = document.createElement(tagName);
    if (clsList) e.classList = clsList;
    if (txtContent !== undefined) e.innerText = txtContent;
    return e;
}

function moveChildElements(oldParent, newParent) {
    while (oldParent.firstElementChild){
        newParent.appendChild(oldParent.firstElementChild);
    }
}

function hoistChildElement(e) {
    let parent = e.parentElement;
    if (parent.nextElementSibling) {
        parent.parentElement.insertBefore(e, parent.nextElementSibling);
    } else {
        parent.parentElement.appendChild(e);
    }
}

function createDate(dateSpec) {
    if (dateSpec) {
        if (typeof dateSpec === "string") {
            if (dateSpec == "now") return new Date(Date.now());
            else return new Date(Date.parse(dateSpec));
        } else if (typeof dateSpec === "number") {
            return new Date(dateSpec); // epoch millis
        }
    }
    return undefined;
}

function hasBorderedParent(e) {
    let p = e.parentElement;
    if (p) {
        let cl = p.classList;
        return (cl.contains('ui_container') && cl.contains('bordered'));
    }
    return false;
}

function parentDataSet(e) {
    let p = e.parentElement;
    return (p) ? p.dataset : undefined;
    _
}

function inheritableData(e, key) {
    do {
        let v = e.dataset[key];
        if (v) return v;
        e = e.parentElement;
    } while (e);
}

function parseIntOr(s, defaultValue) {
    if (s && s.length > 0) return parseInt(s);
    else return defaultValue;
}

function parseNumber(s, defaultValue) {
    if (s && s.length > 0) {
        if (s.includes('.')) return parseFloat(s);
        else return parseInt(s);
    } else {
        return defaultValue;
    }
}

function hasDimensions(e) {
    return (e.getBoundingClientRect().width > 0);
}

function formattedNum(v, fmt) {
    return fmt ? fmt.format(v) : v.toString();
}

function consumeEvent(event) {
    event.preventDefault();
    event.stopPropagation();
}

export function positionRight(e, len) {
    e.style.position = 'absolute';
    e.style.right = len;
    e.style.display = 'inline-block';
}

function getItemLabel (item) {
    if (item.label) return util.evalProperty(item.label);
    else if (item.name) return util.evalProperty(item.name);
    else if (item.id) return util.evalProperty(item.id);
    else return item.toString();
}

export function setElementColors (e, clr, backClr) {
    if (e) {
        e.style.color = clr;
        e.style.backgroundColor = backClr;
    }
}

export function resetElementColors(e) {
    if (e) {
        e.style.color = null;
        e.style.backgroundColor = null;
    }
}

export function initElem (e, initFunc) {
    if (e) {
        initFunc(e);
        return e;
    }
}

export function beep(duration = 200, frequency = 440, volume = 0.1) {
    // Create the audio context
    const audioCtx = new (window.AudioContext || window.webkitAudioContext)();

    // Create an oscillator and gain (volume) node
    const oscillator = audioCtx.createOscillator();
    const gainNode = audioCtx.createGain();

    // Connect the nodes
    oscillator.connect(gainNode);
    gainNode.connect(audioCtx.destination);

    // Configure options
    gainNode.gain.setValueAtTime(volume, audioCtx.currentTime);
    oscillator.frequency.setValueAtTime(frequency, audioCtx.currentTime);
    oscillator.type = 'sine'; // Options: 'sine', 'square', 'sawtooth', 'triangle'

    // Start and stop the beep
    oscillator.start(audioCtx.currentTime);
    oscillator.stop(audioCtx.currentTime + (duration / 1000));
}

// workaround for browser animation rendering bug that makes elements disappear
// when setting styles after an animation has ended. This applies to Chrome, Safari and Firefox rendering engines
function safelyApplyStylesPostAnimation(animation, element, styles) {
  if (!animation || !element) return;

  animation.finished
    .then(() => {
      // instantly unbind the animation timeline layer from the element
      animation.cancel();

      // defer style mutation to the browser's next official paint frame
      requestAnimationFrame(() => {
        Object.assign(element.style, styles);
      });
    })
    .catch((error) => {
      console.warn("Animation was interrupted or failed to finish:", error);
    });
}
