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

// records the odin_nexrad gallery clip from a running server (see odin_nexrad.md "demo clip" and odin_book "Video Clips")
//
//   node nexrad_clip.mjs [--scenario <file.mjs>] [--url <page-url>] [--out <file.mp4>] [--web <file.mp4>] [--port <cdp-port>] [--skip-prep]
//
// Location/weather specific values and all captions are in the scenario file (default: sacramento_storm.mjs).
// All dependencies on the odin_nexrad.js user interface are in the "UI bindings" section below.
//
// script:
//   (1) prep (not recorded): open the window, move it left, subscribe the scenario prep regions, show the layer until
//       all stations have data and mosaics, then hide it again, uncheck overview, collapse all panels but
//       "subscribed stations" and close the window
//   (2) title card
//   (3) dim the map (scenario dimSteps), open the window, show the layer and the composite tab, wait for an update,
//       toggle overview, release all
//   (4) subscribe the scenario region with "subscribe all", zoom into the scenario view and wait for an update
//   (5) pick the storm area, compute a volume, turn off the station layers, zoom/tilt to the volume and orbit it,
//       hide it and show/zoom to a stored volume (west face)
//   (6) cut the volume from the top with the "volume cut" slider and orbit it

import { runClip, sleep } from "../../../odin_book/doc/clip/odin_clip.mjs";

/* #region UI bindings - everything that depends on odin_nexrad.js element structure, ids and labels ****************/

const WID = "nexrad";                 // window id
const ICON = "nexrad.svg";
const ID = {                          // element ids
    region: `${WID}.region`, overview: `${WID}.overview`, showLatest: `${WID}.showLatest`,
    stations: `${WID}.stations`, volumes: `${WID}.volumes`,
    cutSide: `${WID}.volume.cutSide`, cutPercent: `${WID}.volume.cutPercent`
};
const PANEL = { stations: "subscribed stations", volume: "volume", catalog: "available stations", display: "display" };
const BUTTON = { release: "release all", subscribeAll: "subscribe all", compute: "compute", pick: "pick" };
const TAB_COMPOSITE = "composite";
const NO_REGION = "-";
const DIM_KEY = ["BracketLeft", "["];  // alt+'[' decreases the brightness of the globe imagery (odin_cesium)
const STATION_LATEST_COL = 7;         // "latest" column of the subscribed stations list
const VOLUME_NAME_COL = 1;            // "name" column of the volume list (newest first)
const LIST_SPOT = { x: 240, y: 900 }; // cursor position while scrolling the volume list

// in-page expressions
const stationRows = `__odin.listRows("${ID.stations}")`;
const stationsWithData = `${stationRows}.filter( e => e.children[${STATION_LATEST_COL}].textContent.trim()).length`;
const latestScans = `${stationRows}.map( e => e.children[${STATION_LATEST_COL}].textContent).join("|")`; // changes with each new scan
const volumeRow = (name) => `__odin.listRow("${ID.volumes}", ${VOLUME_NAME_COL}, ${JSON.stringify(name)})`;
const isVolumeShown = (name) => `__odin.isRowChecked(${volumeRow(name)})`; // computed volumes are shown when they arrive

/* #endregion UI bindings */

await runClip({
    scenario: new URL("./sacramento_storm.mjs", import.meta.url).pathname,
    out: "odin_nexrad.mp4",
    ready: `!!document.getElementById("${ID.region}")`,

    //--- (1) not recorded
    prep: async (c) => {
        const S = c.S;
        await c.openWindow(ICON, 50);
        await sleep(500);
        await c.page.key("KeyL", "l", 1); // alt+l: move window left
        await sleep(500);

        await c.ev(`__odin.expandPanel("${WID}", "${PANEL.catalog}", true)`);
        await sleep(800);
        for (const region of S.prepRegions) {
            await c.ev(`__odin.selectChoice("${ID.region}", "${region}")`);
            await sleep(500);
            await c.page.clickOn(`__odin.button("${WID}", "${BUTTON.subscribeAll}")`, 50);
            await sleep(1000);
        }
        if (!await c.ev(`__odin.isLayerShown("${WID}")`)) await c.page.clickOn(`__odin.layerCb("${WID}")`, 50);
        console.log("prep: waiting for station data..");
        await c.waitFor(`${stationRows}.length >= ${S.minPrepStations} && ${stationsWithData} == ${stationRows}.length`, 180000, 1000);
        await sleep(20000); // mosaics
        console.log(`prep: ${await c.ev(stationsWithData)} stations with data`);

        if (await c.ev(`__odin.isChecked("${ID.overview}")`)) await c.page.clickOn(`__odin.cb("${ID.overview}")`, 50);
        await sleep(5000);
        await c.page.clickOn(`__odin.layerCb("${WID}")`, 50);
        await c.ev(`__odin.selectChoice("${ID.region}", "${NO_REGION}")`);
        for (const t of [PANEL.volume, PANEL.catalog, PANEL.display]) await c.ev(`__odin.expandPanel("${WID}", "${t}", false)`);
        await c.ev(`__odin.expandPanel("${WID}", "${PANEL.stations}", true)`);
        await sleep(500);
        await c.page.clickOn(`__odin.closeBtn("${WID}")`, 50);
    },

    record: async (c) => {
        const S = c.S;
        const waitUpdate = () => c.waitChangeCut( latestScans, S.maxUpdateWait); // new scan of any subscribed station

        //--- (2) title
        await c.title(S.title);

        //--- (3) open the window, show composite reflectivity, overview, release all
        c.log("step 3");
        await c.showCursor();
        await c.caption("intro");
        if (S.dimSteps > 0) {
            await sleep(2500);
            await c.caption("dim", 3000);
            await c.toMap();
            for (let i = 0; i < S.dimSteps; i++) { await c.page.key(DIM_KEY[0], DIM_KEY[1], 1); await sleep(400); }
            await sleep(1500);
        }
        await c.openWindow(ICON);
        await sleep(1500);
        await c.caption("subscribed", 3500);
        await c.toggleLayer(WID);
        await sleep(1500);
        await c.caption("layer");
        await c.selectTab(WID, TAB_COMPOSITE);
        await sleep(3000);
        await c.caption("update");
        await waitUpdate();
        await sleep(4000);
        await c.caption("overview");
        await c.toggleCheckBox(ID.overview);
        await sleep(7000);
        await c.toggleCheckBox(ID.overview);
        await sleep(2500);
        await c.caption("release");
        await c.clickButton(WID, BUTTON.release);
        await sleep(2500);

        //--- (4) subscribe region, zoom in
        c.log("step 4");
        await c.caption("catalog");
        await c.togglePanel(WID, PANEL.catalog);
        await sleep(1500);
        await c.choose(ID.region, S.region);
        await sleep(2000);
        await c.clickButton(WID, BUTTON.subscribeAll);
        await sleep(2500);
        await c.togglePanel(WID, PANEL.catalog);
        await sleep(1000);
        await c.toMap();
        await c.caption("zoom");
        await c.flyTo(S.zoomView, 5);
        await sleep(2000);
        await waitUpdate();
        await sleep(4000);

        //--- (5) compute and show a volume of the storm cell, then show a stored volume
        c.log("step 5");
        await c.caption("volume");
        await c.togglePanel(WID, PANEL.volume);
        await sleep(1500);
        await c.caption("pick");
        await c.clickPanelButton(WID, PANEL.volume, BUTTON.pick);
        await sleep(800);
        await c.pickRect(S.storm);
        await sleep(1500);
        await c.caption("compute");
        await c.clickButton(WID, BUTTON.compute);
        await sleep(1200);
        await c.type(S.stormName, 220);  // volume name prompt
        await sleep(600);
        await c.enter();
        await sleep(1500);
        await c.caption("hideLatest");
        await c.toggleCheckBox(ID.showLatest);
        if (!await c.waitFor(isVolumeShown(S.stormName), 120000, 500)) throw new Error("volume computation failed");
        await sleep(1500);
        await c.caption("voxels");
        await c.toMap();
        await c.flyBox(S.storm, S.volumeTop, S.stormView);
        await sleep(1000);
        await c.caption("orbit");
        await c.orbit(S.storm, S.volumeTop, 360, S.orbitSecs);
        await sleep(1000);

        let cutVolume = S.storm;
        const shown = S.shownVolume;
        if (shown && await c.ev(`!!${volumeRow(shown.name)}`)) {
            await c.caption("shared");
            await c.click(`__odin.rowCb(${volumeRow(S.stormName)})`);
            await sleep(1500);
            await c.dblclickRow(volumeRow(shown.name), LIST_SPOT); // double click zooms to volume
            await sleep(4500);
            await c.click(`__odin.rowCb(${volumeRow(shown.name)})`);
            await c.waitFor(isVolumeShown(shown.name), 30000);
            await sleep(1500);
            await c.toMap();
            await c.flyBox(shown, S.volumeTop, S.shownView);
            await sleep(1500);
            cutVolume = shown;
        } else if (shown) {
            console.log(`volume ${shown.name} not found, using ${S.stormName}`);
        }

        //--- (6) cut through the volume
        c.log("step 6");
        await c.caption("cut");
        await c.togglePanel(WID, PANEL.stations);
        await sleep(1200);
        await c.togglePanel(WID, PANEL.display);
        await sleep(1500);
        await c.choose(ID.cutSide, S.cutSide);
        await sleep(1500);
        await c.caption("cutTop");
        await c.slide(ID.cutPercent, S.cutMax, 9000);
        await sleep(2500);
        await c.slide(ID.cutPercent, S.cutEnd, 5000);
        await sleep(1500);
        await c.toMap();
        await c.caption("outro");
        await c.orbit(cutVolume, S.volumeTop, 360, S.orbitSecs);
    }
});
