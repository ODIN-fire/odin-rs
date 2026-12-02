export const config = {
    layer: {
      name: "/fire/detection/GOES-R",
      description: "GOES-R Hotspots and GeoColor imagery",
      show: false,
    },
    // GeoColor imagery (if the server has a GoesrGeoClrActor)
    geoclr: {
        followLatest: true,  // initially show (and follow) the newest time step
        opacity: 1.0,
        // Cesium selects imagery levels based on terrain tiles (globe maximumScreenSpaceError), which on high DPI displays
        // shows 256 pixel tiles at about half the screen resolution. We declare 256 pixel tiles (so that GeoColor
        // uses the same levels as other imagery) but request images with `oversample` times the resolution
        oversample: 2,
        maximumLevel: 8,     // most detailed (geographic tiling scheme) level we request (~150m with oversample 2, images have 500m cells)
        wmsUrl: "goesr/wms",
    },
    // GLM lightning (if the server has a GoesrGlmActor). Data files are only retrieved for satellites that are enabled
    glm: {
        url: "goesr/glm",
        fedSats: ["G19"],      // satellites with initially enabled Flash Extent Density
        flashSats: ["G19"],    // satellites with initially enabled flash points
        followLatest: true,    // show (and follow) the newest FED frames
        fedOpacity: 0.7,
        // FED color scale: [min flashes per cell and window, css color]. Cells below the first threshold are transparent,
        // (smoothed) values are clipped at ~254
        fedColors: [
            [1, "#4d4dff"], [2, "#00a0ff"], [4, "#00e0e0"], [8, "#00e000"], [16, "#ffff00"],
            [32, "#ffa000"], [64, "#ff0000"], [128, "#ff00ff"], [200, "#ffffff"]
        ],
        // FED frames are cropped to the area with data and upsampled (bilinear interpolation of values) before they are
        // colorized, which gives smooth color boundaries. The factor is reduced if the image would exceed fedMaxImageSize
        // pixels (or the GPU max texture size)
        fedUpsample: 2,
        fedMaxImageSize: 4096,

        flashFadeMin: 10,      // flashes fade out and are removed after this many minutes
        flashRefreshSec: 10,   // interval for updating flash age display
        flashFillBy: "energy", // "energy" or "age"
        flashOutlineBy: "age", // "energy", "age" or "none" (uses flashOutlineColor)
        // optical radiant energy color scale: [min fJ, css color]
        flashEnergyColors: [ [0, "#ffffb2"], [5, "#fed976"], [20, "#feb24c"], [50, "#fd8d3c"], [150, "#f03b20"], [500, "#bd0026"] ],
        // age color scale: [min age in minutes, css color]
        flashAgeColors: [ [0, "#ffffff"], [1, "#ffff00"], [3, "#ffa500"], [6, "#a0a0a0"] ],
        flashOutlineColor: "#000000",
        flashOutlineWidth: 1,
        flashFadeAlpha: true,    // reduce opacity with age
        flashMinAlpha: 0.3,
        flashMinSize: 4,         // pixel size for small flashes
        flashMaxSize: 14,        // pixel size for flashes >= flashMaxAreaKm2
        flashMaxAreaKm2: 1500,
    },
    maxMissingMin: 15,
    pixelLevel: 'all',
    followLatest: true,
    lockStep: true,
    pointSize: 5,
    outlineWidth: 1,
    strongOutlineWidth: 2,
    goodColor: Cesium.Color.fromCssColorString('Red'),
    goodFillColor:  Cesium.Color.fromCssColorString('#FF000080'),
    goodOutlineColor:  Cesium.Color.fromCssColorString('Yellow'),
    probableColor:  Cesium.Color.fromCssColorString('OrangeRed'),
    probableFillColor:  Cesium.Color.fromCssColorString('#FF450080'),
    probableOutlineColor: Cesium.Color.fromCssColorString('Maroon'),
    otherColor:  Cesium.Color.fromCssColorString('Orange'),
    otherFillColor:  Cesium.Color.fromCssColorString('#FFA50080'),
    cloudColor: Cesium.Color.fromCssColorString('LightGray'),
    saturatedColor: Cesium.Color.fromCssColorString('White'),
    missingColor: Cesium.Color.fromCssColorString('Blue'),
    pointDC: new Cesium.DistanceDisplayCondition( 0, Number.MAX_VALUE),
    boundsDC: new Cesium.DistanceDisplayCondition( 0, 800000),
    zoomHeight: 100000,
};
