export const config = {
    layer: {
      name: "/fire/detection/lookout",
      description: "lookout cameras (ALERTWest and others)",
      show: true,
    },
    // initial expanded state of window panels. For labeling stored snapshots (e.g. with a stand-alone show_lookout that
    // has no pre-configured cameras) set snapshots: true, collapse the others and increase snapshotRows
    panels: {
      subscribedCameras: true,
      data: true,
      snapshots: false,
    },
    snapshotRows: 8, // initial max number of rows shown in the "snapshots" panel tree

    maxAlertAge: 15 * 60, // [secs] cameras that have not been updated for 15min are flagged
    color: Cesium.Color.fromCssColorString('#00ffff'),
    staticColor: Cesium.Color.fromCssColorString('#7fd4ff'),
    mobileColor: Cesium.Color.fromCssColorString('#ffd400'),
    offlineColor: Cesium.Color.fromCssColorString('#a0a0a0'),
    alertColor: Cesium.Color.fromCssColorString('deeppink'),
    labelFont: '15px sans-serif',
    labelBackground: Cesium.Color.fromCssColorString('#00000040'),
    labelOffset: new Cesium.Cartesian2( 10, 0),
    pointSize: 5,
    pointOutlineColor: Cesium.Color.fromCssColorString('black'),
    pointOutlineWidth: 1,

    // per camera kind display attributes. 'symbol' is the billboard image for subscribed cameras (rotated to show the
    // view direction), 'available' the (unrotated) image for available (catalog) cameras. Billboards are shown within
    // billboardDC, points within pointDC and labels (subscribed cameras only) within labelDC. Fixed cameras (traffic,
    // airport etc.) are not shown at all above 80km camera height
    kinds: {
      ptz: {
        symbol: "./asset/odin_lookout/ptz-sym.png",
        available: "./asset/odin_lookout/ptz-avail.png",
        billboardDC: new Cesium.DistanceDisplayCondition( 0, 50000),
        pointDC: new Cesium.DistanceDisplayCondition( 50000, Number.MAX_VALUE),
        labelDC: new Cesium.DistanceDisplayCondition( 0, 80000),
      },
      static: {
        symbol: "./asset/odin_lookout/static-sym.png",
        available: "./asset/odin_lookout/static-avail.png",
        billboardDC: new Cesium.DistanceDisplayCondition( 0, 30000),
        pointDC: new Cesium.DistanceDisplayCondition( 30000, 80000),
        labelDC: new Cesium.DistanceDisplayCondition( 0, 30000),
      },
      airborne: {
        symbol: "./asset/odin_lookout/airborne-sym.png",
        available: "./asset/odin_lookout/airborne-avail.png",
        billboardDC: new Cesium.DistanceDisplayCondition( 0, 150000),
        pointDC: new Cesium.DistanceDisplayCondition( 150000, Number.MAX_VALUE),
        labelDC: new Cesium.DistanceDisplayCondition( 0, 150000),
      },
      ground: {
        symbol: "./asset/odin_lookout/ground-sym.png",
        available: "./asset/odin_lookout/ground-avail.png",
        billboardDC: new Cesium.DistanceDisplayCondition( 0, 30000),
        pointDC: new Cesium.DistanceDisplayCondition( 30000, Number.MAX_VALUE),
        labelDC: new Cesium.DistanceDisplayCondition( 0, 80000),
      },
    },

    // available (catalog) cameras that are shown while the "available cameras" panel is enabled
    catalog: {
      pointSize: 6,
      color: Cesium.Color.fromCssColorString('#ff8c00'),
      offlineColor: Cesium.Color.fromCssColorString('#808080'),
      subscribedColor: Cesium.Color.fromCssColorString('#00ffff'),
      outlineColor: Cesium.Color.BLACK,
      maxShown: 2000,       // max number of catalog cameras shown on the globe
      maxListed: 1000,      // max number of catalog cameras shown in the list
    },

    // field of view display (dataView "fov" checkboxes)
    fov: {
      color: Cesium.Color.fromCssColorString('#00ffff').withAlpha(0.1),
      outlineColor: Cesium.Color.fromCssColorString('#00ffff'),
      dc: new Cesium.DistanceDisplayCondition(0, 50000),
    },

    // size so that we have enough space to avoid button-bar wrap-around and the image is shown in full
    imageWidth: 802,
    imageHeight: 583,

    // image annotation (label rectangles stored in YOLO format as <img-basename>.txt, attributes as <img-basename>.yaml)
    annotation: {
      attributesTemplate: "./asset/odin_lookout/annotation_template.yaml", // file with placeholder text for attributes
      dirAttributesTemplate: "./asset/odin_lookout/dir_template.yaml", // placeholder text for snapshot directory attributes
      attributesHeight: "8lh",
      labelsSymbol: "◳",         // dataView symbol for images with label rectangles
      attributesSymbol: "✎",     // dataView symbol for images with attributes
      alertSymbol: "🔥",         // dataView symbol for images with fire/smoke detection
    },
    maxHistory: 20, // max data points we keep
    zoomHeight: 20000,

    // viewpoint tracking in image windows (bearing line and terrain intersection range). Note that camera height above
    // ground and tilt offset are configured per camera in the server side LookoutConfig
    viewTrack: {
      color: Cesium.Color.CYAN,             // bearing line and labels
      width: 2,
      rangeColor: Cesium.Color.ORANGERED,   // terrain intersection range and hit point
      rangeWidth: 6,
      hitSize: 8,                           // [pixel] terrain intersection point
      hitColor: Cesium.Color.RED,
      hitOutlineColor: Cesium.Color.YELLOW,
      hitOutlineWidth: 2,
      serverSide: true,                     // compute terrain intersections on the server (requires LookoutConfig.dem),
                                            // otherwise (or if the server has no DEM) in the browser from Cesium terrain
      maxDist: 40000,                       // [m] length of bearing line and max distance for terrain intersection
      pitchUncertainty: 0.25,               // [deg] pitch error for which we show the intersection range
      delay: 300,                           // [ms] mouse rest time before we compute terrain intersections
      angleOffset: new Cesium.Cartesian2( 10, -8), // pixel offset of bearing/pitch label from camera position
    },

    // viewshed display (polygons computed on demand by the server)
    vsh: {
      color: Cesium.Color.fromCssColorString('#ffff00'),
      alpha: 0.25,
    },
  };
