import * as util from "./ui_util.js";
import * as ui from "./ui.js";

//--- image windows

// a resizable window that shows an image with scale controls (slider, "fit", "1x", "reset") and a download button.
// The window is shown once the image is loaded.
//
// ImageWindow is the base class for specialized image windows that add user actions. Subclasses add their own controls
// (`addControls(..elems)`) and overlay elements on top of the image (`addOverlay(elem)`) in their constructor, which is
// executed before the window is shown. They can override the hooks
//   - `imageRedrawn()`  : the image canvas was re-drawn (scale or image changed) - update overlay positions
//   - `imageChanged()`  : a new image was set with `setImage(..)` and is loaded
//   - `windowClosed()`  : the window was closed/removed (release document listeners etc.)
// Overlay elements are children of the (scrolled, relatively positioned) canvas wrapper, i.e. they are positioned in
// canvas coordinates offset by `canvas.offsetLeft/Top` (see `canvasRect()`).
//
// The DOM element of the window is `element`, use `close()` to remove the window
export class ImageWindow {
    constructor(title, id, closeAction, imgUri,
                caption=undefined,viewerWidth=600, viewerHeight=500, x=undefined, y=undefined,
                minScale = 0, maxScale = 2.0, scaleStep = 0.05) {
        let childElements = [];

        this.imgUri = imgUri;
        this.viewerWidth = viewerWidth;
        this.viewerHeight = viewerHeight;
        this.scaleStep = scaleStep;

        this.isFullScale = false;
        this.fullScaleActivated = false;
        this.scale = 1;
        this.initScale = 1;
        this.imgWidth = 1; // needs to be finite so that we have a valid canvas size for initial (invisible) layout
        this.imgHeight = 1;

        let cc = ui.createElement("DIV", "ui_canvas_wrapper");
        cc.style.width = "100%";
        cc.style.height = "100%";
        cc.style.overflow = "auto";
        cc.style.position = "relative"; // so that overlays can be positioned within the (scrolled) canvas wrapper
        this.cc = cc;

        let canvas = ui.createElement("CANVAS", "ui_canvas");
        cc.appendChild( canvas);
        this.canvas = canvas;
        childElements.push(cc);

        if (caption) {
            this.label = ui.Label(caption, id ? id + ".caption" : null);
            childElements.push(this.label);
        }

        this.scaleSlider = ui.Slider("scale", null, (e)=>this.setImgScale(e), "18rem");
        this.cbFullSize = ui.CheckBox("fit", (e)=>this.toggleFullScale(e));

        this.controls = ui.RowContainer("align_left",null,null,false,"100%")(
            this.scaleSlider,
            this.cbFullSize,
            ui.Button("1x", ()=>this.nativeScale()),
            ui.Button("reset", ()=>this.resetSize()),
            ui.Button("⬇", ()=>this.downloadImage())
        );
        this.controls.style.flexWrap = "wrap"; // narrow windows (or subclass controls) wrap into additional lines
        this.controls.style.rowGap = "4px";
        childElements.push(this.controls);

        let e = ui.Window( title, id, "./asset/odin_server/img.svg")( ...childElements);
        this.element = e;

        e.style.resize = "both";
        e.style.overflow = "hidden";
        e.style.width = viewerWidth + "px";
        e.style.height = viewerHeight + "px";

        let wc = ui.getWindowContent(e);
        wc.style.boxSizing = "border-box";
        wc.style.width = "100%";
        wc.style.height = "calc( 100% - var(--titlebar-height) - 2*var(--titlebar-padding))";

        ui.setSliderRange( this.scaleSlider, minScale, maxScale, scaleStep, util.f_1);
        ui.setSliderValue( this.scaleSlider, this.scale);

        e.closeAction = () => { // called by ui.closeWindow/removeWindow
            this.resizeObserver.disconnect();
            this.windowClosed();
            if (closeAction) closeAction();
        };

        this.resizeObserver = new ResizeObserver( (entries) => {
            if (this.isFullScale) {
                setTimeout( () => {
                    this.fullScaleActivated = true; // don't reset fullScale
                    this.scaleFromSize( cc.offsetWidth, cc.offsetHeight);
                }, 100);
            }
        });

        // note this is async - subclass constructors are executed before the image is loaded and the window is shown
        this.img = new Image();
        this.img.addEventListener('load', () => this.initialImageLoaded( x, y));
        this.img.src = imgUri;
        console.log("loading ", imgUri, "...");
    }

    //--- subclass interface

    // note this is called from a derived class ctor, i.e. the window is already initialized at this point
    // and we have to initialize added ui components ourselves.
    // We prefer to add this from derived ctors since calling a virtual child method from a base ctor is
    // error prone (the derived class is not initialized at the point of invocation)
    addControls (...elems) {
        elems.forEach( elem => {
            this.controls.appendChild( elem);
            ui.initializeElement( elem);
        });
    }

    addOverlay (elem) {
        this.cc.appendChild( elem);
        ui.initializeElement( elem);
    }

    // the displayed image area in coordinates of overlay elements
    canvasRect () {
        let c = this.canvas;
        return { left: c.offsetLeft, top: c.offsetTop, width: c.width, height: c.height };
    }

    imageRedrawn () {}
    imageChanged () {}
    windowClosed () {}

    //--- public interface

    close () {
        ui.removeWindow( this.element);
    }

    raise () {
        ui.raiseWindowToTop( this.element);
    }

    isOpen () {
        return this.element.isConnected;
    }

    // set label explicitly
    // note this might add or remove a caption and cause a re-layout of the window
    setCaption(caption) {
        if (this.label) {  // we had one before
            if (caption) { // we had it before, just change text
                this.label.innerText = caption;

            } else { // make it disappear
                let wc = ui.getWindowContent(this.element);
                if (wc) {
                    wc.children[1]?.remove(); // it's always after the canvas wrapper, which is the first child
                    this.label = null;
                }
            }

        } else { // no previous label, check if we have to add it
            if (caption) {
                let wc = ui.getWindowContent(this.element);
                if (wc) {
                    this.label = ui.Label(caption, this.element.id ? this.element.id + ".caption" : null);
                    wc.insertBefore(this.label, wc.children[1]); // there always is a element after the canvas wrapper
                }
            } // else we have nothing to do
        }
    }

    // replace the image (and optionally title and caption) without changing window size, scale and scroll offsets (unless
    // we are in 'fit' mode, in which case we re-scale to the new image size). The new image is only shown once it is loaded
    setImage (newUri, newTitle=undefined, newCaption=undefined) {
        let newImg = new Image();
        newImg.addEventListener('load', () => {
            let cc = this.cc;
            let scrollLeft = cc.scrollLeft;
            let scrollTop = cc.scrollTop;

            this.img = newImg;
            this.imgUri = newUri;
            this.imgWidth = newImg.naturalWidth;
            this.imgHeight = newImg.naturalHeight;

            if (this.isFullScale) {
                this.fullScaleActivated = true; // don't reset fullScale if this triggers a slider change event (which is synchronous)
                this.scaleFromSize( cc.offsetWidth, cc.offsetHeight);
                this.fullScaleActivated = false;
            }
            this.redrawImage();

            cc.scrollLeft = scrollLeft;
            cc.scrollTop = scrollTop;

            this.imageChanged();
        });
        newImg.src = newUri; // kicks off async loading

        if (newTitle !== undefined) ui.setWindowTitle( this.element, newTitle);
        if (newCaption !== undefined) this.setCaption( newCaption);
    }

    //--- internals

    initialImageLoaded (x, y) {
        console.log(this.imgUri, " loaded.");
        // note the window has already been created at this point but is not yet visible
        let img = this.img;
        let iw = img.naturalWidth;
        let ih = img.naturalHeight;

        let wScale = this.viewerWidth / iw;
        let hScale = this.viewerHeight / ih;
        this.scale = Math.floor( Math.min( wScale, hScale) / this.scaleStep) * this.scaleStep;

        ui.setSliderValue( this.scaleSlider, this.scale);
        this.initScale = this.scale;

        this.imgWidth = iw;
        this.imgHeight = ih;

        let w = iw * this.scale;
        let h = ih * this.scale;

        this.canvas.width = w;
        this.canvas.height = h;
        const ctx = this.canvas.getContext("2d");
        ctx.drawImage( img, 0, 0, w, h);

        ui.addWindow( this.element);
        ui.showWindow( this.element);
        ui.placeWindow( this.element, x, y);

        this.imageRedrawn(); // after the window is shown so that the canvas layout is valid
        this.resizeObserver.observe( this.cc);
    }

    toggleFullScale (event) {
        this.isFullScale = ui.isCheckBoxSelected(event.target);
        if (this.isFullScale) {
            this.fullScaleActivated = true;
            this.scaleFromSize( this.cc.offsetWidth, this.cc.offsetHeight);
        }
    }

    setImgScale (event) {
        if (this.imgWidth > 1){
            if (this.isFullScale) {
                if (this.fullScaleActivated) {
                    this.fullScaleActivated = false;
                } else {
                    this.isFullScale = false;
                    ui.setCheckBox( this.cbFullSize, this.isFullScale);
                }
            }

            this.scale = ui.getSliderValue(event.target);
            this.redrawImage();
        }
    }

    redrawImage () {
        let w = this.scale * this.imgWidth;
        let h = this.scale * this.imgHeight;

        this.canvas.width = w;
        this.canvas.height = h;

        const ctx = this.canvas.getContext("2d");
        if (this.scale < 1.0) { ctx.clearRect(0,0,w,h); }
        ctx.drawImage( this.img, 0, 0, w, h);

        this.imageRedrawn();
    }

    resetSize () {
        this.element.style.width = this.viewerWidth + "px";
        this.element.style.height = this.viewerHeight + "px";
        ui.setSliderValue( this.scaleSlider, this.initScale);
    }

    nativeScale () {
        ui.setSliderValue( this.scaleSlider, 1.0);
    }

    scaleFromSize (ccWidth, ccHeight) {
        let wScale = ccWidth / this.imgWidth;
        let hScale = ccHeight / this.imgHeight;
        this.scale = Math.floor( Math.min( wScale, hScale) / this.scaleStep) * this.scaleStep;
        ui.setSliderValue( this.scaleSlider, this.scale);
    }

    downloadImage () {
        // TODO - this doesn't work for external images if server has wrong CORS policy (use proxy in this case)
        const link = document.createElement('a');
        link.href = this.imgUri;
        link.download = util.filename(this.imgUri);
        this.element.appendChild(link);
        link.click();
        this.element.removeChild(link);
    }
}

//--- viewpoint tracking

// an ImageWindow with a "track viewpoint" checkbox. If checked, mouse positions over the image are shown with a vertical
// and a horizontal line and reported as `trackAction({x, y, width, height, isFrozen})`, with x,y relative to the image
// center in [-1,1] (x positive to the right, y positive upwards) and width,height being the image size in pixels.
// Clicking on the image freezes/unfreezes the current position, Esc exits tracking mode. `trackAction(undefined)` is
// called when tracking is stopped or the mouse leaves the image (unless the position is frozen). The current position
// is reported again if the image is changed (e.g. to update camera dependent viewpoint displays)
export class ViewPointImageWindow extends ImageWindow {
    constructor (title, id, closeAction, imgUri, caption,
                 viewerWidth=600, viewerHeight=500, x=undefined, y=undefined,
                 minScale=0, maxScale=2.0, scaleStep=0.05, trackAction=undefined) {
        super( title, id, closeAction, imgUri, caption, viewerWidth, viewerHeight, x, y, minScale, maxScale, scaleStep);

        this.trackAction = trackAction;
        this.isTracking = false;
        this.isFrozen = false;
        this.trackPos = undefined; // { x, y } relative to image center in [-1,1]

        this.vLine = this.createTrackLine();
        this.hLine = this.createTrackLine();
        this.addOverlay( this.vLine);
        this.addOverlay( this.hLine);

        this.cbTrack = ui.CheckBox("track viewpoint", (e)=>this.setTracking( ui.isCheckBoxSelected(e.target)));
        this.addControls( ui.HorizontalSpacer(1), this.cbTrack);

        this.keyHandler = (e)=>this.trackKeyHandler(e);
        this.canvas.addEventListener("mousemove", (e)=>this.trackMouse(e));
        this.canvas.addEventListener("mouseleave", (e)=>this.leaveImage(e));
        this.canvas.addEventListener("click", (e)=>this.toggleFrozen(e));
    }

    imageRedrawn () {
        this.updateTrackLines();
    }

    imageChanged () {
        this.reportTrackPos(); // the image (and hence the camera state) changed
    }

    windowClosed () {
        document.removeEventListener("keydown", this.keyHandler);
    }

    createTrackLine () {
        let e = ui.createElement("DIV", "ui_track_line");
        e.style.position = "absolute";
        e.style.pointerEvents = "none"; // don't interfere with canvas mouse events
        e.style.background = "rgba(255,255,0,0.8)";
        e.style.display = "none";
        return e;
    }

    setTracking (enable) {
        this.isTracking = enable;
        this.canvas.style.cursor = enable ? "crosshair" : "default";
        if (enable) {
            document.addEventListener("keydown", this.keyHandler);
        } else {
            document.removeEventListener("keydown", this.keyHandler);
            this.isFrozen = false;
            this.clearTrackPos();
        }
    }

    // Esc exits tracking mode. This is a document listener since the image viewer does not get the keyboard focus
    trackKeyHandler (event) {
        if (!this.isOpen()) { // window was closed while tracking
            document.removeEventListener("keydown", this.keyHandler);
        } else if (event.key === "Escape" && this.isTracking) {
            ui.setCheckBox( this.cbTrack, false);
            this.setTracking( false);
            event.preventDefault();
        }
    }

    trackMouse (event) {
        let c = this.canvas;
        if (this.isTracking && !this.isFrozen && c.width > 1 && c.height > 1) {
            this.trackPos = {
                x: (event.offsetX - c.width/2) / (c.width/2),
                y: (c.height/2 - event.offsetY) / (c.height/2)
            };
            this.updateTrackLines();
            this.reportTrackPos();
        }
    }

    leaveImage (event) {
        if (this.isTracking && !this.isFrozen) this.clearTrackPos();
    }

    toggleFrozen (event) {
        if (this.isTracking) {
            this.isFrozen = !this.isFrozen;
            if (!this.isFrozen) {
                this.trackMouse(event);
            } else {
                this.updateTrackLines(); // frozen color
                this.reportTrackPos();
            }
        }
    }

    clearTrackPos () {
        this.trackPos = undefined;
        this.updateTrackLines();
        if (this.trackAction) this.trackAction(undefined);
    }

    reportTrackPos () {
        if (this.trackPos && this.trackAction) {
            this.trackAction( { x: this.trackPos.x, y: this.trackPos.y, width: this.imgWidth, height: this.imgHeight, isFrozen: this.isFrozen });
        }
    }

    // position the track lines in canvas coordinates (they are children of the scrolled wrapper)
    updateTrackLines () {
        let pos = this.trackPos;
        if (pos) {
            let r = this.canvasRect();
            let px = r.left + (pos.x + 1) * r.width/2;
            let py = r.top + (1 - pos.y) * r.height/2;
            let clr = this.isFrozen ? "rgba(255,64,0,0.9)" : "rgba(255,255,0,0.8)";

            Object.assign( this.vLine.style, { display: "block", left: `${Math.round(px)}px`, top: `${r.top}px`,
                                               width: "1px", height: `${r.height}px`, background: clr });
            Object.assign( this.hLine.style, { display: "block", left: `${r.left}px`, top: `${Math.round(py)}px`,
                                               width: `${r.width}px`, height: "1px", background: clr });
        } else {
            this.vLine.style.display = "none";
            this.hLine.style.display = "none";
        }
    }
}

//--- image labeling

const LABEL_MIN_SIZE = 0.005;   // min relative rectangle width/height
const LABEL_NEW_SIZE = 0.2;     // relative width/height of new rectangles
const LABEL_HANDLE_SIZE = 10;   // [px]

// an ImageWindow to label images with rectangles (e.g. bounding boxes for YOLO training).
//
// Rectangles are objects with relative image coordinates in [0,1] (origin is the top left image corner):
//   `{ x0, y0, x1, y1, ... }`   (x0,y0: top left corner, x1,y1: bottom right corner)
// Other rectangle properties (e.g. a class id) are preserved. Rectangles are rendered on top of the image with
// draggable handles at their top left and bottom right corners. Clicking on a rectangle or a handle selects it,
// dragging a handle moves the respective corner, dragging the rectangle interior moves the whole rectangle.
// Buttons:
//   "add"   : add a new rectangle in the center of the visible image area (and select it)
//   "del"   : delete the selected rectangle (also Delete/Backspace key while the mouse is over the window)
//   "clear" : delete all rectangles
//   "save"  : call `saveAction(rects)` with (copies of) all current rectangles
export class LabelImageWindow extends ImageWindow {
    constructor (title, id, closeAction, imgUri, caption=undefined, rects=[], saveAction=undefined,
                 viewerWidth=600, viewerHeight=500, x=undefined, y=undefined,
                 minScale=0, maxScale=2.0, scaleStep=0.05) {
        super( title, id, closeAction, imgUri, caption, viewerWidth, viewerHeight, x, y, minScale, maxScale, scaleStep);

        this.saveAction = saveAction;
        this.labels = [];             // { rect, elem, tl, br }
        this.selected = undefined;    // selected label
        this.drag = undefined;        // { label, mode: "tl"|"br"|"move", x, y, rect0 } while dragging

        // overlay with the size of the canvas - rectangles are positioned in percent so that we only have to update the
        // overlay geometry if the image is re-scaled
        let ov = ui.createElement("DIV", "ui_label_overlay");
        Object.assign( ov.style, { position: "absolute", pointerEvents: "none", left: "0px", top: "0px", width: "0px", height: "0px" });
        this.overlay = ov;
        this.addOverlay( ov);

        this.addControls(
            ui.HorizontalSpacer(1),
            ui.RowContainer()( // so that label buttons wrap as a group
                ui.Button("add", ()=>this.addRect()),
                (this.delButton = ui.Button("del", ()=>this.deleteSelected())),
                ui.Button("clear", ()=>this.clearRects()),
                ui.Button("save", ()=>this.save())
            )
        );

        this.onPointerMove = (e)=>this.dragMove(e);
        this.onPointerUp = (e)=>this.dragEnd(e);

        this.canvas.addEventListener("pointerdown", ()=>this.select(undefined)); // click on image outside rects
        this.element.addEventListener("keydown", (e)=>this.keyHandler(e));
        this.element.tabIndex = -1; // so that we can get key events after clicking into the window
        this.element.style.outline = "none";

        this.setRects( rects);
    }

    //--- public interface

    // replace all rectangles (e.g. after setImage)
    setRects (rects) {
        this.labels.forEach( l => l.elem.remove());
        this.labels = [];
        this.selected = undefined;
        (rects || []).forEach( r => this.createLabel( normalizedRect(r)));
        this.updateButtons();
    }

    // (copies of) the current rectangles
    getRects () {
        return this.labels.map( l => ({ ...l.rect }));
    }

    //--- hooks

    imageRedrawn () {
        let r = this.canvasRect();
        Object.assign( this.overlay.style, { left: `${r.left}px`, top: `${r.top}px`, width: `${r.width}px`, height: `${r.height}px` });
    }

    windowClosed () {
        this.removeDragListeners();
    }

    //--- actions

    addRect () {
        // center of the visible part of the image
        let cc = this.cc;
        let r = this.canvasRect();
        let cx = 0.5, cy = 0.5;
        if (r.width > 1 && r.height > 1) {
            cx = clamp( (cc.scrollLeft + cc.clientWidth/2 - r.left) / r.width, 0, 1);
            cy = clamp( (cc.scrollTop + cc.clientHeight/2 - r.top) / r.height, 0, 1);
        }
        let h = LABEL_NEW_SIZE / 2;
        let rect = normalizedRect({ x0: cx - h, y0: cy - h, x1: cx + h, y1: cy + h });
        this.select( this.createLabel( rect));
        this.updateButtons();
    }

    deleteSelected () {
        let l = this.selected;
        if (l) {
            l.elem.remove();
            this.labels = this.labels.filter( o => o !== l);
            this.selected = undefined;
            this.updateButtons();
        } else {
            ui.beep();
        }
    }

    clearRects () {
        this.setRects( []);
    }

    save () {
        if (this.saveAction) this.saveAction( this.getRects());
    }

    //--- internals

    createLabel (rect) {
        let elem = ui.createElement("DIV", "ui_label_rect");
        Object.assign( elem.style, {
            position: "absolute", boxSizing: "border-box", pointerEvents: "auto", cursor: "move",
            border: "2px solid rgba(0,255,255,0.9)", background: "rgba(0,255,255,0.08)"
        });
        let tl = this.createHandle( "nwse-resize", { left: `${-LABEL_HANDLE_SIZE/2}px`, top: `${-LABEL_HANDLE_SIZE/2}px` });
        let br = this.createHandle( "nwse-resize", { right: `${-LABEL_HANDLE_SIZE/2}px`, bottom: `${-LABEL_HANDLE_SIZE/2}px` });
        elem.appendChild( tl);
        elem.appendChild( br);
        this.overlay.appendChild( elem);

        let label = { rect, elem, tl, br };
        elem.addEventListener("pointerdown", (e)=>this.dragStart( e, label, "move"));
        tl.addEventListener("pointerdown", (e)=>this.dragStart( e, label, "tl"));
        br.addEventListener("pointerdown", (e)=>this.dragStart( e, label, "br"));

        this.labels.push( label);
        this.updateLabel( label);
        return label;
    }

    createHandle (cursor, pos) {
        let h = ui.createElement("DIV", "ui_label_handle");
        Object.assign( h.style, {
            position: "absolute", boxSizing: "border-box", pointerEvents: "auto", cursor,
            width: `${LABEL_HANDLE_SIZE}px`, height: `${LABEL_HANDLE_SIZE}px`,
            border: "1px solid black", background: "rgba(0,255,255,0.9)"
        }, pos);
        return h;
    }

    updateLabel (label) {
        let r = label.rect;
        Object.assign( label.elem.style, {
            left: `${r.x0 * 100}%`, top: `${r.y0 * 100}%`, width: `${(r.x1 - r.x0) * 100}%`, height: `${(r.y1 - r.y0) * 100}%`
        });
    }

    select (label) {
        if (this.selected === label) return;
        if (this.selected) this.setLabelStyle( this.selected, false);
        this.selected = label;
        if (label) {
            this.setLabelStyle( label, true);
            this.overlay.appendChild( label.elem); // on top of other rectangles
        }
        this.updateButtons();
    }

    setLabelStyle (label, isSelected) {
        let clr = isSelected ? "rgba(255,64,0,0.95)" : "rgba(0,255,255,0.9)";
        label.elem.style.borderColor = clr;
        label.elem.style.background = isSelected ? "rgba(255,64,0,0.10)" : "rgba(0,255,255,0.08)";
        label.tl.style.background = clr;
        label.br.style.background = clr;
    }

    updateButtons () {
        ui.setButtonDisabled( this.delButton, !this.selected);
    }

    dragStart (event, label, mode) {
        if (event.button !== 0) return;
        event.stopPropagation(); // handles are children of the rect, and rects should not deselect via the canvas
        event.preventDefault();
        this.element.focus( { preventScroll: true });
        this.select( label);

        let r = this.canvasRect();
        if (r.width <= 1 || r.height <= 1) return;
        this.drag = { label, mode, x: event.clientX, y: event.clientY, rect0: { ...label.rect }, w: r.width, h: r.height };
        document.addEventListener("pointermove", this.onPointerMove);
        document.addEventListener("pointerup", this.onPointerUp);
    }

    dragMove (event) {
        let d = this.drag;
        if (!d) return;
        let dx = (event.clientX - d.x) / d.w;
        let dy = (event.clientY - d.y) / d.h;
        let r0 = d.rect0;
        let r = d.label.rect;

        if (d.mode === "tl") {
            r.x0 = clamp( r0.x0 + dx, 0, r0.x1 - LABEL_MIN_SIZE);
            r.y0 = clamp( r0.y0 + dy, 0, r0.y1 - LABEL_MIN_SIZE);
        } else if (d.mode === "br") {
            r.x1 = clamp( r0.x1 + dx, r0.x0 + LABEL_MIN_SIZE, 1);
            r.y1 = clamp( r0.y1 + dy, r0.y0 + LABEL_MIN_SIZE, 1);
        } else { // move the whole rectangle, keeping its size
            let w = r0.x1 - r0.x0;
            let h = r0.y1 - r0.y0;
            r.x0 = clamp( r0.x0 + dx, 0, 1 - w);
            r.y0 = clamp( r0.y0 + dy, 0, 1 - h);
            r.x1 = r.x0 + w;
            r.y1 = r.y0 + h;
        }
        this.updateLabel( d.label);
    }

    dragEnd (event) {
        this.drag = undefined;
        this.removeDragListeners();
    }

    removeDragListeners () {
        document.removeEventListener("pointermove", this.onPointerMove);
        document.removeEventListener("pointerup", this.onPointerUp);
    }

    keyHandler (event) {
        if ((event.key === "Delete" || event.key === "Backspace") && this.selected) {
            this.deleteSelected();
            event.preventDefault();
        }
    }
}

function clamp (v, min, max) {
    return Math.min( Math.max( v, min), max);
}

// a copy of rect with ordered corners, clamped to [0,1] and with a minimum size
function normalizedRect (rect) {
    let x0 = clamp( Math.min( rect.x0, rect.x1), 0, 1);
    let x1 = clamp( Math.max( rect.x0, rect.x1), 0, 1);
    let y0 = clamp( Math.min( rect.y0, rect.y1), 0, 1);
    let y1 = clamp( Math.max( rect.y0, rect.y1), 0, 1);
    if (x1 - x0 < LABEL_MIN_SIZE) { x1 = Math.min( 1, x0 + LABEL_MIN_SIZE); x0 = x1 - LABEL_MIN_SIZE; }
    if (y1 - y0 < LABEL_MIN_SIZE) { y1 = Math.min( 1, y0 + LABEL_MIN_SIZE); y0 = y1 - LABEL_MIN_SIZE; }
    return { ...rect, x0, y0, x1, y1 };
}
