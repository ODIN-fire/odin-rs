/**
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

// static config for the odin_nexrad module

export const config = {
    layer: {
        name: "/weather/nexrad",
        description: "NEXRAD Level II radar products",
        show: false,
    },

    // product tabs (names have to match the server products)
    products: [
        { name: "bref", label: "base", title: "Base Reflectivity" },
        { name: "cref", label: "composite", title: "Composite Reflectivity" },
    ],
    product: "bref",   // initially shown product

    maximumLevel: 9,   // most detailed (geographic tiling scheme) level we request (~150m pixels, products have 250m cells)
    opacity: 0.7,      // initial layer opacity
    showLatest: true,  // initially show (and follow) the latest time step of the shown stations
    maxAge: 15,        // [min] initial max age of displayed time steps at the time cursor (display panel)
    nearestOnTop: true, // initially put the station closest to the view center on top where stations overlap (display panel)
    overview: true,    // initially show server mosaics of subscribed station regions instead of station layers (avoids loading all WMS layers)
    overviewUrl: "nexrad/mosaic", // where we get the mosaic GeoJSON files from
    // overview band fill colors as [dBZ, css-color] pairs (ascending). A band gets the color of the highest entry that is
    // <= its lower bound (server mosaic `levels`), bands below the first entry use the server default (station layer) color
    overviewColors: [
        [10, "#87ceeb"],
        [20, "#00ff00"],
        [30, "#228b22"],
        [40, "#eedc82"],
        [50, "#ff3030"],
    ],

    // volumetric reflectivity grids (computed by the server for a user defined area, displayed as Cesium VoxelPrimitive)
    volume: {
        url: "nexrad/volume", // where we get the grid files from
        showBox: true,        // initially show the bounding box wireframes of shown volumes
        boxColor: "#ffffffb0",       // solid line color (white is visible against sky and ground)
        boxWidth: 1.5,               // line width [px]
        minDbz: 10,           // initial display threshold [dBZ]
        opacity: 0.8,         // initial max opacity (higher values give clearer cut faces)
        stepSize: 1.0,        // ray marching step size (lower is more accurate but slower)
        // fill colors as [dBZ, css-color] stops (ascending), interpolated linearly
        colors: [
            [0, "#9ec8d8"],
            [10, "#4a90e0"],
            [20, "#20c020"],
            [30, "#f0e020"],
            [40, "#ff8000"],
            [50, "#ff0000"],
            [60, "#ff00ff"],
        ],
    },

    // station kinds (radar types) of available stations
    kinds: {
        nexrad: { symbol: "⚪︎", color: Cesium.Color.fromCssColorString("#00e0ff") }, // WSR-88D (S-band, 460km range)
        tdwr: { symbol: "◇", color: Cesium.Color.fromCssColorString("#ff9020") },   // Terminal Doppler Weather Radar (C-band, near airports)
    },

    // map symbols of available (not subscribed) stations ("available stations" panel)
    catalog: {
        show: false, // initially show available stations on the map
        maxSubscribeAll: 10, // max number of listed stations for "subscribe all"
        pointSize: 6,
        outlineColor: Cesium.Color.BLACK,
        labelFont: "12px sans-serif",
        labelDC: new Cesium.DistanceDisplayCondition( 0, 2000000),
    },

    // subscribed station symbols
    station: {
        color: Cesium.Color.fromCssColorString("#ff0000"),
        noDataColor: Cesium.Color.fromCssColorString("#808080"),
        outlineColor: Cesium.Color.YELLOW,
        pointSize: 8,
        labelFont: "14px sans-serif",
        labelOffset: new Cesium.Cartesian2(8, 0),
        labelColor: Cesium.Color.YELLOW,
        labelBackground: Cesium.Color.fromCssColorString("#00000060"),
        labelDC: new Cesium.DistanceDisplayCondition( 0, 3000000),
        infoFont: "12px monospace", // station info (name, displayed time step and age, latest time step)
        infoOffset: new Cesium.Cartesian2(8, 12),
        infoDC: new Cesium.DistanceDisplayCondition( 0, 200000),
    },
}
