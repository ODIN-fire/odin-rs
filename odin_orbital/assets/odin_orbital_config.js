export const config = {
    layer: {
        name: "/fire/detection/polar satellite",
        description: "active fire detection using polar orbiting satellites",
        show: true,
    },
    // true color mosaics of overpasses (if the server has an OrbitalMosaicActor)
    mosaic: {
        opacity: 1.0,
        // we declare 256 pixel tiles (so that mosaics use the same levels as other imagery) but request images with
        // `oversample` times the resolution (see odin_goesr_config.js)
        oversample: 2,
        maximumLevel: 14,    // most detailed (geographic tiling scheme) level we request (~5m with oversample 2, tiles have 10m cells)
        wmsUrl: "orbital/wms",
    },
    // display filter for hotspots of high resolution instruments (Landsat, Sentinel-2) that have a 'cluster' (size) attribute.
    // Isolated pixels of these instruments are mostly reflections - their main use is fire perimeters of larger fires
    cluster: {
        sizes: [1, 2, 3, 4, 5, 10, 15, 20], // selectable minimum cluster sizes (1: show all pixels)
        minSize: 5,                 // default minimum cluster size of displayed hotspots
    },
    checkInterval: 60000, // check for completed overpasses once per minute
    maxAgeInDays: 10, // maximum age (in days) after which we drop completed overpasses
    timeSteps: [
        { "hours":  6, "color": Cesium.Color.fromCssColorString("#ff0000") },
        { "hours": 12, "color": Cesium.Color.fromCssColorString("#c0000080") },
        { "hours": 24, "color": Cesium.Color.fromCssColorString("#80202080") },
        { "hours": 48, "color": Cesium.Color.fromCssColorString("#80404080") }
    ],
    bright: {
        value: 310,
        color: Cesium.Color.fromCssColorString('#ffff00')
    },
    frp: {
        value: 10,
        color: Cesium.Color.fromCssColorString('#000000')
    },
    pixelSize: 4,
    outlineWidth: 1,
    resolution: 0.0,
    swathColor: Cesium.Color.fromCssColorString("#ff000040"),
    trackColor: Cesium.Color.fromCssColorString("#ff0000ff"),
    labelColor: Cesium.Color.fromCssColorString("#ffff00ff"),
    regionColor:Cesium.Color.fromCssColorString("#00ffffff"),
    font: "bold 14px monospace",
    swathDC: new Cesium.DistanceDisplayCondition(  150000, Number.MAX_VALUE),
    smallFootprintLength: 100, // minimal footprint width/height (in meters) for which we always display points
    smallFootprintDist: 15000, // below this we don't show points for small footprints
    footprintDist: 100000, // above this we only show points, no areas

    // true color snapshots of Sentinel-2 overpasses (images and annotations are stored on the server)
    snapshot: {
      imageWidth: 850,     // initial window size
      imageHeight: 750,
      maxScale: 4.0,       // max image scale of snapshot windows
      attributesHeight: "8lh",
      attributesTemplate: "./asset/odin_orbital/snapshot_template.yaml", // placeholder text for attributes
      dirAttributesTemplate: "./asset/odin_orbital/dir_template.yaml", // placeholder text for snapshot directory attributes
      labelsSymbol: "◰",   // list symbols for snapshots with labels / attributes
      attributesSymbol: "✎",
      areaColor: Cesium.Color.fromCssColorString("#00ff00ff"),
      positionColor: Cesium.Color.fromCssColorString("#ff4000ff"),
      hotspotColors: ["#00ffff", "#ffa000", "#ffff00"] // footprint outline colors by confidence (0: low, 1: nominal, 2: high)
    }
  };
