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
