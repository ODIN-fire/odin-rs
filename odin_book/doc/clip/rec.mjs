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

// browser driving and screen recording helpers for ODIN demo clips, using the Chrome DevTools Protocol (CDP).
// Requires node >= 22 (built-in WebSocket and fetch), Google Chrome and ffmpeg (with libx264).
// This is generic - application specific clip scripts provide the element finders and the action sequence

import { spawn } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

export const sleep = ms => new Promise(r => setTimeout(r, ms));

const CHROME = process.env.CHROME || "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";

async function isDebugPortOpen (port) {
    try { await fetch(`http://127.0.0.1:${port}/json/version`); return true; } catch { return false; }
}

/// use a running Chrome with remote debugging on `port`, or launch a headless one (with GPU rendering and a temporary
/// profile). Returns a function that terminates the browser if we launched it
export async function launchChrome (port=9229) {
    if (await isDebugPortOpen(port)) return async () => {};

    const profile = mkdtempSync( join( tmpdir(), "odin_clip_chrome-"));
    const proc = spawn( CHROME, [ "--headless=new", `--remote-debugging-port=${port}`, `--user-data-dir=${profile}`,
        "--hide-scrollbars", "--enable-gpu", "--ignore-gpu-blocklist", "--use-angle=metal", "about:blank"], { stdio: "ignore" });
    for (let i=0; i<60 && !await isDebugPortOpen(port); i++) await sleep(500);
    if (!await isDebugPortOpen(port)) { proc.kill(); throw new Error(`failed to launch ${CHROME}`); }

    return async () => { proc.kill(); await sleep(1000); rmSync( profile, { recursive: true, force: true }); };
}

/// close all page tabs (to start without other connections to the server)
export async function closeAllPages (port=9229) {
    for (const t of await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()) {
        if (t.type == "page") await fetch(`http://127.0.0.1:${port}/json/close/${t.id}`);
    }
}

/// connect to the first page with the given url, or open a new one if there is none or `reuse` is false
export async function attach (port, url, reuse=true) {
    let tabs = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
    let t = reuse ? tabs.find( t => t.type == "page" && t.url.startsWith(url)) : undefined;
    if (!t) t = await (await fetch(`http://127.0.0.1:${port}/json/new?${url}`, {method:"PUT"})).json();
    const ws = new WebSocket(t.webSocketDebuggerUrl); let id = 0; const pend = new Map(); const handlers = new Map();
    ws.onmessage = m => { const d = JSON.parse(m.data);
        if (d.id && pend.has(d.id)) { const p = pend.get(d.id); pend.delete(d.id); d.error ? p.rej(new Error(JSON.stringify(d.error))) : p.res(d.result); }
        else if (d.method && handlers.has(d.method)) handlers.get(d.method).forEach(h => h(d.params)); };
    await new Promise(r => ws.onopen = r);
    const send = (method, params={}) => new Promise((res, rej) => { pend.set(++id, {res, rej}); ws.send(JSON.stringify({id, method, params})); });
    const on = (m, h) => { if (!handlers.has(m)) handlers.set(m, []); handlers.get(m).push(h); };
    const ev = async (expr) => { const r = await send("Runtime.evaluate", {expression: expr, awaitPromise: true, returnByValue: true});
        if (r.exceptionDetails) throw new Error("eval: " + (r.exceptionDetails.exception?.description || r.exceptionDetails.text)); return r.result.value; };
    return new Page( send, on, ev, ws);
}

const OVERLAY = `(()=>{
  for (const id of ["__rec_style", "__rec_cursor", "__rec_caption", "__rec_title"]) document.getElementById(id)?.remove();
  const st = document.createElement("style"); st.id = "__rec_style";
  st.textContent = \`
   #__rec_cursor { position:fixed; left:0; top:0; width:44px; height:44px; z-index:2147483647; pointer-events:none;
      transform: translate(-6px,-3px); filter: drop-shadow(2px 3px 3px rgba(0,0,0,0.6)); }
   .__rec_ripple { position:fixed; z-index:2147483646; pointer-events:none; width:16px; height:16px; margin:-8px 0 0 -8px;
      border-radius:50%; border:4px solid #ffd000; background: rgba(255,208,0,0.35); animation: __rec_rp 0.6s ease-out forwards; }
   @keyframes __rec_rp { from { transform: scale(1); opacity:1 } to { transform: scale(4.5); opacity:0 } }
   #__rec_caption { position:fixed; left:1065px; bottom:48px; transform:translateX(-50%); z-index:2147483645; pointer-events:none;
      max-width: 1050px; width: max-content; padding: 14px 26px; border-radius: 10px; background: rgba(10,14,24,0.42); color:#fff; text-shadow: 0 1px 3px rgba(0,0,0,0.9);
      font: 500 26px/1.35 "Helvetica Neue", Helvetica, Arial, sans-serif; text-align:center; opacity:0; transition: opacity 0.6s; }
   #__rec_caption.show { opacity:1 }
   #__rec_caption small { display:block; font-size:19px; font-weight:400; color:#c8d4e8; margin-top:4px }
   #__rec_title { position:fixed; inset:0; z-index:2147483644; pointer-events:none; display:flex; flex-direction:column;
      align-items:center; justify-content:center; background: rgba(5,8,16,0.82); color:#fff; opacity:0; transition: opacity 0.8s;
      font: 600 54px "Helvetica Neue", Helvetica, Arial, sans-serif; }
   #__rec_title.show { opacity:1 }
   #__rec_title div { font-size:28px; font-weight:400; color:#c8d4e8; margin-top:16px }
  \`;
  document.head.appendChild(st);
  const c = document.createElement("div"); c.id = "__rec_cursor";
  c.innerHTML = '<svg viewBox="0 0 24 24" width="44" height="44"><path d="M3 2 L3 20 L8 15.5 L11.5 22.5 L14.5 21 L11 14 L18 14 Z" fill="#ffd000" stroke="#000" stroke-width="1.4" stroke-linejoin="round"/></svg>';
  c.style.display = "none";
  document.body.appendChild(c);
  const cap = document.createElement("div"); cap.id = "__rec_caption"; document.body.appendChild(cap);
  const ttl = document.createElement("div"); ttl.id = "__rec_title"; document.body.appendChild(ttl);
  window.__rec = {
    x: 0, y: 0,
    show (x,y) { this.x=x; this.y=y; c.style.left=x+"px"; c.style.top=y+"px"; c.style.display="block"; },
    hide () { c.style.display="none"; },
    set (x,y) { this.x=x; this.y=y; c.style.left=x+"px"; c.style.top=y+"px"; },
    ripple (x,y) { const r=document.createElement("div"); r.className="__rec_ripple"; r.style.left=x+"px"; r.style.top=y+"px";
       document.body.appendChild(r); setTimeout(()=>r.remove(), 700); },
    caption (html) { if (html) { cap.innerHTML = html; cap.classList.add("show"); } else cap.classList.remove("show"); },
    title (html) { if (html) { ttl.innerHTML = html; ttl.classList.add("show"); } else ttl.classList.remove("show"); }
  };
})()`;

export class Page {
    constructor (send, on, ev, ws) { this.send = send; this.on = on; this.ev = ev; this.ws = ws; this.x = 825; this.y = 550; }
    close () { this.ws.close(); }

    // inner window size in CSS pixels. A pixelRatio > 1 makes the page (and Cesium) render at higher resolution, which the
    // screencast scales down to the CSS size (i.e. supersampling, giving smoother lines and text)
    async setSize (w, h, pixelRatio=2) { await this.send("Emulation.setDeviceMetricsOverride", {width: w, height: h, deviceScaleFactor: pixelRatio, mobile: false}); }
    async overlay () { await this.ev(OVERLAY); }
    async caption (html) { await this.ev(`__rec.caption(${JSON.stringify(html || "")})`); }
    async title (html) { await this.ev(`__rec.title(${JSON.stringify(html || "")})`); }
    async showCursor () { await this.ev(`__rec.show(${this.x},${this.y})`); }
    async hideCursor () { await this.ev(`__rec.hide()`); }

    async mouse (type, x, y, extra={}) {
        await this.send("Input.dispatchMouseEvent", { type, x, y, button: extra.button || "none", buttons: extra.buttons || 0, clickCount: extra.clickCount || 0, modifiers: extra.modifiers || 0 });
    }

    // move the (overlay) cursor along an eased path, dispatching real mouse moves
    async moveTo (x, y, ms=700, buttons=0) {
        const x0 = this.x, y0 = this.y, t0 = Date.now();
        if (Math.hypot(x-x0, y-y0) < 2) ms = 50;
        while (true) {
            let f = Math.min(1, (Date.now() - t0) / ms);
            let e = f < 0.5 ? 2*f*f : 1 - Math.pow(-2*f + 2, 2)/2;
            let px = x0 + (x - x0)*e, py = y0 + (y - y0)*e;
            await this.ev(`__rec.set(${px},${py})`);
            await this.mouse("mouseMoved", px, py, buttons ? { button: "left", buttons } : {});
            if (f >= 1) break;
            await sleep(16);
        }
        this.x = x; this.y = y;
    }

    async click (x, y, ms=700, clickCount=1) {
        if (x !== undefined) await this.moveTo(x, y, ms);
        await sleep(120);
        await this.ev(`__rec.ripple(${this.x},${this.y})`);
        for (let i=1; i<=clickCount; i++) {
            await this.mouse("mousePressed", this.x, this.y, { button: "left", buttons: 1, clickCount: i });
            await sleep(40);
            await this.mouse("mouseReleased", this.x, this.y, { button: "left", buttons: 0, clickCount: i });
            if (i < clickCount) await sleep(80);
        }
        await sleep(250);
    }
    async dblclick (x, y, ms=700) { await this.click(x, y, ms, 2); }

    async drag (x, y, ms=1500) {
        await this.mouse("mousePressed", this.x, this.y, { button: "left", buttons: 1, clickCount: 1 });
        await this.moveTo(x, y, ms, 1);
        await this.mouse("mouseReleased", this.x, this.y, { button: "left", buttons: 0, clickCount: 1 });
    }

    async key (code, key, modifiers=0) {
        await this.send("Input.dispatchKeyEvent", { type: "rawKeyDown", code, key, modifiers, windowsVirtualKeyCode: key.length == 1 ? key.toUpperCase().charCodeAt(0) : 0 });
        await this.send("Input.dispatchKeyEvent", { type: "keyUp", code, key, modifiers });
    }
    async type (text, delay=90) {
        for (const ch of text) { await this.send("Input.dispatchKeyEvent", { type: "keyDown", key: ch, text: ch });
                                 await this.send("Input.dispatchKeyEvent", { type: "keyUp", key: ch }); await sleep(delay); }
    }
    async enter () {
        await this.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, text: "\r" });
        await this.send("Input.dispatchKeyEvent", { type: "keyUp", key: "Enter", code: "Enter", windowsVirtualKeyCode: 13 });
    }

    // center of the element returned by a JS expression (null if not found / not visible)
    async pos (expr) {
        return await this.ev(`(()=>{ const e = (${expr}); if (!e) return null; const r = e.getBoundingClientRect();
            if (r.width == 0 && r.height == 0) return null; return { x: r.x + r.width/2, y: r.y + r.height/2, w: r.width, h: r.height }; })()`);
    }
    async clickOn (expr, ms=700, clickCount=1) {
        const p = await this.pos(expr);
        if (!p) throw new Error("element not found: " + expr);
        await this.click(p.x, p.y, ms, clickCount);
        return p;
    }

    async waitFor (expr, timeoutMs=30000, pollMs=250) {
        const t0 = Date.now();
        while (Date.now() - t0 < timeoutMs) { const v = await this.ev(expr); if (v) return v; await sleep(pollMs); }
        return false;
    }
}

// H.264 output in limited range BT.709 (what browsers and players assume for HD video). Our frames are full range sRGB
const COLOR_ARGS = ["-pix_fmt", "yuv420p", "-color_range", "tv", "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709"];

/// convert a recording into a smaller web version
export function encodeWeb (inFile, outFile, crf=23) {
    return new Promise( (resolve, reject) => {
        const ff = spawn("ffmpeg", ["-y", "-loglevel", "error", "-i", inFile, "-c:v", "libx264", "-preset", "slow", "-crf", String(crf),
                                    ...COLOR_ARGS, "-movflags", "+faststart", outFile], { stdio: "inherit" });
        ff.on("close", code => code == 0 ? resolve() : reject(new Error(`ffmpeg failed: ${code}`)));
    });
}

// screencast recorder: frames arrive whenever the page changes, we write a constant frame rate stream to ffmpeg.
// Paused periods (e.g. waiting for live data updates) are cut from the recording.
// Frames are PNG by default (lossless - JPEG frames add artifacts around thin colored lines and small text). Note the
// screencast frame size is the CSS size of the page, independent of its device pixel ratio
export class Recorder {
    constructor (page, outFile, fps=30, w=1650, h=1100, opts={}) { this.page = page; this.outFile = outFile; this.fps = fps; this.w = w; this.h = h;
        this.format = opts.format || "png"; this.crf = opts.crf ?? 16;
        this.last = null; this.n = 0; this.started = 0; this.timer = null; this.pausedAt = 0; }

    async start () {
        const codec = this.format == "png" ? "png" : "mjpeg";
        this.ff = spawn("ffmpeg", ["-y", "-loglevel", "error", "-f", "image2pipe", "-framerate", String(this.fps), "-c:v", codec, "-i", "-",
            "-vf", `scale=${this.w}:${this.h}:flags=lanczos:out_color_matrix=bt709:out_range=tv`,
            "-c:v", "libx264", "-preset", "slow", "-crf", String(this.crf), ...COLOR_ARGS,
            "-movflags", "+faststart", this.outFile], { stdio: ["pipe", "inherit", "inherit"] });
        this.done = new Promise(r => this.ff.on("close", r));
        this.page.on("Page.screencastFrame", p => {
            this.last = Buffer.from(p.data, "base64");
            this.page.send("Page.screencastFrameAck", { sessionId: p.sessionId }).catch(()=>{});
        });
        await this.page.send("Page.startScreencast", { format: this.format, ...(this.format == "jpeg" ? { quality: 95 } : {}),
                                                        maxWidth: this.w, maxHeight: this.h, everyNthFrame: 1 });
        // force an initial frame
        while (!this.last) { await this.page.ev("new Promise(r=>requestAnimationFrame(()=>r(1)))"); await sleep(50); }
        this.started = Date.now();
        this.timer = setInterval(() => this.pump(), 1000 / this.fps / 2);
    }
    pause () { if (!this.pausedAt) { this.pump(); this.pausedAt = Date.now(); } }
    resume () { if (this.pausedAt) { this.started += Date.now() - this.pausedAt; this.pausedAt = 0; } }
    pump () {
        if (this.pausedAt) return;
        const due = Math.floor((Date.now() - this.started) * this.fps / 1000);
        while (this.n < due) { this.ff.stdin.write(this.last); this.n++; }
    }
    elapsed () { return ((this.pausedAt || Date.now()) - this.started) / 1000; }
    async stop () {
        this.resume(); clearInterval(this.timer); this.pump();
        await this.page.send("Page.stopScreencast");
        this.ff.stdin.end(); await this.done;
        return this.n / this.fps;
    }
}
