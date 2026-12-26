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

// scenario for nexrad_clip.mjs: winter storm over Northern California / Pacific Northwest (recorded 2026-12-21).
// Copy and adapt for other locations/weather. Areas are degrees, heights meters, durations milliseconds.
// Captions are HTML - a <small> element adds a second (smaller) line

export default {
    url: "http://localhost:9009/nexrad",   // page of a running show_nexrad (or other server with odin_nexrad)
    width: 1650,                           // inner browser window size = video size
    height: 1100,
    pixelRatio: 2,                         // render resolution factor (supersampling - smoother lines and text)
    frameFormat: "png",                    // screencast frames: "png" (lossless) or "jpeg" (less CPU)

    // (1) preparation (not recorded): regions subscribed in addition to the server default region, so that the
    // server has station data and mosaics when we start recording
    prepRegions: ["pnw", "norcal"],
    minPrepStations: 12,                   // wait until at least this many stations have data

    // (4) region we subscribe to in the recording, and the view we zoom into
    region: "norcal",
    zoomView: { lon: -122.678, lat: 38.1591, height: 779589 },

    // (5) the storm cell we compute a volume for (should be visible in zoomView), and the name of the volume
    storm: { west: -122.12, south: 38.03, east: -121.60, north: 38.36 },
    stormName: "KDAX",
    stormView: { heading: 20, pitch: -28, rangeFactor: 2.3 },   // rangeFactor: camera distance in bounding sphere radii

    // (5/6) an existing (stored) volume we show next and cut from the top. If it is null or not in the volume list
    // step 6 uses the computed volume instead
    shownVolume: { name: "Monterrey", west: -121.9705, south: 36.4561, east: -121.6121, north: 36.7394 },
    shownView: { heading: 80, pitch: -24, rangeFactor: 2.5 },   // heading 80: we look at the west face

    volumeTop: 12000,          // height of computed volumes [m] (server config: z0 + nz*dz)
    cutSide: "top",
    cutMax: 85,                // [%]
    cutEnd: 30,                // [%]
    orbitSecs: 24,             // duration of a 360 deg orbit around a volume [s]
    maxUpdateWait: 90000,      // max time to wait for a station update (the wait is cut from the recording)

    title: `odin_nexrad<div>NEXRAD weather radar in ODIN</div>`,
    captions: {
        intro:      `NEXRAD weather radar stations scan the atmosphere every 4-10 minutes<small>ODIN retrieves the raw Level II volume scans from AWS as soon as they become available</small>`,
        subscribed: `stations are subscribed by region - here Northern California and the Pacific Northwest`,
        layer:      `each station scan is rendered on the server as a high resolution reflectivity layer<small>composite reflectivity shows the maximum of all elevation sweeps</small>`,
        update:     `new scans are pushed to all connected clients - the display updates automatically`,
        overview:   `the overview shows the merged mosaic of all subscribed stations as contour bands<small>this is lightweight and suitable for large regions</small>`,
        release:    `subscriptions can be changed at any time`,
        catalog:    `the station catalog contains all NEXRAD and TDWR radars, with predefined regions`,
        zoom:       `zooming in shows the full 250m resolution of the station layers`,
        volume:     `all elevation sweeps of overlapping stations can be merged into a 3D reflectivity volume`,
        pick:       `we pick the area of a storm cell south-west of Sacramento..`,
        compute:    `..and compute the volume on the server from the latest scans of all stations covering it`,
        hideLatest: `we turn off the station layers to see the volume`,
        voxels:     `the volume is rendered as Cesium voxels, colored by reflectivity [dBZ]`,
        orbit:      `this reveals the 3D structure of storm cells - or of wildfire smoke plumes`,
        shared:     `volumes are kept on the server and shared between all users`,
        cut:        `volumes can be cut from any side to look inside`,
        cutTop:     `cutting from the top reveals reflectivity at lower altitudes`,
        outro:      `ODIN - Open Data Integration for situational awareness<small>odin_nexrad · odin-fire.org</small>`
    }
};
