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

// ODIN specific support for recording demo video clips of crate user interfaces (see odin_book "Video Clips").
// This builds on rec.mjs and provides:
//   - runClip(..) - command line, browser launch, scenario loading, (unrecorded) prep and recording phases
//   - Clip - captions, cut waits and animated interactions with odin_server/ui.js components and the Cesium camera
//   - in-page finders for ui.js elements (window.__odin) and Cesium camera helpers (window.__cam)
//
// Clip scripts only need to provide the crate specific action sequence, element finders that are not covered by
// __odin (e.g. columns of crate specific lists) and a scenario file with location/data specific values and captions.
// Expressions passed to Clip methods are JavaScript expressions that are evaluated in the page and return an element

import { parseArgs } from "node:util";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { attach, sleep, Recorder, launchChrome, closeAllPages, encodeWeb } from "./rec.mjs";

export { sleep };

/* #region in-page helpers ******************************************************************************************/

// ui.js element finders. Element ids are full ids (e.g. "nexrad.overview"), `wid` is the window id (e.g. "nexrad")
const ODIN_FINDERS = `(async()=>{
  const base = location.origin + location.pathname.replace(/[/]$/, "") + "/asset/";  // e.g. http://localhost:9009/nexrad/asset/
  const ui = await import( base + "odin_server/ui.js");
  const cesium = await import( base + "odin_cesium/odin_cesium.js");
  const byId = (id) => document.getElementById(id);
  const W = (wid) => byId(wid);
  const txt = e => (e.firstChild && e.firstChild.nodeType == 3 ? e.firstChild.textContent : e.textContent).trim();
  window.__ui = ui; window.__viewer = cesium.viewer;
  window.__odin = {
    icon: (name) => document.querySelector('.ui_icon[data-src$="/' + name + '"]'),   // e.g. "nexrad.svg"
    win: W,
    isWindowShown: (wid) => !!W(wid) && W(wid).classList.contains("show"),
    closeBtn: (wid) => W(wid).querySelector(".ui_close_button"),
    layerCb: (wid) => byId(wid + ".layer-header").querySelector(".ui_checkbox .ui_checkbox_button"),
    isLayerShown: (wid) => byId(wid + ".layer-header").querySelector(".ui_checkbox").classList.contains("checked"),
    cb: (id) => byId(id).querySelector(".ui_checkbox_button"),
    isChecked: (id) => byId(id).classList.contains("checked"),
    button: (wid, label) => [...W(wid).querySelectorAll("input.ui_button")].find( e => e.value == label),
    panelHeader: (wid, title) => [...W(wid).querySelectorAll(".ui_panel_header")].find( e => txt(e) == title),
    panelButton: (wid, title, label) => [...__odin.panelHeader(wid, title).nextElementSibling.querySelectorAll("input.ui_button")].find( e => e.value == label),
    isPanelExpanded: (wid, title) => __odin.panelHeader(wid, title).classList.contains("expanded"),
    expandPanel: (wid, title, expand) => { const h = __odin.panelHeader(wid, title); if (h.classList.contains("expanded") != expand) h.click(); return true; },
    tab: (wid, label) => [...W(wid).querySelectorAll(".ui_tab")].find( e => e.textContent.trim() == label),
    choice: (id) => byId(id),
    choiceItem: (id, label) => { const m = byId(id).parentElement.querySelector(".ui_popup_menu");
                                 return m && [...m.children].find( e => e.textContent.trim() == label); },
    selectChoice: (id, label) => { const items = ui.getChoice(id)._uiItems; ui.selectChoiceItemIndex(id, items.indexOf(label)); return true; },
    listRows: (id) => [...byId(id).querySelectorAll(".ui_list_item")],
    listRow: (id, col, text) => __odin.listRows(id).find( e => e.children[col] && e.children[col].textContent.trim() == text),
    rowCb: (row) => row && row.querySelector(".ui_checkbox .ui_checkbox_button"),
    isRowChecked: (row) => !!row && !!row.querySelector(".ui_checkbox.checked"),
    scrollRow: (row) => { row.scrollIntoView({ block: "nearest", behavior: "smooth" }); return true; },
    sliderThumb: (id) => document.querySelector('[data-id="' + id + '"] .ui_slider_thumb'),
    sliderTrack: (id) => document.querySelector('[data-id="' + id + '"] .ui_slider_track'),
    screenPos: (lon, lat, h=0) => { const c = __viewer.scene.cartesianToCanvasCoordinates( Cesium.Cartesian3.fromDegrees(lon, lat, h));
                                    const r = __viewer.canvas.getBoundingClientRect(); return c ? { x: c.x + r.x, y: c.y + r.y } : null; }
  };
  return true;
})()`;

// Cesium camera helpers. Boxes are {west,south,east,north} in degrees plus a top height in meters,
// views are {heading, pitch, rangeFactor} (degrees, camera distance in bounding sphere radii)
const CAMERA = `(()=>{
  const v = __viewer;
  const boxSphere = (b, top) => Cesium.BoundingSphere.fromPoints([
      Cesium.Cartesian3.fromDegrees(b.west, b.south, 0), Cesium.Cartesian3.fromDegrees(b.east, b.north, 0),
      Cesium.Cartesian3.fromDegrees(b.west, b.north, top), Cesium.Cartesian3.fromDegrees(b.east, b.south, top)]);
  const ease = f => f < 0.5 ? 2*f*f : 1 - Math.pow(-2*f + 2, 2)/2;
  window.__cam = {
    flyTo: (lon, lat, h, secs, heading=0, pitch=-90) => new Promise( r => v.camera.flyTo({ destination: Cesium.Cartesian3.fromDegrees(lon, lat, h),
        orientation: { heading: Cesium.Math.toRadians(heading), pitch: Cesium.Math.toRadians(pitch), roll: 0 }, duration: secs, complete: r, cancel: r })),
    flyBox: (b, top, view, secs) => new Promise( r => { const bs = boxSphere(b, top);
        v.camera.flyToBoundingSphere( bs, { offset: new Cesium.HeadingPitchRange( Cesium.Math.toRadians(view.heading), Cesium.Math.toRadians(view.pitch), bs.radius * view.rangeFactor),
                                            duration: secs, complete: r, cancel: r }); }),
    // orbit around the box center, starting at the current heading/pitch/range
    orbit: (b, top, degrees, secs) => new Promise( r => {
        const c = boxSphere(b, top).center;
        const range = Cesium.Cartesian3.distance( v.camera.positionWC, c);
        const h0 = v.camera.heading, pitch = v.camera.pitch, t0 = performance.now();
        const step = () => {
            const f = Math.min(1, (performance.now() - t0) / (secs*1000));
            v.camera.lookAt( c, new Cesium.HeadingPitchRange( h0 + Cesium.Math.toRadians(degrees) * ease(f), pitch, range));
            if (f < 1) requestAnimationFrame(step); else { v.camera.lookAtTransform( Cesium.Matrix4.IDENTITY); r(true); }
        };
        requestAnimationFrame(step);
    })
  };
  return true; })()`;

/* #endregion in-page helpers */

const js = (v) => JSON.stringify(v);
const bbox = (b) => js({ west: b.west, south: b.south, east: b.east, north: b.north });

/// a clip in progress: the page, the scenario and the recorder (once started)
export class Clip {
    constructor (page, scenario, args) {
        this.page = page; this.S = scenario; this.args = args; this.rec = undefined;
        this.mapSpot = scenario.mapSpot || { x: Math.round(scenario.width * 0.7), y: Math.round(scenario.height * 0.64) };
    }

    async install () {
        await this.page.overlay();
        await this.page.ev(ODIN_FINDERS);
        await this.page.ev(CAMERA);
    }

    //--- recording

    async startRecording () {
        this.rec = new Recorder( this.page, this.args.out, this.S.fps || 30, this.S.width, this.S.height, { format: this.S.frameFormat });
        await this.rec.start();
    }
    async stopRecording () {
        const secs = await this.rec.stop();
        this.rec = undefined;
        console.log(`recorded ${secs.toFixed(1)}s to ${this.args.out}`);
        if (this.args.web) { await encodeWeb( this.args.out, this.args.web); console.log(`web version: ${this.args.web}`); }
    }
    log (msg) { console.log(`${this.rec ? this.rec.elapsed().toFixed(1) + "s: " : ""}${msg}`); }

    /// full screen title card shown for `ms`
    async title (html, ms=4000) {
        await this.page.title(html);
        await sleep(ms);
        await this.page.title(null);
        await sleep(1000);
    }

    /// show a caption (a key of scenario.captions or HTML), optionally wait `ms`. null hides the caption
    async caption (keyOrHtml, ms=0) {
        const html = keyOrHtml && this.S.captions && this.S.captions[keyOrHtml] !== undefined ? this.S.captions[keyOrHtml] : keyOrHtml;
        await this.page.caption(html);
        if (ms) await sleep(ms);
    }

    /// wait for an in-page condition (expression) without recording the wait. `leadMs` is still recorded, `settleMs`
    /// is the (unrecorded) time we give the page to render after the condition became true. Returns the condition value
    async waitCut (expr, maxMs, leadMs=2000, settleMs=1500) {
        const t0 = Date.now();
        await sleep(leadMs);
        this.rec?.pause();
        const v = await this.page.waitFor(expr, maxMs, 500);
        await sleep(settleMs);
        this.rec?.resume();
        console.log(`  waited ${((Date.now()-t0)/1000).toFixed(0)}s (cut)`);
        return v;
    }

    /// wait until the value of an in-page expression changes (e.g. a list of time stamps), cut from the recording
    async waitChangeCut (expr, maxMs, leadMs=2000, settleMs=1500) {
        const v0 = await this.page.ev(expr);
        return this.waitCut(`(${expr}) != ${js(v0)}`, maxMs, leadMs, settleMs);
    }

    //--- interaction (with the overlay cursor)

    async click (expr, ms=700) { return this.page.clickOn(expr, ms); }
    async dblclick (expr, ms=700) { return this.page.clickOn(expr, ms, 2); }
    async clickAt (x, y, ms=700) { return this.page.click(x, y, ms); }
    async moveTo (x, y, ms=800) { return this.page.moveTo(x, y, ms); }
    async toMap (ms=800) { return this.page.moveTo(this.mapSpot.x, this.mapSpot.y, ms); }
    async showCursor () { return this.page.showCursor(); }
    async hideCursor () { return this.page.hideCursor(); }
    async type (text, delay=200) { return this.page.type(text, delay); }
    async enter () { return this.page.enter(); }
    async ev (expr) { return this.page.ev(expr); }
    async waitFor (expr, maxMs=30000, pollMs=300) { return this.page.waitFor(expr, maxMs, pollMs); }

    async openWindow (iconName, ms=1200) { await this.click(`__odin.icon(${js(iconName)})`, ms); }
    async closeWindow (wid) { await this.click(`__odin.closeBtn(${js(wid)})`); }
    async toggleLayer (wid) { await this.click(`__odin.layerCb(${js(wid)})`); }
    async toggleCheckBox (id) { await this.click(`__odin.cb(${js(id)})`); }
    async clickButton (wid, label) { await this.click(`__odin.button(${js(wid)}, ${js(label)})`); }
    async clickPanelButton (wid, panel, label) { await this.click(`__odin.panelButton(${js(wid)}, ${js(panel)}, ${js(label)})`); }
    async togglePanel (wid, title) { await this.click(`__odin.panelHeader(${js(wid)}, ${js(title)})`); }
    async selectTab (wid, label) { await this.click(`__odin.tab(${js(wid)}, ${js(label)})`); }

    /// open a Choice popup and click the item with the given label
    async choose (id, label) {
        await this.click(`__odin.choice(${js(id)})`);
        await sleep(900);
        await this.click(`__odin.choiceItem(${js(id)}, ${js(label)})`, 500);
    }

    /// drag a Slider thumb to a percentage of its track
    async slide (id, percent, ms=3000) {
        const thumb = await this.page.pos(`__odin.sliderThumb(${js(id)})`);
        const track = await this.page.pos(`__odin.sliderTrack(${js(id)})`);
        if (!thumb || !track) throw new Error(`slider not found: ${id}`);
        if (Math.hypot(this.page.x - thumb.x, this.page.y - thumb.y) > 3) { await this.page.moveTo(thumb.x, thumb.y, 900); await sleep(300); }
        await this.page.drag(track.x - track.w/2 + track.w * percent / 100, thumb.y, ms);
    }

    /// scroll a list row (expression) into view and double click it
    async dblclickRow (rowExpr, spot) {
        if (spot) await this.page.moveTo(spot.x, spot.y, 900);
        await this.ev(`__odin.scrollRow(${rowExpr})`);
        await sleep(1500);
        await this.dblclick(rowExpr);
    }

    /// two clicks on the map for a rectangle entry (e.g. after a "pick" button)
    async pickRect (b) {
        const c0 = await this.ev(`__odin.screenPos(${b.west}, ${b.north})`);
        const c1 = await this.ev(`__odin.screenPos(${b.east}, ${b.south})`);
        if (!c0 || !c1) throw new Error(`area not visible: ${bbox(b)}`);
        await this.page.click(c0.x, c0.y, 1200);
        await this.page.moveTo(c1.x, c1.y, 1500);
        await this.page.click(c1.x, c1.y, 200);
    }

    //--- camera

    async flyTo (view, secs=4) { await this.ev(`__cam.flyTo(${view.lon}, ${view.lat}, ${view.height}, ${secs}, ${view.heading ?? 0}, ${view.pitch ?? -90})`); }
    async flyBox (b, top, view, secs=4) { await this.ev(`__cam.flyBox(${bbox(b)}, ${top}, ${js(view)}, ${secs})`); }
    async orbit (b, top, degrees=360, secs=24) { await this.ev(`__cam.orbit(${bbox(b)}, ${top}, ${degrees}, ${secs})`); }
}

/// run a clip script:
///   node <clip>.mjs [--scenario <file.mjs>] [--url <page-url>] [--out <file.mp4>] [--web <file.mp4>] [--port <cdp-port>] [--skip-prep]
/// `opts`: { scenario: default scenario path, out: default output file, ready: in-page expression that is true once the
///           page is initialized, prep: async (clip)=>{..} (not recorded), record: async (clip)=>{..} }
/// The prep phase starts with a new page (other tabs are closed). The record phase gets the recorder started and
/// stopped around it. Scenarios provide at least { url, width, height, captions }
export async function runClip (opts) {
    const { values: args } = parseArgs({ options: {
        scenario: { type: "string", default: opts.scenario },
        url: { type: "string" },
        out: { type: "string", default: opts.out || "clip.mp4" },
        web: { type: "string" },
        port: { type: "string", default: "9229" },
        "skip-prep": { type: "boolean", default: false }
    }});
    const S = (await import( pathToFileURL( resolve( args.scenario)).href)).default;
    if (args.url) S.url = args.url;
    const port = Number(args.port);

    const stopChrome = await launchChrome(port);
    let page, clip;
    try {
        if (!args["skip-prep"]) await closeAllPages(port);
        page = await attach(port, S.url, !args["skip-prep"]);
        await page.setSize(S.width, S.height, S.pixelRatio ?? 2);
        if (!args["skip-prep"]) {
            if (opts.ready && !await page.waitFor(opts.ready, 60000)) throw new Error(`failed to load ${S.url}`);
            await sleep(4000); // let the page settle (initial data and imagery)
        }
        clip = new Clip(page, S, args);
        await clip.install();

        if (!args["skip-prep"] && opts.prep) {
            await opts.prep(clip);
            await clip.hideCursor();
            await sleep(1000);
        }

        await clip.startRecording();
        await opts.record(clip);
        await clip.caption(null);
        await clip.hideCursor();
        await sleep(1500);
        await clip.stopRecording();

    } finally {
        if (clip?.rec) await clip.rec.stop().catch(()=>{});
        if (page) page.close();
        await stopChrome();
    }
}
