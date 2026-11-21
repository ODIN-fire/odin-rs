// this should be in ODIN_HOME/assets/odin_cesium as it contains the private cesium access token

// this has to be set *before* calling any Cesium functions
Cesium.Ion.defaultAccessToken = null; // replace with your Cesium Ion access token from https://ion.cesium.com/tokens?page=1

export const config = {
    contextOptions: {
        webgl: {
            colorSpace: 'srgb'
        }
    },

    //terrainProvider: Cesium.createWorldTerrainAsync(),
    showTerrain: true,
    requestRenderMode: true,
    targetFrameRate: -1,
    // globe tile detail (Cesium default is 2 CSS pixels). Imagery levels are selected based on terrain tiles, i.e. this
    // also determines imagery sharpness (with 2 on high DPI displays imagery is shown at ~half the screen resolution).
    // Lower values give sharper imagery/terrain at the cost of more tile requests (1 ~ 2.5-4x more tiles than 2)
    maximumScreenSpaceError: 2,
    defaultViews: [
      // default views (will be locally shared if not yet set)
      {key: "view/globe/US",               default: { lat: 38.4705, lon: -97.2921, alt: 10370000} },
      {key: "view/region/CONUS West",      default: { lat: 40.98100, lon: -120.38130, alt: 2388500}, home: true },
      {key: "view/state/CA/SF Bay Area",      default: { lat: 38.15910, lon: -122.67800, alt: 779589} },
      {key: "view/state/CA/SF Peninsula",     default: { lat: 37.23020, lon: -122.19930, alt: 58887} },
      {key: "view/state/CA/Big Sur", default: { lat: 36.29400, lon: -121.77800, alt: 90000} },
      {key: "view/state/CA/Los Angeles",   default: { lat: 34.04000, lon: -118.02000, alt: 120000} }
    ],
    zoomLevels: [ 3500, 25000, 100000, 500000, 3000000, 7000000, 10000000 ],
    animationSecs: 3, // duration of zoom/pan animation
    localTimeZone: 'America/Los_Angeles',


    color: Cesium.Color.fromCssColorString('red'),
    outlineColor: Cesium.Color.fromCssColorString('yellow'),
    font: '16px sans-serif',
    labelBackground: Cesium.Color.fromCssColorString('#00000060'),
    pointSize: 3,

    isMetric: false,

    osmBuildingOpts: { // attributes for on-demand loaded OSM buildings 3d tiles
      style: new Cesium.Cesium3DTileStyle( {
          color: {
              conditions: [
                  ["${feature['building']} === 'hospital'", "color('#ff00000')"],
                  [true, "color('#ffffff')"] // default white
              ]
          },
          // for other features see https://github.com/CesiumGS/3d-tiles/tree/main/specification/Styling
      })
    },

    screenRecording: { // Alt+Shift+PrintScreen (or Alt+Shift+F13)
      fullResolution: true, // record in device pixels (sharper text on high-dpi displays) instead of CSS pixels (less encoder load)
      frameRate: 30,
      bitsPerPixel: 0.1,    // per frame, i.e. bitrate = width * height * frameRate * bitsPerPixel
      minBitrate: 5000000,  // [bit/s]
      maxBitrate: 25000000  // [bit/s]
    },

    ruler: {
      width: 400, // this is a max width - actual width will be computed
      height: 30,
      right: 50, // initial position of ruler (distance of right end from window border)
      bottom: 10,
      cssColor: "rgb(0,255,0)",
      font: "14px sans-serif",
      smallFont: "11px sans-serif"
    }
  };
