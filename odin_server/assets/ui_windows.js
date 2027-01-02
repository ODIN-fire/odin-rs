import * as util from "./ui_util.js";
import * as ui from "./ui.js";
import * as code from "./ui_code_input.js"; // safe without code-input library (falls back to plain text areas)
import * as dialogs from "./ui_dialogs.js";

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
//   - `saveData()`      : the object that is passed to save actions (see SaveableImg)
//   - `isModified()`    : has the user changed data since it was set or saved (e.g. label rects, attributes)
//   - `setUnmodified()` : the current data is the new reference for `isModified()` (e.g. after a successful save)
// Closing a modified window (close button or `close()`) has to be confirmed by the user (`close(true)` forces it)
//
// Functionality is added by class expression mixins (`TrackableImg`, `LabeledImg`, `SaveableImg`, `EnhanceableImg`,
// `AttributedImg`) that can be combined, e.g. `class MyWindow extends SaveableImg( LabeledImg( ImageWindow)) {..}`. Mixins add their controls
// in the order of application (innermost first) and get their parameters from the `opts` object that is the last
// ImageWindow constructor argument (`this.opts`). Hooks of mixins always call their `super` hook so that all mixins of
// a class are notified.
// Overlay elements are children of the (scrolled, relatively positioned) canvas wrapper, i.e. they are positioned in
// canvas coordinates offset by `canvas.offsetLeft/Top` (see `canvasRect()`).
//
// The DOM element of the window is `element`, use `close()` to remove the window. If `opts.showBelow` is set to another
// (open) ImageWindow the new window is shown below it (e.g. to not cover a window that is currently edited)
// Reloading or closing the browser tab shows the browser's "leave page" warning if any ImageWindow has unsaved changes

const imageWindows = new Set(); // all ImageWindows that have not been closed yet (for the unsaved changes check)

window.addEventListener( "beforeunload", (event) => {
    for (const w of imageWindows) {
        if (w.isModified()) { // browsers show their own (generic) message, the text can't be customized
            event.preventDefault();
            event.returnValue = ""; // older browsers
            return;
        }
    }
});

export class ImageWindow {
    constructor(title, id, closeAction, imgUri,
                caption=undefined,viewerWidth=600, viewerHeight=500, x=undefined, y=undefined,
                minScale = 0, maxScale = 2.0, scaleStep = 0.05, opts = {}) {
        let childElements = [];

        this.opts = opts || {}; // mixin parameters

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

        // the caption line shows the (optional) caption text followed by the image size and the visible part of the
        // image (in pixels of the original image, see `viewRect()`)
        this.captionText = caption || "";
        this.viewText = "";
        this.label = ui.Label( this.captionText, id ? id + ".caption" : null);
        childElements.push(this.label);
        cc.addEventListener( "scroll", () => this.scheduleViewUpdate());

        this.scaleSlider = ui.Slider("scale", null, (e)=>this.setImgScale(e), "18rem");
        this.cbFullSize = ui.CheckBox("fit", (e)=>this.toggleFullScale(e));

        this.controls = ui.RowContainer("align_left",null,null,false,"100%")(
            this.scaleSlider,
            this.cbFullSize,
            ui.Button("1x", ()=>this.nativeScale()),
            ui.Button("↩︎", ()=>this.resetSize()), // ⇤ ⤺ ↩︎ ⎌
            ui.Button("⬇", ()=>this.downloadImage())
        );
        this.controls.style.flexWrap = "wrap"; // narrow windows (or subclass controls) wrap into additional lines
        this.controls.style.rowGap = "4px";
        childElements.push(this.controls);

        let e = ui.Window(title, id, "./asset/odin_server/img.svg")(...childElements);
        //ui.setWindowSpotlight(e, true); // this is used by another window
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

        e.closeCheck = () => this.confirmClose(); // called by the titlebar close button before closing
        imageWindows.add( this);
        e.closeAction = () => { // called by ui.closeWindow/removeWindow
            imageWindows.delete( this);
            this.resizeObserver.disconnect();
            this.windowClosed();
            if (closeAction) closeAction();
        };

        this.resizeObserver = new ResizeObserver( (entries) => {
            this.scheduleViewUpdate();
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
    saveData () { return { image: this.imgUri }; } // mixins add their own data
    isModified () { return false; } // mixins with user editable data override
    setUnmodified () {}

    //--- public interface

    // close the window. If it has unsaved changes (see `isModified()`) the user has to confirm unless `force` is set.
    // Unmodified windows are closed synchronously. Returns a Promise that resolves to true if the window was closed
    close (force=false) {
        if (force || !this.isModified()) {
            if (this.isOpen()) ui.removeWindow( this.element);
            return Promise.resolve( true);
        }
        return this.confirmClose().then( (ok) => {
            if (ok && this.isOpen()) ui.removeWindow( this.element);
            return ok;
        });
    }

    // resolves to true if the window can be closed, i.e. it has no unsaved changes or the user confirmed to discard them
    async confirmClose () {
        if (!this.isModified()) return true;
        this.raise(); // show which window it is
        return await dialogs.confirm( `discard unsaved changes of\n"${this.title()}" ?`, "Close Window", "Discard", "Cancel");
    }

    title () {
        let tb = this.element.querySelector(".ui_titlebar");
        return tb ? tb.firstChild.textContent : "";
    }

    raise () {
        ui.raiseWindowToTop( this.element);
    }

    isOpen () {
        return this.element.isConnected;
    }

    // set the caption text (e.g. a notice), which is shown in front of the image size and view info. A null or empty
    // caption only leaves the view info
    setCaption(caption) {
        this.captionText = caption || "";
        this.updateCaptionLabel();
    }

    // the size of the original image in pixels (mixins that show other versions of the image, such as upscaled ones,
    // override this)
    originalImageSize () {
        return { width: this.imgWidth, height: this.imgHeight };
    }

    // the visible part of the image in pixels of the original image: `{x, y, width, height, isWhole}` (undefined if
    // there is no image yet). `isWhole` is set if the whole image is visible
    viewRect () {
        let c = this.canvas, cc = this.cc;
        let s = this.originalImageSize();
        if (c.width < 1 || c.height < 1 || !(s.width > 1) || !(s.height > 1)) return undefined;

        let left = cc.scrollLeft - c.offsetLeft, top = cc.scrollTop - c.offsetTop;
        let rx0 = clamp( left / c.width, 0, 1), rx1 = clamp( (left + cc.clientWidth) / c.width, 0, 1);
        let ry0 = clamp( top / c.height, 0, 1), ry1 = clamp( (top + cc.clientHeight) / c.height, 0, 1);

        const EPS = 1e-6; // don't add pixels because of rounding errors
        let x = Math.floor( rx0 * s.width + EPS), x1 = Math.min( Math.ceil( rx1 * s.width - EPS), s.width);
        let y = Math.floor( ry0 * s.height + EPS), y1 = Math.min( Math.ceil( ry1 * s.height - EPS), s.height);
        if (x1 <= x || y1 <= y) return undefined;
        return { x, y, width: x1 - x, height: y1 - y, isWhole: x === 0 && y === 0 && x1 >= s.width && y1 >= s.height };
    }

    // replace the image (and optionally title and caption) without changing window size, scale and scroll offsets (unless
    // we are in 'fit' mode, in which case we re-scale to the new image size). If `keepDisplaySize` is set the scale is
    // adapted to the new image size so that the displayed image size does not change (e.g. for an upscaled version of
    // the same image). The new image is only shown once it is loaded
    setImage (newUri, newTitle=undefined, newCaption=undefined, keepDisplaySize=false) {
        let newImg = new Image();
        newImg.addEventListener('load', () => {
            let cc = this.cc;
            let scrollLeft = cc.scrollLeft;
            let scrollTop = cc.scrollTop;
            let prevWidth = this.imgWidth;

            this.img = newImg;
            this.imgUri = newUri;
            this.imgWidth = newImg.naturalWidth;
            this.imgHeight = newImg.naturalHeight;

            if (this.isFullScale) {
                this.fullScaleActivated = true; // don't reset fullScale if this triggers a slider change event (which is synchronous)
                this.scaleFromSize( cc.offsetWidth, cc.offsetHeight);
                this.fullScaleActivated = false;
            } else if (keepDisplaySize && prevWidth > 1 && this.imgWidth > 0) {
                this.setScaleQuietly( this.scale * prevWidth / this.imgWidth);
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

        // `opts.showBelow`: an (edited) ImageWindow that should stay on top of this one
        let below = this.opts.showBelow;
        if (below && below.isOpen && below.isOpen()) below.raise();

        this.imageRedrawn(); // after the window is shown so that the canvas layout is valid
        this.resizeObserver.observe( this.cc);
        this.updateViewInfo();
    }

    toggleFullScale (event) {
        this.isFullScale = ui.isCheckBoxSelected(event.target);
        if (this.isFullScale) {
            this.fullScaleActivated = true;
            this.scaleFromSize( this.cc.offsetWidth, this.cc.offsetHeight);
        }
    }

    // set the scale without rounding it to slider steps (the slider shows the closest step value)
    setScaleQuietly (scale) {
        this.scale = scale;
        this.isQuietScale = true;
        ui.setSliderValue( this.scaleSlider, scale);
        this.isQuietScale = false;
    }

    setImgScale (event) {
        if (this.isQuietScale) return;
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
        this.scheduleViewUpdate(); // scroll offsets are adapted after the redraw
    }

    // scroll, zoom and resize events come in bursts - update the view info at most once per animation frame
    scheduleViewUpdate () {
        if (!this.isViewUpdateScheduled) {
            this.isViewUpdateScheduled = true;
            requestAnimationFrame( () => {
                this.isViewUpdateScheduled = false;
                this.updateViewInfo();
            });
        }
    }

    updateViewInfo () {
        let s = this.originalImageSize();
        let r = this.viewRect();
        let text = (s.width > 1) ? `${s.width} x ${s.height} px` : "";
        if (r && !r.isWhole) text += `, view ${r.x},${r.y} - ${r.x + r.width},${r.y + r.height} (${r.width} x ${r.height})`;
        if (text !== this.viewText) {
            this.viewText = text;
            this.updateCaptionLabel();
        }
    }

    updateCaptionLabel () {
        let text = [this.captionText, this.viewText].filter( t => t).join("   ·   ");
        if (this.label.innerText !== text) this.label.innerText = text;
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

// mixin that adds a "track viewpoint" checkbox (opts: `trackAction`, `trackLabel` to change the checkbox label). If checked, mouse positions over the image are shown with a vertical
// and a horizontal line and reported as `trackAction({x, y, width, height, isFrozen})`, with x,y relative to the image
// center in [-1,1] (x positive to the right, y positive upwards) and width,height being the image size in pixels.
// Clicking on the image freezes/unfreezes the current position, Esc exits tracking mode. `trackAction(undefined)` is
// called when tracking is stopped or the mouse leaves the image (unless the position is frozen). The current position
// is reported again if the image is changed (e.g. to update camera dependent viewpoint displays).
// Without `trackAction` (e.g. for images without camera information) no tracking controls are added
export const TrackableImg = (Base) => class extends Base {
    constructor (...args) {
        super( ...args);

        this.trackAction = this.opts.trackAction;
        this.isTracking = false;
        this.isFrozen = false;
        this.trackPos = undefined; // { x, y } relative to image center in [-1,1]
        if (!(this.trackAction instanceof Function)) return; // no tracking (vLine, hLine and cbTrack stay undefined)

        this.vLine = this.createTrackLine();
        this.hLine = this.createTrackLine();
        this.addOverlay( this.vLine);
        this.addOverlay( this.hLine);

        this.cbTrack = ui.CheckBox( this.opts.trackLabel || "track viewpoint", (e)=>this.setTracking( ui.isCheckBoxSelected(e.target)));
        this.addControls( ui.HorizontalSpacer(0.5), this.cbTrack);

        this.onTrackKey = (e)=>this.trackKeyHandler(e);
        this.canvas.addEventListener("mousemove", (e)=>this.trackMouse(e));
        this.canvas.addEventListener("mouseleave", (e)=>this.leaveImage(e));
        this.canvas.addEventListener("click", (e)=>this.toggleFrozen(e));
    }

    imageRedrawn () {
        super.imageRedrawn();
        this.updateTrackLines();
    }

    imageChanged () {
        super.imageChanged();
        this.reportTrackPos(); // the image (and hence the camera state) changed
    }

    windowClosed () {
        super.windowClosed();
        document.removeEventListener("keydown", this.onTrackKey);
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
            document.addEventListener("keydown", this.onTrackKey);
        } else {
            document.removeEventListener("keydown", this.onTrackKey);
            this.isFrozen = false;
            this.clearTrackPos();
        }
    }

    // Esc exits tracking mode. This is a document listener since the image viewer does not get the keyboard focus
    trackKeyHandler (event) {
        if (!this.isOpen()) { // window was closed while tracking
            document.removeEventListener("keydown", this.onTrackKey);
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
        if (!this.vLine) return; // no tracking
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
}; // explicit semicolon: class expression (minifiers drop the newline)

// an ImageWindow with viewpoint tracking (see TrackableImg)
export class ViewPointImageWindow extends TrackableImg( ImageWindow) {
    constructor (title, id, closeAction, imgUri, caption,
                 viewerWidth=600, viewerHeight=500, x=undefined, y=undefined,
                 minScale=0, maxScale=2.0, scaleStep=0.05, trackAction=undefined) {
        super( title, id, closeAction, imgUri, caption, viewerWidth, viewerHeight, x, y, minScale, maxScale, scaleStep, { trackAction });
    }
}

//--- image labeling

const LABEL_MIN_SIZE = 0.005;   // min relative rectangle width/height
const LABEL_NEW_SIZE = 0.2;     // relative width/height of new rectangles
const LABEL_HANDLE_SIZE = 10;   // [px]

// mixin to label images with rectangles (e.g. bounding boxes for YOLO training). opts: `rects` (initial rectangles)
//
// Rectangles are objects with relative image coordinates in [0,1] (origin is the top left image corner):
//   `{ x0, y0, x1, y1, ... }`   (x0,y0: top left corner, x1,y1: bottom right corner)
// Other rectangle properties (e.g. a class id) are preserved. Rectangles are rendered on top of the image with
// draggable handles at their top left and bottom right corners. Clicking on a rectangle or a handle selects it,
// dragging a handle moves the respective corner, dragging the rectangle interior moves the whole rectangle.
// Each rectangle shows its (1-based) number above its top right corner. Colors of rectangles (at rest and while
// selected for editing) and number font-size and colors are theme variables (`--label-rect-*` and `--label-number-*`,
// see ui_theme_*.css), i.e. they can be changed in the UI Settings window.
// Buttons:
//   "add"   : add a new rectangle in the center of the visible image area (and select it)
//   "del"   : delete the selected rectangle (also Delete/Backspace key while the mouse is over the window)
//   "clear" : delete all rectangles
// The rectangles are added as `rects` to the `saveData()` (see SaveableImg)
export const LabeledImg = (Base) => class extends Base {
    constructor (...args) {
        super( ...args);

        this.labels = [];             // { rect, elem, tl, br, num }
        this.selected = undefined;    // selected label
        this.drag = undefined;        // { label, mode: "tl"|"br"|"move", x, y, rect0 } while dragging

        // overlay with the size of the canvas - rectangles are positioned in percent so that we only have to update the
        // overlay geometry if the image is re-scaled
        let ov = ui.createElement("DIV", "ui_label_overlay");
        Object.assign( ov.style, { position: "absolute", pointerEvents: "none", left: "0px", top: "0px", width: "0px", height: "0px" });
        this.overlay = ov;
        this.addOverlay( ov);

        this.addControls(
            ui.HorizontalSpacer(0.5),
            ui.RowContainer()( // so that label buttons wrap as a group
                ui.Button("[+]", ()=>this.addRect()),
                (this.delButton = ui.Button("[-]", ()=>this.deleteSelected())),
                ui.Button("∅", ()=>this.clearRects())
            )
        );

        this.onPointerMove = (e)=>this.dragMove(e);
        this.onPointerUp = (e)=>this.dragEnd(e);

        this.canvas.addEventListener("pointerdown", ()=>this.selectLabel(undefined)); // click on image outside rects
        this.element.addEventListener("keydown", (e)=>this.labelKeyHandler(e));
        this.element.tabIndex = -1; // so that we can get key events after clicking into the window
        this.element.style.outline = "none";

        this.setRects( this.opts.rects);
    }

    //--- public interface

    // replace all rectangles (e.g. after setImage). The new rectangles are not modifications (see isModified())
    setRects (rects) {
        this.labels.forEach( l => l.elem.remove());
        this.labels = [];
        this.selected = undefined;
        (rects || []).forEach( r => this.createLabel( normalizedRect(r)));
        this.updateLabelButtons();
        this.rectsOrigin = JSON.stringify( this.getRects());
    }

    // (copies of) the current rectangles
    getRects () {
        return this.labels.map( l => ({ ...l.rect }));
    }

    //--- hooks

    imageRedrawn () {
        super.imageRedrawn();
        let r = this.canvasRect();
        Object.assign( this.overlay.style, { left: `${r.left}px`, top: `${r.top}px`, width: `${r.width}px`, height: `${r.height}px` });
        this.labels.forEach( l => this.updateLabel( l)); // number placement depends on scale
    }

    windowClosed () {
        super.windowClosed();
        this.removeDragListeners();
    }

    isModified () {
        return super.isModified() || JSON.stringify( this.getRects()) !== this.rectsOrigin;
    }

    setUnmodified () {
        super.setUnmodified();
        this.rectsOrigin = JSON.stringify( this.getRects());
    }

    saveData () {
        return { ...super.saveData(), rects: this.getRects() };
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
        this.selectLabel( this.createLabel( rect));
        this.updateLabelButtons();
    }

    deleteSelected () {
        let l = this.selected;
        if (l) {
            l.elem.remove();
            this.labels = this.labels.filter( o => o !== l);
            this.selected = undefined;
            this.updateNumbers();
            this.updateLabelButtons();
        } else {
            ui.beep();
        }
    }

    clearRects () {
        this.setRects( []);
    }

    //--- internals

    createLabel (rect) {
        let elem = ui.createElement("DIV", "ui_label_rect");
        Object.assign( elem.style, { position: "absolute", boxSizing: "border-box", pointerEvents: "auto", cursor: "move" });
        let num = ui.createElement("DIV", "ui_label_number"); // dragging it moves the rect (it's a child)
        let tl = this.createHandle( "nwse-resize", { left: `${-LABEL_HANDLE_SIZE/2}px`, top: `${-LABEL_HANDLE_SIZE/2}px` });
        let br = this.createHandle( "nwse-resize", { right: `${-LABEL_HANDLE_SIZE/2}px`, bottom: `${-LABEL_HANDLE_SIZE/2}px` });
        elem.appendChild( num);
        elem.appendChild( tl);
        elem.appendChild( br);
        this.overlay.appendChild( elem);

        let label = { rect, elem, tl, br, num };
        elem.addEventListener("pointerdown", (e)=>this.dragStart( e, label, "move"));
        tl.addEventListener("pointerdown", (e)=>this.dragStart( e, label, "tl"));
        br.addEventListener("pointerdown", (e)=>this.dragStart( e, label, "br"));

        this.labels.push( label);
        num.innerText = this.labels.length;
        this.updateLabel( label);
        return label;
    }

    createHandle (cursor, pos) {
        let h = ui.createElement("DIV", "ui_label_handle");
        Object.assign( h.style, {
            position: "absolute", boxSizing: "border-box", pointerEvents: "auto", cursor,
            width: `${LABEL_HANDLE_SIZE}px`, height: `${LABEL_HANDLE_SIZE}px`
        }, pos);
        return h;
    }

    updateLabel (label) {
        let r = label.rect;
        Object.assign( label.elem.style, {
            left: `${r.x0 * 100}%`, top: `${r.y0 * 100}%`, width: `${(r.x1 - r.x0) * 100}%`, height: `${(r.y1 - r.y0) * 100}%`
        });
        // show the number inside of the rect if there is no room above it (would be clipped at the top image border)
        let h = this.canvasRect().height;
        label.num.classList.toggle( "inside", h > 1 && r.y0 * h < label.num.offsetHeight);
    }

    selectLabel (label) {
        if (this.selected === label) return;
        if (this.selected) this.setLabelStyle( this.selected, false);
        this.selected = label;
        if (label) {
            this.setLabelStyle( label, true);
            this.overlay.appendChild( label.elem); // on top of other rectangles
        }
        this.updateLabelButtons();
    }

    setLabelStyle (label, isSelected) {
        label.elem.classList.toggle( "selected", isSelected); // colors are theme vars (see ui.css)
    }

    // rectangle numbers are 1-based indices into our labels (they change if rectangles are deleted)
    updateNumbers () {
        this.labels.forEach( (l,i) => l.num.innerText = i+1);
    }

    updateLabelButtons () {
        ui.setButtonDisabled( this.delButton, !this.selected);
    }

    dragStart (event, label, mode) {
        if (event.button !== 0) return;
        event.stopPropagation(); // handles are children of the rect, and rects should not deselect via the canvas
        event.preventDefault();
        this.element.focus( { preventScroll: true });
        this.selectLabel( label);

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

    labelKeyHandler (event) {
        if (isTextInput( event.target)) return; // don't delete rects while editing text (e.g. attributes)
        if ((event.key === "Delete" || event.key === "Backspace") && this.selected) {
            this.deleteSelected();
            event.preventDefault();
        }
    }
}; // explicit semicolon: class expression (minifiers drop the newline)

//--- save action

// mixin that adds a "save" button which calls `opts.saveAction( this.saveData())`, i.e. the save action gets an object
// with the image URI and the data of all other mixins (e.g. `rects` of LabeledImg, `attributes` of AttributedImg).
// The save action can be async. Unless it returns (or resolves to) `false` the saved data becomes the new reference
// for `isModified()`. Since "save" does not close the window it is followed by a "close" button (closing a window
// with unsaved changes has to be confirmed, like with the titlebar close button).
// If there is an `opts.cutAction` the window also gets a "✂︎" (cut) button, which is a more specific save: it stores the
// currently visible part of the image (see `viewRect()`, the whole image is rejected) as a new image (snapshot) with a
// filename suffix the user is prompted for. The suffix is one or more "__<group>" filename groups (see `CUT_SUFFIX_RE`)
// that is initialized with `opts.nextCutSuffix()` (default: a running "__<n>" of the window). The cut does not change
// the window (unsaved changes stay unsaved).
// `opts.cutAction({rect, suffix, data})` gets the cut area in pixels of the original image (`{x,y,width,height}`), the
// suffix and the `saveData()` of the window (e.g. to transfer annotations). It can be async and throw errors, which
// are shown to the user. Errors with a `status` of 409 (the target exists) prompt for another suffix
export const SaveableImg = (Base) => class extends Base {
    constructor (...args) {
        super( ...args);

        this.saveAction = this.opts.saveAction;
        this.cutAction = this.opts.cutAction;
        this.nextCutSuffix = this.opts.nextCutSuffix;
        this.cutCount = 0;

        this.addControls(
            ui.HorizontalSpacer(0.5),
            ...(this.cutAction ? [ ui.Button("✂︎", () => this.cut()) ] : []),
            ui.Button("save", () => this.save()),
            ui.Button("close", () => this.close())
        );
    }

    async save () {
        if (this.saveAction) {
            let data = this.saveData();
            if ((await this.saveAction( data)) !== false) this.setUnmodified();
        }
    }

    // store the visible part of the image as a new image (see `opts.cutAction`)
    async cut () {
        if (!this.cutAction || this.isCutting) return;
        let title = "Cut Image";
        let r = this.viewRect();
        if (!r || r.isWhole) {
            dialogs.alert( "the whole image is shown - zoom in and scroll to the part of the image that should be stored", title);
            return;
        }
        let rect = { x: r.x, y: r.y, width: r.width, height: r.height };
        let data = this.saveData(); // at the time of the cut

        this.isCutting = true;
        try {
            let suffix = this.nextCutSuffix ? this.nextCutSuffix() : `__${this.cutCount + 1}`;
            while (true) {
                suffix = await dialogs.prompt( `filename suffix of the ${rect.width} x ${rect.height} px cut ("__<group>")`, suffix, title);
                if (suffix === null) return; // cancelled
                suffix = suffix.trim();
                if (!CUT_SUFFIX_RE.test( suffix)) {
                    await dialogs.alert( `invalid suffix "${suffix}" - use one or more "__<group>" with [A-Za-z0-9-] words separated by single '_'`, title);
                    continue;
                }
                try {
                    await this.cutAction( { rect, suffix, data });
                    this.cutCount++;
                    return;
                } catch (err) {
                    if (err.status === 409) { // exists - try the next one
                        await dialogs.alert( `${err.message}`, title);
                        suffix = incrementSuffix( suffix);
                        continue;
                    }
                    dialogs.alert( `failed to store cut: ${err.message}`, title);
                    return;
                }
            }
        } finally {
            this.isCutting = false;
        }
    }
}; // explicit semicolon: class expression (minifiers drop the newline)

//--- attributes

// mixin that adds an expandable "attributes" panel with a CodeInput underneath the controls (button row).
// opts:
//   `attributes`         : initial source text. The panel is initially collapsed if there is none
//   `attributesTemplate` : CodeInput template (default "yaml-highlight", see ui_code_input.js)
//   `attributesLang`     : CodeInput language (default "YAML")
//   `attributesHeight`   : height of the CodeInput (default "8lh")
//   `attributesPlaceholder` : grayed template text shown while the input is empty (Alt+Enter turns it into input)
// Syntax highlighting requires the code-input library (`CodeService`), otherwise this falls back to a plain text area.
// The current source text is added as `attributes` to the `saveData()` (see SaveableImg)
export const AttributedImg = (Base) => class extends Base {
    constructor (...args) {
        super( ...args);

        let opts = this.opts;
        let src = opts.attributes;
        this.attributesInput = code.CodeInput( null, opts.attributesTemplate || "yaml-highlight", opts.attributesLang || "YAML",
                                               "100%", opts.attributesHeight || "8lh", opts.attributesPlaceholder);
        this.attributesPanel = ui.Panel( "attributes", !!src)( this.attributesInput);
        this.attributesPanel.style.width = "100%";

        ui.getWindowContent( this.element).appendChild( this.attributesPanel);
        ui.initializeElement( this.attributesPanel);
        // the window content is a flex column - the image (canvas wrapper) should shrink, not the panel (or its header)
        this.attributesPanel.style.flexShrink = "0";
        let hdr = this.attributesPanel.previousElementSibling;
        if (hdr && hdr.classList.contains("ui_panel_header")) hdr.style.flexShrink = "0";
        this.attributesOrigin = "";
        if (src) this.setAttributes( src);
    }

    getAttributes () {
        return code.getCode( this.attributesInput) || "";
    }

    // set the attribute source text. This is not a modification (see isModified())
    setAttributes (src) {
        code.setCode( this.attributesInput, src || "");
        this.attributesOrigin = src || "";
    }

    isModified () {
        return super.isModified() || this.getAttributes() !== this.attributesOrigin;
    }

    setUnmodified () {
        super.setUnmodified();
        this.attributesOrigin = this.getAttributes();
    }

    saveData () {
        return { ...super.saveData(), attributes: this.getAttributes() };
    }
}; // explicit semicolon: class expression (minifiers drop the newline)

//--- image enhancement

const SVG_NS = "http://www.w3.org/2000/svg";
let enhanceFilterCount = 0; // for unique SVG filter ids

// the neutral enhancement settings (no change of the displayed image)
export const NO_ENHANCEMENT = Object.freeze({ brightness: 1, contrast: 1, saturation: 1, sharpness: 0, dehaze: 0 });

// slider ranges of the enhancement settings: [min, max, step]
const ENHANCE_RANGES = { brightness: [0, 2, 0.1], contrast: [0, 2, 0.1], saturation: [0, 3, 0.1], sharpness: [0, 2, 0.1], dehaze: [0, 1, 0.1] };

const ENHANCE_LABELS = { brightness: "☀︎", contrast: "◐", saturation: "🎨", sharpness: "⌗", dehaze: "𝜟" };

// the name of the image source item for the original (not server side enhanced) image
export const ORIGINAL_IMAGE = "original";

// mixin that adds an expandable "enhance" panel for display-only image enhancements:
//   brightness, contrast, saturation : factors (1 is unchanged, see CSS filter functions)
//   sharpness                        : amount of a 3x3 sharpening kernel (0 is unchanged)
//   dehaze                           : fraction [0,1] of the estimated background haze that is removed (0 is unchanged,
//                                      see `computeHazeMap`)
// Brightness, contrast, saturation and sharpness are applied to the displayed (scaled) canvas by means of a CSS filter,
// i.e. they are computed by the browser (GPU) without copies of the image data. Dehazing is computed on the pixels of
// the displayed canvas (not the full resolution image), which needs two RGBA copies of the canvas (4 bytes/pixel each)
// that are released once dehaze is set back to 0. All enhancements are kept when the image is replaced (`setImage`) or
// re-scaled. They don't change the image data (download, saveData) and don't count as modifications (isModified).
// Overlays (labels, track lines) are not affected.
//
// If the window gets server side enhancements (e.g. super resolution models) it adds an image source choice to the left
// of the sliders that switches between the "original" image and the enhanced versions. Enhanced images are requested
// when selected, which can take a while (the choice shows a progress message). They are shown with the same display
// size as the original, i.e. label rectangles (relative coordinates) stay valid. `saveData().image` is always the
// original image
// opts:
//   `enhancement`        : initial settings (partial objects are completed with NO_ENHANCEMENT values)
//   `enhancementChanged` : optional callback that gets the new settings object
//   `imageEnhancements`  : optional list of server side enhancements `[{name, label, info},..]` (`info` is shown once
//                          the enhanced image is displayed, e.g. "4x Real-ESRGAN")
//   `imageEnhanceAction` : async function (name)->uri that returns the uri of the enhanced image (or throws an Error).
//                          Required for `imageEnhancements`
export const EnhanceableImg = (Base) => class extends Base {
    constructor (...args) {
        super( ...args);

        let opts = this.opts;
        this.enhancement = { ...NO_ENHANCEMENT, ...(opts.enhancement || {}) };
        this.enhancementChanged = opts.enhancementChanged;

        this.originalUri = this.imgUri;
        this.imageEnhanceAction = opts.imageEnhanceAction;
        this.imageEnhancements = (this.imageEnhanceAction && Array.isArray( opts.imageEnhancements)) ? opts.imageEnhancements : [];
        this.imageSource = ORIGINAL_IMAGE; // name of the shown image version
        this.imageSourceRequest = 0;       // to ignore responses of superseded requests
        this.dehaze = null;                // { src, out, haze } of the current canvas while dehaze > 0

        this.sharpenId = `ui_enhance_sharpen_${++enhanceFilterCount}`;
        this.sharpenSvg = this.createSharpenFilter( this.sharpenId);
        this.element.appendChild( this.sharpenSvg);

        this.enhanceSliders = {};
        for (const key of Object.keys( NO_ENHANCEMENT)) {
            this.enhanceSliders[key] = ui.Slider( ENHANCE_LABELS[key], null, (e)=>this.enhanceSliderChanged( key, e), undefined, "9.3rem");
        }
        let es = this.enhanceSliders;

        let resetButton = ui.Button("↩︎", (event) => {
            if (event) event.stopPropagation();
            this.setEnhancement(NO_ENHANCEMENT)
        });

        let controls = ui.RowContainer()(
            es.brightness, es.contrast, es.saturation, es.sharpness, es.dehaze,
            ui.HorizontalSpacer(0.5,0.5),
            (this.imageSourceChoice = ui.Choice("img", null, () => this.imageSourceChanged(), "11rem")),
            (this.imageSourceMsg = ui.VarText(null, null, null, "20rem")),
        );
        controls.style.flexWrap = "wrap"; // narrow windows
        //controls.style.rowGap = "4px";

        this.enhancePanel = ui.Panel("enhance", false, null, resetButton)(
            ui.VerticalSpacer(0.2),
            controls
        );
        this.enhancePanel.style.width = "100%";

        ui.getWindowContent( this.element).appendChild( this.enhancePanel);
        ui.initializeElement( this.enhancePanel);
        // the window content is a flex column - the image (canvas wrapper) should shrink, not the panel (or its header)
        this.enhancePanel.style.flexShrink = "0";
        let hdr = this.enhancePanel.previousElementSibling;
        if (hdr && hdr.classList.contains("ui_panel_header")) hdr.style.flexShrink = "0";

        for (const [key, [min, max, step]] of Object.entries( ENHANCE_RANGES)) {
            ui.setSliderRange( this.enhanceSliders[key], min, max, step, util.f_1);
            ui.setSliderValue( this.enhanceSliders[key], this.enhancement[key]);
        }
        if (this.imageSourceChoice) {
            ui.setChoiceItems( this.imageSourceChoice, [ { name: ORIGINAL_IMAGE }, ...this.imageEnhancements ], 0);
        }
        this.applyEnhancement();
    }

    // a copy of the current enhancement settings
    getEnhancement () { return { ...this.enhancement }; }

    // set (some of) the enhancement settings - missing values are kept
    setEnhancement (settings) {
        for (const [key, v] of Object.entries( settings || {})) {
            if (key in this.enhancement && Number.isFinite(v)) {
                ui.setSliderValue( this.enhanceSliders[key], v); // triggers enhanceSliderChanged if the value changes
            }
        }
    }

    // the name of the shown image version (ORIGINAL_IMAGE or the name of a server side enhancement)
    getImageSource () { return this.imageSource; }

    // show the original image or (request) the server side enhancement with the given name
    selectImageSource (name) {
        if (this.imageSourceChoice) {
            let idx = ui.getChoiceItems( this.imageSourceChoice).findIndex( it => it.name === name);
            if (idx >= 0) ui.selectChoiceItemIndex( this.imageSourceChoice, idx);
        }
    }

    isEnhanced () {
        return this.imageSource !== ORIGINAL_IMAGE ||
               Object.keys( NO_ENHANCEMENT).some( k => Math.abs( this.enhancement[k] - NO_ENHANCEMENT[k]) > 1e-6);
    }

    // a new (original) image - enhanced versions of the previous image are not valid anymore
    setImage (newUri, newTitle=undefined, newCaption=undefined, keepDisplaySize=false) {
        if (this.imageSource !== ORIGINAL_IMAGE) keepDisplaySize = true; // the scale was adapted to the enhanced version
        this.originalUri = newUri;
        this.imageSourceRequest++; // ignore pending requests
        this.imageSource = ORIGINAL_IMAGE;
        if (this.imageSourceChoice) {
            ui.selectChoiceItemIndex( this.imageSourceChoice, 0); // no request since it is the shown source
            this.setImageSourceMsg( "");
        }
        super.setImage( newUri, newTitle, newCaption, keepDisplaySize);
    }

    saveData () { return { ...super.saveData(), image: this.originalUri }; }

    // the size of the original image, also while an enhanced (e.g. upscaled) version is shown
    originalImageSize () {
        return (this.imageSource !== ORIGINAL_IMAGE && this.originalSize) ? this.originalSize : super.originalImageSize();
    }

    imageRedrawn () {
        super.imageRedrawn();
        this.dehaze = null; // the canvas pixels are new
        if (this.enhancement.dehaze > 0) this.applyDehaze();
    }

    windowClosed () {
        super.windowClosed();
        this.sharpenSvg.remove();
        this.dehaze = null;
        this.imageSourceRequest++;
    }

    //--- internals

    setImageSourceMsg(msg) {
        ui.setVarText(this.imageSourceMsg, msg);
    }

    async imageSourceChanged () {
        let item = ui.getSelectedChoiceItem( this.imageSourceChoice);
        let name = item ? item.name : ORIGINAL_IMAGE;
        let req = ++this.imageSourceRequest; // supersedes pending requests

        if (name === this.imageSource) { // back to the shown version (e.g. to cancel a pending request)
            this.setImageSourceMsg( this.imageSourceInfo( item));
            return;
        }
        if (name === ORIGINAL_IMAGE) {
            this.showImageVersion( name, this.originalUri, item);
            return;
        }

        this.setImageSourceMsg( `computing ${item.label || name}..`);
        try {
            let uri = await this.imageEnhanceAction( name);
            if (req !== this.imageSourceRequest) return; // superseded or window closed
            if (!uri) throw new Error( "no enhanced image");
            this.showImageVersion( name, uri, item);
        } catch (err) {
            if (req !== this.imageSourceRequest) return;
            console.warn( `image enhancement ${name} of ${this.originalUri} failed:`, err);
            this.selectImageSource( this.imageSource); // back to the shown version
            this.setImageSourceMsg( `${item.label || name} failed: ${err.message || err}`);
        }
    }

    showImageVersion (name, uri, item) {
        if (this.imageSource === ORIGINAL_IMAGE) this.originalSize = super.originalImageSize(); // the shown image is the original
        this.imageSource = name;
        this.setImageSourceMsg( this.imageSourceInfo( item));
        super.setImage( uri, undefined, undefined, true); // not our setImage override - this is not a new original
    }

    imageSourceInfo (item) {
        return (item && item.name !== ORIGINAL_IMAGE) ? (item.info || item.label || item.name) : "";
    }

    enhanceSliderChanged (key, event) {
        let v = ui.getSliderValue( event.target);
        if (Number.isFinite(v) && v !== this.enhancement[key]) {
            this.enhancement[key] = v;
            if (key === "dehaze") this.scheduleDehaze(); else this.applyEnhancement();
            if (this.enhancementChanged) this.enhancementChanged( this.getEnhancement());
        }
    }

    applyEnhancement () {
        let { brightness, contrast, saturation, sharpness } = this.enhancement;
        let filters = [];
        if (brightness !== 1) filters.push( `brightness(${brightness})`);
        if (contrast !== 1) filters.push( `contrast(${contrast})`);
        if (saturation !== 1) filters.push( `saturate(${saturation})`);
        if (sharpness > 0) {
            this.setSharpenKernel( sharpness);
            filters.unshift( `url(#${this.sharpenId})`); // sharpen the original pixels first
        }
        this.canvas.style.filter = filters.join(" ");
    }

    // sliders fire continuously while dragging - dehaze at most once per animation frame
    scheduleDehaze () {
        if (!this.isDehazeScheduled) {
            this.isDehazeScheduled = true;
            requestAnimationFrame( () => {
                this.isDehazeScheduled = false;
                this.applyDehaze();
            });
        }
    }

    // dehaze the canvas pixels (or restore them if dehaze is 0). The haze map only depends on the drawn image, i.e. it
    // is only computed once per redraw
    applyDehaze () {
        let canvas = this.canvas;
        let w = canvas.width, h = canvas.height;
        if (w < 2 || h < 2) return;

        let ctx = canvas.getContext("2d");
        let d = this.dehaze;
        let amount = this.enhancement.dehaze;

        if (amount <= 0) {
            if (d) {
                ctx.putImageData( d.src, 0, 0); // restore the drawn image
                this.dehaze = null; // release the pixel buffers
            }
            return;
        }

        if (!d || d.src.width !== w || d.src.height !== h) {
            let src;
            try {
                src = ctx.getImageData( 0, 0, w, h);
            } catch (err) { // e.g. a cross origin image without CORS headers
                console.warn( "cannot dehaze ", this.imgUri, err);
                return;
            }
            d = this.dehaze = { src, out: new ImageData( w, h), haze: computeHazeMap( src) };
        }
        dehazePixels( d.src, d.out, d.haze, amount);
        ctx.putImageData( d.out, 0, 0);
    }

    // a hidden SVG element with a sharpening convolution filter (in sRGB space, i.e. without color shifts)
    createSharpenFilter (id) {
        let svg = document.createElementNS( SVG_NS, "svg");
        svg.setAttribute("width", "0");
        svg.setAttribute("height", "0");
        svg.style.position = "absolute";
        svg.style.pointerEvents = "none";

        let filter = document.createElementNS( SVG_NS, "filter");
        filter.setAttribute("id", id);
        filter.setAttribute("color-interpolation-filters", "sRGB");

        let conv = document.createElementNS( SVG_NS, "feConvolveMatrix");
        conv.setAttribute("order", "3");
        conv.setAttribute("edgeMode", "duplicate");
        conv.setAttribute("preserveAlpha", "true");
        this.sharpenKernel = conv;

        filter.appendChild( conv);
        let defs = document.createElementNS( SVG_NS, "defs");
        defs.appendChild( filter);
        svg.appendChild( defs);
        return svg;
    }

    // a (normalized) Laplacian sharpening kernel with the given amount
    setSharpenKernel (amount) {
        let a = amount * 0.5;
        let c = 1 + 4*a;
        this.sharpenKernel.setAttribute("kernelMatrix", `0 ${-a} 0 ${-a} ${c} ${-a} 0 ${-a} 0`);
    }
}; // explicit semicolon: class expression (minifiers drop the newline)

//--- dehazing

const HAZE_MAP_SIZE = 256;     // max width/height of the (low resolution) haze map
const HAZE_PATCH = 1/16;       // size of dark channel patches relative to the haze map size
const HAZE_MIN_T = 0.2;        // min transmission (limits the amplification of dark and noisy areas)
const HAZE_MAX_OMEGA = 0.95;   // max fraction of the estimated haze that is removed (keeps some depth cue)

// estimate the haze of an image (ImageData) with a coarse scale dark channel prior (He, Sun, Tang: "Single Image Haze
// Removal Using Dark Channel Prior", 2009): haze free outdoor scenes have pixels with a low value in at least one color
// channel, i.e. the minimum channel value within a patch ("dark channel") is mostly caused by airlight.
// The haze is estimated on a low resolution version of the image (max HAZE_MAP_SIZE) with patches of 1/16 of the image
// size and refined with a guided filter (gray image as guide) so that it follows edges of the image. This makes it
// suitable for smoke: the large scale atmospheric (distance) haze is removed, whereas smoke plumes that are smaller than
// a patch don't raise the dark channel of their patch and hence are not removed but get more contrast against their
// clearer background. Large plumes that cover whole patches are partially removed - use moderate dehaze values for them.
// Returns `{ map, mw, mh, f, A }` - the haze map [0,1] (mw x mh, downsampling factor f) and the airlight color A (0..255)
function computeHazeMap (img) {
    let { width: w, height: h, data } = img;
    let f = Math.max( 1, Math.ceil( Math.max( w, h) / HAZE_MAP_SIZE));
    let mw = Math.ceil( w / f), mh = Math.ceil( h / f), n = mw * mh;

    // box downsampled color channels [0,1]
    let r = new Float32Array(n), g = new Float32Array(n), b = new Float32Array(n), cnt = new Float32Array(n);
    for (let y = 0; y < h; y++) {
        let row = Math.floor( y / f) * mw;
        for (let x = 0, k = y*w*4; x < w; x++, k += 4) {
            let i = row + Math.floor( x / f);
            r[i] += data[k]; g[i] += data[k+1]; b[i] += data[k+2]; cnt[i]++;
        }
    }
    for (let i = 0; i < n; i++) {
        let s = 255 * cnt[i];
        r[i] /= s; g[i] /= s; b[i] /= s;
    }

    let rad = Math.max( 1, Math.round( Math.max( mw, mh) * HAZE_PATCH / 2));

    // airlight: mean color of the 0.1% pixels with the highest dark channel
    let dark = new Float32Array(n);
    for (let i = 0; i < n; i++) dark[i] = Math.min( r[i], g[i], b[i]);
    dark = minFilter( dark, mw, mh, rad);
    let idx = Array.from( {length: n}, (_, i) => i).sort( (i, j) => dark[j] - dark[i]);
    let nA = Math.max( 1, Math.round( n / 1000));
    let A = [0, 0, 0];
    for (let k = 0; k < nA; k++) { let i = idx[k]; A[0] += r[i]; A[1] += g[i]; A[2] += b[i]; }
    A = A.map( v => Math.min( 1, Math.max( 0.05, v / nA)));

    // haze: dark channel of the airlight normalized image, refined with the gray image as guide
    let nd = new Float32Array(n), gray = new Float32Array(n);
    for (let i = 0; i < n; i++) {
        nd[i] = Math.min( r[i]/A[0], g[i]/A[1], b[i]/A[2]);
        gray[i] = 0.299*r[i] + 0.587*g[i] + 0.114*b[i];
    }
    nd = minFilter( nd, mw, mh, rad);
    let map = guidedFilter( gray, nd, mw, mh, 2*rad, 1e-3);
    for (let i = 0; i < n; i++) map[i] = Math.min( 1, Math.max( 0, map[i]));

    return { map, mw, mh, f, A: A.map( v => v * 255) };
}

// remove `amount` [0,1] of the estimated haze: J = (I - A) / t + A with transmission t = 1 - omega * haze
function dehazePixels (src, out, haze, amount) {
    let { width: w, height: h } = src;
    let s = src.data, o = out.data; // o is a Uint8ClampedArray, i.e. values are clamped and rounded
    let { map, mw, mh, f, A } = haze;
    let omega = amount * HAZE_MAX_OMEGA;
    let [A0, A1, A2] = A;

    // bilinear interpolation of the haze map (cell centers)
    let x0 = new Int32Array(w), x1 = new Int32Array(w), wx = new Float32Array(w);
    for (let x = 0; x < w; x++) {
        let fx = Math.min( Math.max( (x + 0.5) / f - 0.5, 0), mw - 1);
        x0[x] = Math.floor( fx); x1[x] = Math.min( x0[x] + 1, mw - 1); wx[x] = fx - x0[x];
    }

    for (let y = 0; y < h; y++) {
        let fy = Math.min( Math.max( (y + 0.5) / f - 0.5, 0), mh - 1);
        let y0 = Math.floor( fy), y1 = Math.min( y0 + 1, mh - 1), wy = fy - y0;
        let r0 = y0 * mw, r1 = y1 * mw;

        for (let x = 0, k = y*w*4; x < w; x++, k += 4) {
            let a = map[r0 + x0[x]] + (map[r0 + x1[x]] - map[r0 + x0[x]]) * wx[x];
            let c = map[r1 + x0[x]] + (map[r1 + x1[x]] - map[r1 + x0[x]]) * wx[x];
            let t = Math.max( 1 - omega * (a + (c - a) * wy), HAZE_MIN_T);
            o[k]   = (s[k]   - A0) / t + A0;
            o[k+1] = (s[k+1] - A1) / t + A1;
            o[k+2] = (s[k+2] - A2) / t + A2;
            o[k+3] = s[k+3];
        }
    }
}

// separable min filter with a (2*rad+1) square window (clipped at the borders)
function minFilter (src, w, h, rad) {
    let tmp = new Float32Array( w*h), out = new Float32Array( w*h);
    for (let y = 0; y < h; y++) {
        let row = y * w;
        for (let x = 0; x < w; x++) {
            let m = Infinity;
            for (let xx = Math.max( 0, x - rad), xe = Math.min( w - 1, x + rad); xx <= xe; xx++) m = Math.min( m, src[row + xx]);
            tmp[row + x] = m;
        }
    }
    for (let x = 0; x < w; x++) {
        for (let y = 0; y < h; y++) {
            let m = Infinity;
            for (let yy = Math.max( 0, y - rad), ye = Math.min( h - 1, y + rad); yy <= ye; yy++) m = Math.min( m, tmp[yy*w + x]);
            out[y*w + x] = m;
        }
    }
    return out;
}

// mean over a (2*rad+1) square window (clipped at the borders) computed with running sums
function boxMean (src, w, h, rad) {
    let tmp = new Float32Array( w*h), out = new Float32Array( w*h);
    let ps = new Float64Array( Math.max( w, h) + 1);
    for (let y = 0; y < h; y++) {
        let row = y * w;
        for (let x = 0; x < w; x++) ps[x+1] = ps[x] + src[row + x];
        for (let x = 0; x < w; x++) {
            let x0 = Math.max( 0, x - rad), x1 = Math.min( w, x + rad + 1);
            tmp[row + x] = (ps[x1] - ps[x0]) / (x1 - x0);
        }
    }
    for (let x = 0; x < w; x++) {
        for (let y = 0; y < h; y++) ps[y+1] = ps[y] + tmp[y*w + x];
        for (let y = 0; y < h; y++) {
            let y0 = Math.max( 0, y - rad), y1 = Math.min( h, y + rad + 1);
            out[y*w + x] = (ps[y1] - ps[y0]) / (y1 - y0);
        }
    }
    return out;
}

// edge preserving smoothing of `p` with guide image `I` (He, Sun, Tang: "Guided Image Filtering", 2010)
function guidedFilter (I, p, w, h, rad, eps) {
    let n = w * h;
    let Ip = new Float32Array(n), II = new Float32Array(n);
    for (let i = 0; i < n; i++) { Ip[i] = I[i] * p[i]; II[i] = I[i] * I[i]; }

    let mI = boxMean( I, w, h, rad), mp = boxMean( p, w, h, rad);
    let mIp = boxMean( Ip, w, h, rad), mII = boxMean( II, w, h, rad);

    let a = new Float32Array(n), b = new Float32Array(n);
    for (let i = 0; i < n; i++) {
        a[i] = (mIp[i] - mI[i] * mp[i]) / (mII[i] - mI[i] * mI[i] + eps);
        b[i] = mp[i] - a[i] * mI[i];
    }
    let ma = boxMean( a, w, h, rad), mb = boxMean( b, w, h, rad);
    let q = new Float32Array(n);
    for (let i = 0; i < n; i++) q[i] = ma[i] * I[i] + mb[i];
    return q;
}

//--- concrete image window classes

// an ImageWindow with labeling rectangles and a "save" button (see LabeledImg, SaveableImg). Note that `saveAction` is
// called with the rectangles (not the whole saveData object)
export class LabelImageWindow extends SaveableImg( LabeledImg( ImageWindow)) {
    constructor (title, id, closeAction, imgUri, caption=undefined, rects=[], saveAction=undefined,
                 viewerWidth=600, viewerHeight=500, x=undefined, y=undefined,
                 minScale=0, maxScale=2.0, scaleStep=0.05) {
        super( title, id, closeAction, imgUri, caption, viewerWidth, viewerHeight, x, y, minScale, maxScale, scaleStep,
               { rects, saveAction: saveAction ? (data)=>saveAction( data.rects) : undefined });
    }
}

// an ImageWindow to annotate images with viewpoint tracking, labeling rectangles, display enhancements, YAML attributes
// and a "save" button that calls `opts.saveAction({image, rects, attributes})`. Supported opts are those of the
// respective mixins (`trackAction`, `rects`, `saveAction`, `enhancement`, `enhancementChanged`, `imageEnhancements`,
// `imageEnhanceAction`, `attributes`, `attributesTemplate`, `attributesLang`, `attributesHeight`, `attributesPlaceholder`)
export class AnnotationImageWindow extends AttributedImg( EnhanceableImg( SaveableImg( LabeledImg( TrackableImg( ImageWindow))))) {
    constructor (title, id, closeAction, imgUri, caption=undefined, opts={},
                 viewerWidth=600, viewerHeight=600, x=undefined, y=undefined,
                 minScale=0, maxScale=2.0, scaleStep=0.05) {
        super( title, id, closeAction, imgUri, caption, viewerWidth, viewerHeight, x, y, minScale, maxScale, scaleStep,
               { attributesTemplate: "yaml-highlight", attributesLang: "YAML", ...opts });
    }
}

//--- snapshot windows

// a non-modal window to enter the target of a snapshot that is stored on the server as
// `<root>/<dataset-path>/<filename>.*` and to trigger the snapshot action, which can be repeated (e.g. for different
// filenames or capture areas). The window shows a tree of the existing dataset paths (which can be extended with "add"
// and reduced with "del") and a filename input. Both inputs are `ui.PathInput`s, i.e. they only accept canonical
// paths (see `ui.checkCanonicalPath`). The reason why the action button is disabled is shown as its tooltip.
// Windows are owned by client modules, which keep a reference to update them (usually one window per module):
//   - `setPaths(paths, maxDepth)` : new dataset paths of the server (e.g. from "paths" websocket messages)
//   - `setFilename(filename)`     : new filename suggestion (replaces user input)
//   - `setActionMsg(msg, icon)`   : status message left of the "cancel" and action buttons, e.g. set by a long running
//                                   action while it waits for the server response. `icon` is "spinner" (default, an
//                                   animated busy symbol), a text symbol (e.g. "✓" or "⚠") or null for no icon
//   - `clearActionMsg()`          : remove the status message (actions have to clear their messages)
// `opts`:
//   root                    - logical root name of the server side snapshot dir (default "snapshot")
//   paths, maxDepth         - initial dataset paths ('/' separated, relative to root) and max path levels (default 2)
//   filename                - initial filename suggestion
//   actionLabel             - label of the action button (default "save")
//   action(path,filename,w) - (async) snapshot action, the button is disabled while it is running
//   addPath(path)           - (async) request to add a new dataset path (e.g. `addSnapshotPath(..)`). If it resolves to
//                             `{paths}` they are set right away, otherwise the window waits for `setPaths(..)`
//   removePath(path)        - (async) request to remove a dataset path with all its contents (e.g.
//                             `SnapshotTree.requestRemovePath(..)`). The "del" button is only shown if this is set
//   countFiles(path)        - number of snapshots below `path` (all levels, e.g. `SnapshotTree.countFiles(..)`). Removing
//                             non-empty paths (or paths with unknown contents if this is not set) has to be confirmed
//   validateFilename(path,filename) - optional client check (e.g. for existing files). Returns an error string if invalid
//   closeAction()           - called when the window is closed ("cancel" or close button)
//   x, y                    - initial position
// New paths are added below the selected path (click on the root label to clear the selection), "del" removes the
// selected path
export class SnapshotWindow {
    constructor (title, id, opts={}) {
        this.opts = opts;
        this.root = opts.root || "snapshot";
        this.maxDepth = opts.maxDepth || 2;
        this.paths = [];
        this.pendingPath = undefined; // added path we wait for to be selected
        this.isRunning = false;

        this.rootLabel = ui.createElement("DIV", "ui_snapshot_root");
        this.rootLabel.textContent = this.root + "/";
        this.rootLabel.title = "click to clear path selection (add paths at top level)";
        this.rootLabel.addEventListener( "click", () => { ui.clearSelectedListItem( this.tree); this.update(); });

        this.tree = ui.TreeList( id + ".paths", 8, "28rem", () => this.update());
        this.tree.addEventListener( "keydown", (event) => {
            if (event.key == "Escape") { ui.clearSelectedListItem( this.tree); this.update(); }
        });

        this.newPath = ui.PathInput( "new path", id + ".new_path", "18rem", {
            maxDepth: this.maxDepth, placeHolder: "below selected path", inputAction: () => this.update()
        });
        this.newPath.addEventListener( "keydown", (e) => { if (e.key == "Enter") this.addPath(); });
        this.addButton = ui.Button( "add", () => this.addPath());
        this.delButton = opts.removePath ? ui.Button( "del", () => this.removePath()) : null;

        this.filename = ui.PathInput( "filename", id + ".filename", "24rem", {
            maxDepth: 1, placeHolder: "filename without extension", inputAction: () => this.update()
        });
        this.filename.addEventListener( "keydown", (e) => { if (e.key == "Enter" && !this.actionButton.disabled) this.runAction(); });

        this.actionIcon = ui.createElement("SPAN", "ui_action_icon");
        this.actionText = ui.createElement("SPAN", "ui_action_text");
        this.actionMsg = ui.createElement("DIV", "ui_action_msg");
        this.actionMsg.append( this.actionIcon, this.actionText);
        this.cancelButton = ui.Button( "cancel", () => this.close());
        this.actionButton = ui.Button( opts.actionLabel || "save", () => this.runAction());

        let pathButtons = this.delButton ? [this.addButton, this.delButton] : [this.addButton];
        let pathTree = ui.createElement("DIV", "ui_snapshot_paths"); // to align the root label with the tree
        pathTree.append( this.rootLabel, this.tree);

        this.element = ui.Window( title, id, "./asset/odin_server/img.svg")(
            pathTree,
            ui.RowContainer("end")( this.newPath, ...pathButtons),
            this.filename,
            ui.RowContainer("end")( this.actionMsg, this.cancelButton, this.actionButton)
        );
        ui.setWindowSpotlight( this.element, true); // transient task window - this is not supposed to stay open in the background
        this.element.closeAction = () => { // called by ui.closeWindow (close button) or ui.removeWindow (close())
            if (this.element.isConnected) this.element.remove(); // ui.Window windows are permanent (only hidden by closeWindow)
            this.windowClosed();
            if (opts.closeAction) opts.closeAction();
        };

        ui.addWindow( this.element);
        ui.showWindow( this.element);
        ui.placeWindow( this.element, opts.x, opts.y);

        this.setPaths( opts.paths || [], this.maxDepth);
        if (opts.filename) this.setFilename( opts.filename); else this.update();
    }

    // add elements at the top of the window content (called by subclass ctors after super())
    addTopContents (...elems) {
        let wc = ui.getWindowContent( this.element);
        let first = wc.firstChild;
        elems.forEach( elem => {
            wc.insertBefore( elem, first);
            ui.initializeElement( elem);
        });
    }

    //--- subclass interface

    // error message for missing or invalid subclass input (e.g. capture area), null if input is complete
    checkInput () { return null; }
    windowClosed () {}

    //--- public interface

    setPaths (paths, maxDepth=undefined) {
        this.paths = [...paths].sort();
        if (maxDepth && maxDepth != this.maxDepth) {
            this.maxDepth = maxDepth;
            ui.setPathInputMaxDepth( this.newPath, maxDepth);
        }
        ui.setPathTree( this.tree, [], this.paths, p => p, 0);

        if (this.pendingPath && this.paths.includes( this.pendingPath)) {
            ui.selectNodePath( this.tree, this.pendingPath);
            this.pendingPath = undefined;
        }
        this.update();
    }

    setFilename (filename) {
        ui.setPathInputValue( this.filename, filename || "");
        this.update();
    }

    // show a status message (e.g. "capturing..") next to the "cancel" and action buttons. `icon` is "spinner" (animated
    // busy symbol), a text symbol or null
    setActionMsg (msg, icon="spinner") {
        this.actionText.textContent = msg || "";
        this.actionIcon.classList.toggle( "spinner", icon === "spinner");
        this.actionIcon.textContent = (icon && icon !== "spinner") ? icon : "";
        this.actionIcon.style.display = icon ? "" : "none";
        this.actionMsg.classList.add( "show");
    }

    clearActionMsg () {
        this.actionMsg.classList.remove( "show");
        this.actionText.textContent = "";
        this.actionIcon.textContent = "";
        this.actionIcon.classList.remove( "spinner");
    }

    // the selected dataset path or null
    getPath () {
        let node = ui.getSelectedTreeNode( this.tree);
        return node ? node.collectNamesUp('/') : null;
    }

    // the canonical filename or null
    getFilename () {
        return ui.getPathInputValue( this.filename);
    }

    raise () { ui.raiseWindowToTop( this.element); }
    isOpen () { return this.element.isConnected; }
    close () { if (this.isOpen()) ui.removeWindow( this.element); }

    //--- internals

    // the error of the current input or null if the action can be run
    inputError () {
        let path = this.getPath();
        if (!path) return "select dataset path";
        let fnErr = ui.getPathInputError( this.filename);
        if (fnErr) return `filename: ${fnErr}`;
        let filename = this.getFilename();
        if (this.opts.validateFilename) {
            let err = this.opts.validateFilename( path, filename);
            if (err) return err;
        }
        return this.checkInput();
    }

    update () {
        let path = this.getPath();
        let err = this.inputError();
        ui.setButtonDisabled( this.actionButton, !!err || this.isRunning);
        if (err) this.actionButton.title = err; else this.actionButton.removeAttribute("title");
        if (this.delButton) ui.setButtonDisabled( this.delButton, !path || this.isRunning);

        let newPath = this.newPathValue();
        ui.setButtonDisabled( this.addButton, !newPath || !!newPath.error);
        if (newPath && newPath.error) this.newPath.title = newPath.error; else this.newPath.removeAttribute("title");
    }

    // the full new path (below the selected path) as `{path}` or `{error}`, undefined if there is no input
    newPathValue () {
        let input = ui.getPathInputValue( this.newPath);
        if (!input) {
            let err = ui.getPathInputError( this.newPath);
            return (err && err != "empty") ? { error: err } : undefined;
        }
        let sel = this.getPath();
        let path = sel ? `${sel}/${input}` : input;
        if (path.split('/').length > this.maxDepth) return { error: `max ${this.maxDepth} path levels` };
        if (this.paths.includes( path)) return { error: "path exists" };
        return { path };
    }

    async addPath () {
        let np = this.newPathValue();
        if (!np || np.error || !this.opts.addPath) return;
        ui.setButtonDisabled( this.addButton, true);
        try {
            this.pendingPath = np.path;
            let res = await this.opts.addPath( np.path);
            ui.setPathInputValue( this.newPath, "");
            if (res && res.paths) this.setPaths( res.paths, res.maxDepth);
        } catch (e) {
            this.pendingPath = undefined;
            dialogs.alert( `failed to add path ${np.path}: ${e.message || e}`, "Snapshot Path");
        }
        this.update();
    }

    // remove the selected dataset path. Non-empty paths (or paths with unknown contents) have to be confirmed
    async removePath () {
        let path = this.getPath();
        if (!path || !this.opts.removePath) return;
        let prefix = path + "/";
        let nPaths = this.paths.filter( p => p.startsWith( prefix)).length;
        let nFiles = this.opts.countFiles ? this.opts.countFiles( path) : undefined;
        if (nFiles === undefined || nFiles > 0 || nPaths > 0) {
            let contents = (nFiles === undefined) ? `all its contents and ${nPaths} sub-path(s)` : `${nFiles} snapshot(s) and ${nPaths} sub-path(s)`;
            if (!await dialogs.confirm( `permanently remove dataset path "${path}" with ${contents}?`,
                                        "Remove Dataset Path", "Remove", "Cancel")) return;
        }
        ui.setButtonDisabled( this.delButton, true);
        try {
            let res = await this.opts.removePath( path);
            if (res && res.paths) this.setPaths( res.paths, res.maxDepth);
            else this.setPaths( this.paths.filter( p => p !== path && !p.startsWith( prefix))); // don't wait for setPaths()
        } catch (e) {
            dialogs.alert( `failed to remove path ${path}: ${e.message || e}`, "Snapshot Path");
        }
        if (this.isOpen()) this.update();
    }

    async runAction () {
        if (this.isRunning || this.inputError() || !this.opts.action) return;
        this.isRunning = true;
        this.update();
        try {
            await this.opts.action( this.getPath(), this.getFilename(), this);
        } finally {
            this.isRunning = false;
            if (this.isOpen()) this.update();
        }
    }
}

// a SnapshotWindow with a GeoRectEntryGroup for the snapshot area, which is required to run the action. `opts.area` are
// the `ui.GeoRectEntryGroup` opts (`pick`, `zoom`, `onChange` etc. - this module does not depend on a renderer)
export class RectSnapshotWindow extends SnapshotWindow {
    constructor (title, id, opts={}) {
        super( title, id, opts);

        this.areaId = id + ".area";
        let areaOpts = opts.area || {};
        this.addTopContents( ui.GeoRectEntryGroup( this.areaId, {
            ...areaOpts,
            onChange: (rect, source, item) => {
                if (areaOpts.onChange) areaOpts.onChange( rect, source, item);
                this.update();
            }
        }));
        this.update();
    }

    // the selected snapshot area (GeoRect) or undefined
    getArea () {
        return this.areaId ? (ui.getGeoEntryValue( this.areaId) || undefined) : undefined;
    }

    setArea (rect, notify=true) {
        ui.setGeoEntryValue( this.areaId, rect, notify);
    }

    checkInput () {
        return (this.areaId && !this.getArea()) ? "select snapshot area" : null; // areaId is not set during super ctor
    }

    windowClosed () {
        let areaOpts = this.opts.area || {};
        if (areaOpts.onChange) areaOpts.onChange( null, "clear"); // remove area display
        ui.removeGeoEntryGroup( this.areaId);
        super.windowClosed();
    }
}

// request to add a dataset `path` to the snapshot `root` of server side `service` (MOD_PATH of the SpaService that
// registered the routes with `odin_server::add_snapshot_path_routes`). Resolves to `{root,maxDepth,paths}`. Note the
// new paths are also broadcast to all clients as "paths" message of `service`
export async function addSnapshotPath (service, root, path) {
    let response = await fetch( `./add-path/${service}/${encodeURIComponent( root)}`, {
        method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify( { path })
    });
    if (!response.ok) throw new Error( `${response.status} ${await response.text()}`);
    return await response.json();
}

//--- concurrent edits

// POST `body` plus the change `stamp` of the edited version (see `odin_server::store_snapshot_annotation`). If the
// server responds with 409 (CONFLICT) the data was changed by another user since it was loaded, in which case the
// user is asked if the other changes should be overwritten. Resolves to the response object, or to undefined if the
// user cancelled. Other errors are thrown
export async function postWithStamp (url, body, stamp, what) {
    let response = await fetch( url, {
        method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify( { ...body, stamp })
    });
    if (response.status == 409) {
        let conflict = await response.json();
        if (!await dialogs.confirm( `${what} was changed by another user since it was loaded.\nOverwrite these changes?`,
                                    "Save Conflict", "Overwrite", "Cancel")) return undefined;
        return postWithStamp( url, body, conflict.stamp, what);
    }
    if (!response.ok) throw new Error( `${response.status} ${await response.text()}`);
    return await response.json();
}

// the notice shown in windows with unsaved changes if the data was changed on the server
const CHANGED_ON_SERVER = "⚠ changed by another user - saving will ask to overwrite";

//--- attribute windows

// a non-modal window to edit YAML attributes (e.g. of a directory) with a "save" button that calls the (async)
// `opts.saveAction(attributes)`. Unless it returns (or resolves to) false the saved text becomes the new reference of
// `isModified()`. Closing a modified window has to be confirmed (like ImageWindows).
// opts: `attributes` (initial text), `placeholder` (grayed template, Alt+Enter turns it into input), `template`
// (CodeInput template, default "yaml-highlight"), `lang` (default "YAML"), `width` (default "36rem"), `height` (of the
// input, default "16lh"), `caption`, `x`, `y`
export class AttributesWindow {
    constructor (title, id, closeAction, opts={}) {
        this.opts = opts;
        this.caption = ui.Label( "", id ? id + ".caption" : null);
        this.input = code.CodeInput( null, opts.template || "yaml-highlight", opts.lang || "YAML", "100%", opts.height || "16lh", opts.placeholder);
        this.saveButton = ui.Button( "save", () => this.save());

        let e = ui.Window( title, id, "./asset/odin_server/img.svg")(
            this.caption,
            this.input,
            ui.RowContainer("end")( this.saveButton)
        );
        e.style.width = opts.width || "36rem";
        //ui.setWindowSpotlight( e, true); // transient task window (like ImageWindows)
        this.element = e;
        this.setCaption( opts.caption);

        e.closeCheck = () => this.confirmClose(); // called by the titlebar close button before closing
        imageWindows.add( this); // for the unsaved changes check on page unload
        e.closeAction = () => {
            imageWindows.delete( this);
            if (e.isConnected) e.remove(); // ui.Window windows are permanent (only hidden by closeWindow)
            if (closeAction) closeAction();
        };

        ui.addWindow( e);
        ui.showWindow( e);
        ui.placeWindow( e, opts.x, opts.y);
        this.setAttributes( opts.attributes);
    }

    getAttributes () { return code.getCode( this.input) || ""; }

    // set the attribute text. This is not a modification (see isModified())
    setAttributes (src) {
        code.setCode( this.input, src || "");
        this.origin = src || "";
    }

    isModified () { return this.getAttributes() !== this.origin; }
    setUnmodified () { this.origin = this.getAttributes(); }

    setCaption (caption) {
        this.caption.textContent = caption || "";
        this.caption.style.display = caption ? "" : "none";
    }

    async save () {
        if (this.opts.saveAction) {
            ui.setButtonDisabled( this.saveButton, true);
            try {
                if ((await this.opts.saveAction( this.getAttributes())) !== false) this.setUnmodified();
            } finally {
                ui.setButtonDisabled( this.saveButton, false);
            }
        }
    }

    title () {
        let tb = this.element.querySelector(".ui_titlebar");
        return tb ? tb.firstChild.textContent : "";
    }

    raise () { ui.raiseWindowToTop( this.element); }
    isOpen () { return this.element.isConnected; }

    async confirmClose () {
        if (!this.isModified()) return true;
        this.raise();
        return await dialogs.confirm( `discard unsaved changes of\n"${this.title()}" ?`, "Close Window", "Discard", "Cancel");
    }

    // close the window (modified windows have to be confirmed unless `force` is set). Resolves to true if closed
    async close (force=false) {
        if (!force && !(await this.confirmClose())) return false;
        if (this.isOpen()) ui.removeWindow( this.element);
        return true;
    }
}

//--- snapshot trees

// the client side of permanently stored snapshots (`<root>/<dataset-path>/<filename>.*`, see
// `odin_server::add_snapshot_path_routes`): a tree list of dataset paths and snapshot entries with a context menu to
// remove them, AnnotationImageWindows for snapshots and AttributesWindows for directory attributes (`<dir>/_dir.yaml`).
// Owning modules forward the respective websocket messages of their service:
//   - "snapshots" -> `setEntries(entries)`  : all stored snapshots (`{file, url, labels, attributes, stamp, ..}`, `file`
//                                            being "<dataset-path>/<filename>", `url` the server relative image url)
//   - "snapshot"  -> `updateEntry(entry)`   : new or updated snapshot
//   - "paths"     -> `setPaths(msg)`        : `{root, maxDepth, paths, attributes}` dataset paths and directory stamps
//   - "snapshotRemoved" / "snapshotPathRemoved" -> `removeFile(msg.file)` / `removePath(msg.path)`
//   - optional `enhancements` of the "snapshots" message -> `setEnhancements(msg.enhancements)` : the server side image
//                                            enhancements `[{name,label,info},..]` (e.g. super resolution models)
// Directory rows show if the directory has attributes (✎) and how many of the snapshots below it (all levels) are
// annotated (labels or attributes). Double clicking a snapshot opens its image window, double clicking a directory its
// attributes window. Open windows are updated if the annotation is changed by another client, unless they have unsaved
// changes (in which case they show a notice and saving asks if the other changes should be overwritten). Removing a
// snapshot or path only updates the tree (images are invariant, open windows stay open).
// `opts`:
//   service         - MOD_PATH of the server side SpaService (for directory attribute routes)
//   annotationUrl   - POST url to store snapshot annotations (`{file, rects, attributes, stamp}`, returns the new entry)
//   removeUrl       - POST url to remove a snapshot (`{file}`) or a dataset path (`{path}`)
//   enhanceUrl      - POST url to request a server side enhancement of a snapshot image (`{file, name}`, returns
//                     `{url}` of the enhanced image, see `odin_server::add_snapshot_super_res_route`)
//   cutUrl          - POST url to store the cut (sub-image) of a snapshot as new snapshot (`{file, suffix, rect, rects,
//                     attributes}`, returns the new entry, see `odin_server::SnapshotCutPayload`). The new snapshot is
//                     opened in its own window
//   createImageWindow(entry, wopts) - create the AnnotationImageWindow (or subclass) for `entry`. `wopts` contains
//                     `rects`, `attributes`, `saveAction`, `closeAction`, `x` and `y`, if there are server side
//                     enhancements `imageEnhancements` and `imageEnhanceAction` (see EnhanceableImg), and if there is a
//                     `cutUrl` `cutAction` and `nextCutSuffix` (see SaveableImg), which have to be passed on
//   describe(entry) - text that identifies a snapshot in confirmation dialogs (default: entry.file)
//   rows, width     - of the tree list (default 8, "28rem")
//   labelsSymbol, attributesSymbol - for the "ann" column (default "◳", "✎")
//   dirAttributesTemplate - url of the placeholder text for directory attributes (e.g. an event description template
//                     YAML file, Alt+Enter turns it into input)
//   dirAttributesHeight - height of the input of directory attribute windows
//   onChange()      - called when entries or paths changed (e.g. to update a SnapshotWindow)
export class SnapshotTree {
    constructor (id, opts={}) {
        this.id = id;
        this.opts = opts;
        this.entries = [];
        this.root = "snapshot";
        this.maxDepth = 2;
        this.paths = [];
        this.dirStamps = {};          // path -> stamp of directories with attributes
        this.windows = new Map();     // file -> { window, stamp, saving, loading }
        this.dirWindows = new Map();  // path -> { window, stamp, saving, loading }
        this.dirAttributesPlaceholder = undefined;
        this.enhancements = [];       // server side image enhancements [{name,label,info},..]
        if (opts.dirAttributesTemplate) this.loadDirAttributesTemplate( opts.dirAttributesTemplate);

        this.element = ui.TreeListWithPopup( id, opts.rows || 8, opts.width || "28rem", null, null,
                                             (e) => this.contextMenu(e), (e) => this.openSelected(e))(
            ui.MenuItem( "remove", () => this.removeSelected(), id + ".remove")
        );

        if (opts.mapName) ui.setNodeNameMap(this.element, opts.mapName); // optional node name mapping (e.g. calling util.odinFnameDotted())
    }

    // set the display columns of snapshot rows (has to be called after the element is initialized). Directory rows
    // only show the "ann" (directory attributes) and "#" (annotated/total snapshots below) columns
    setColumns(columns = []) {
        let lblSym = this.opts.labelsSymbol || "◰";
        let attrSym = this.opts.attributesSymbol || "✎";

        ui.setListItemDisplayColumns(ui.getList(this.id), ["fit", "header"], [
            {
                name: "ann", tip: `children, labels: ${lblSym}, yaml: ${attrSym}`, width: "5rem", attrs: ["alignRight", "fixed"],
                map: e => getAnnotations(e, attrSym, lblSym)
            },
            ...(columns.length ? [ ui.listItemSpacerColumn(1) ] : []),
            ...columns.map( c => ({ ...c, map: e => e.isDir ? "" : c.map(e) }))
        ]);
    }

    //--- server messages

    setEntries (entries) {
        this.entries = entries || [];
        this.entries.forEach( e => this.checkWindow( e));
        this.update();
    }

    updateEntry (entry) {
        let i = this.entries.findIndex( e => e.file === entry.file);
        if (i >= 0) this.entries[i] = entry; else this.entries.push( entry);
        this.checkWindow( entry);
        this.update();
    }

    setPaths (msg) {
        this.root = msg.root || this.root;
        this.maxDepth = msg.maxDepth || this.maxDepth;
        this.paths = msg.paths || [];
        this.dirStamps = msg.attributes || {};
        for (const [path, wi] of this.dirWindows) this.checkDirWindow( path, wi);
        this.update();
    }

    removeFile (file) { this.removeEntries( e => e.file === file); }

    // the available server side enhancements of snapshot images (only used for windows that are opened afterwards)
    setEnhancements (enhancements) {
        this.enhancements = (this.opts.enhanceUrl && Array.isArray( enhancements)) ? enhancements : [];
    }

    removePath (path) {
        let prefix = path + "/";
        this.removeEntries( e => e.file.startsWith( prefix));
    }

    //--- public interface

    hasFile (file) { return this.entries.some( e => e.file === file); }

    // number of snapshots below dataset `path` (all levels)
    countFiles (path) {
        let prefix = path + "/";
        return this.entries.filter( e => e.file.startsWith( prefix)).length;
    }

    // request removal of dataset `path` with all its contents (throws on failure, e.g. for `SnapshotWindow.removePath`)
    requestRemovePath (path) { return this.requestRemove( { path }); }

    selectFile (file) { ui.selectNodePath( this.element, file); }

    // the open image windows of snapshots
    openWindows () { return [...this.windows.values()].map( wi => wi.window).filter( w => w && w.isOpen()); }

    //--- internals

    update () {
        let counts = {}; // path -> { annotated, total }
        for (const e of this.entries) {
            let comps = e.file.split('/');
            for (let i = 1; i < comps.length; i++) {
                let p = comps.slice( 0, i).join('/');
                let c = counts[p] || (counts[p] = { annotated: 0, total: 0 });
                c.total++;
                if (e.labels || e.attributes) c.annotated++;
            }
        }
        let dirData = (path) => {
            let c = counts[path] || { annotated: 0, total: 0 };
            let stamp = this.dirStamps[path] || 0;
            return { isDir: true, path, attributes: stamp > 0, stamp, annotated: c.annotated, total: c.total };
        };
        ui.setPathTree( this.element, this.paths, this.entries, e => e.file, 1, dirData);
        if (this.opts.onChange) this.opts.onChange();
    }

    removeEntries (pred) {
        let n = this.entries.length;
        this.entries = this.entries.filter( e => !pred(e));
        if (this.entries.length != n) this.update();
    }

    // select the node under the pointer before showing the popup menu (its actions refer to the selected node)
    contextMenu (event) {
        let ne = event.target.closest(".ui_node");
        if (ne && ne._uiNode) {
            ui.selectNodePath( this.element, ne._uiNode.collectNamesUp('/'));
            ui.popupMenu( event, document.getElementById( this.id + ".remove").parentElement);
        } else {
            event.preventDefault();
        }
    }

    // remove the selected snapshot (image and annotation files) or dataset path (with all its contents)
    async removeSelected () {
        let node = ui.getSelectedTreeNode( this.element);
        if (!node || !node.data) return;
        let e = node.data;
        let req;

        if (!e.isDir) {
            let desc = this.opts.describe ? this.opts.describe( e) : `"${e.file}"`;
            if (!await dialogs.confirm( `permanently remove snapshot ${desc} with its annotations?`, "Remove Snapshot", "Remove", "Cancel")) return;
            req = { file: e.file };
        } else {
            let prefix = e.path + "/";
            let nPaths = this.paths.filter( p => p.startsWith( prefix)).length;
            if (!await dialogs.confirm( `permanently remove dataset path "${e.path}" with ${e.total} snapshot(s) and ${nPaths} sub-path(s)?`,
                                        "Remove Dataset Path", "Remove", "Cancel")) return;
            req = { path: e.path };
        }

        try {
            await this.requestRemove( req);
        } catch (err) {
            dialogs.alert( `failed to remove ${req.file || req.path}: ${err.message}`, "Remove Snapshot");
        }
    }

    // POST a remove request (`{file}` or `{path}`) to the server and update the tree without waiting for the broadcast
    async requestRemove (req) {
        let response = await fetch( this.opts.removeUrl, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify( req) });
        if (!response.ok) throw new Error( `${response.status} ${await response.text()}`);
        if (req.file) this.removeFile( req.file); else this.removePath( req.path);
    }

    // double click on a tree node: open (or raise) the window of the selected snapshot or directory
    openSelected (event) {
        let node = ui.getSelectedTreeNode( this.element);
        let e = node ? node.data : null;
        if (!e) return;
        let x = event.clientX + 10, y = event.clientY + 10;
        // deferred - otherwise the mouseUp puts the focus back on the tree
        if (e.isDir) setTimeout( () => this.openDirWindow( e.path, x, y), 0); else setTimeout( () => this.openImageWindow( e, x, y), 0);
    }

    async openImageWindow (entry, x, y) {
        let file = entry.file;
        let wi = this.windows.get( file);
        if (wi) {
            if (wi.window && wi.window.isOpen()) wi.window.raise();
            return; // open or still loading
        }
        wi = { window: undefined, stamp: entry.stamp, saving: false, loading: true };
        this.windows.set( file, wi);

        let ann = await this.loadAnnotations( entry);
        wi.loading = false;
        let wopts = {
            rects: ann.rects,
            attributes: ann.attributes,
            saveAction: (data) => this.saveAnnotation( file, data),
            closeAction: () => { if (this.windows.get( file) === wi) this.windows.delete( file); },
            x, y
        };
        if (this.enhancements.length > 0) {
            wopts.imageEnhancements = this.enhancements;
            wopts.imageEnhanceAction = (name) => this.requestEnhancement( file, name);
        }
        if (this.opts.cutUrl) {
            wopts.cutAction = (req) => this.requestCut( file, req, wi.window);
            wopts.nextCutSuffix = () => this.nextCutSuffix( file);
        }
        let w = this.opts.createImageWindow( entry, wopts);
        wi.window = w;
        let current = this.entries.find( e => e.file === file); // might have changed while loading
        if (current) this.checkWindow( current);
    }

    // request a server side enhancement `name` of snapshot `file`. Resolves to the url of the enhanced image
    async requestEnhancement (file, name) {
        let response = await fetch( this.opts.enhanceUrl, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify( { file, name }) });
        if (!response.ok) throw new Error( `${response.status} ${await response.text()}`);
        let res = await response.json();
        return "./" + res.url;
    }

    // the first "__<n>" suffix (n = 1,2,..) for which there is no snapshot `<file>__<n>`
    nextCutSuffix (file) {
        let n = 1;
        while (this.hasFile( `${file}__${n}`)) n++;
        return `__${n}`;
    }

    // store the cut `req.rect` of snapshot `file` as new snapshot `<file><req.suffix>` with the annotation of the window
    // (`req.data`), which is transferred by the server. The new snapshot is opened next to `w`. Throws Errors with the
    // HTTP `status` on failure (409 if the snapshot exists)
    async requestCut (file, req, w=undefined) {
        let body = { file, suffix: req.suffix, rect: req.rect, rects: req.data.rects, attributes: req.data.attributes };
        let response = await fetch( this.opts.cutUrl, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify( body) });
        if (!response.ok) {
            let err = new Error( await response.text());
            err.status = response.status;
            throw err;
        }
        let entry = await response.json();
        this.updateEntry( entry); // don't wait for the broadcast
        this.selectFile( entry.file);

        let r = (w && w.isOpen()) ? w.element.getBoundingClientRect() : undefined;
        this.openImageWindow( entry, r ? r.left + 30 : undefined, r ? r.top + 30 : undefined);
        return entry;
    }

    // load the annotations of a snapshot. Resolves to { rects, attributes } (undefined if there are none)
    async loadAnnotations (entry) {
        let base = "./" + entry.url.replace( /\.[^./]+$/, "");
        let [labels, attributes] = await Promise.all([
            entry.labels ? getText( base + ".txt") : undefined,
            entry.attributes ? getText( base + ".yaml") : undefined
        ]);
        return { rects: labels ? parseYoloLabels( labels) : undefined, attributes };
    }

    async saveAnnotation (file, data) {
        let wi = this.windows.get( file);
        if (!wi) return false;
        wi.saving = true; // ignore our own broadcast while saving
        try {
            let entry = await postWithStamp( this.opts.annotationUrl, { file, rects: data.rects || [], attributes: data.attributes || "" },
                                             wi.stamp, `annotation of ${file}`);
            if (!entry) return false; // cancelled - window keeps its modified state
            wi.stamp = entry.stamp;
            if (wi.window) wi.window.setCaption( null);
            this.updateEntry( entry); // don't wait for the broadcast
        } catch (err) {
            dialogs.alert( `failed to store annotation of ${file}: ${err.message}`, "Snapshot Annotation");
            return false;
        } finally {
            wi.saving = false;
        }
    }

    // update the window of `entry` if the annotation was changed (by another client)
    async checkWindow (entry) {
        let wi = this.windows.get( entry.file);
        if (!wi || !wi.window || !wi.window.isOpen() || wi.saving || wi.loading || entry.stamp === wi.stamp) return;
        let w = wi.window;
        if (w.isModified()) {
            w.setCaption( CHANGED_ON_SERVER); // keep the user's changes, saving will ask to overwrite
        } else {
            wi.loading = true;
            let ann = await this.loadAnnotations( entry);
            wi.loading = false;
            if (w.isModified()) { // user started to edit while we were loading
                w.setCaption( CHANGED_ON_SERVER);
            } else {
                w.setRects( ann.rects);
                w.setAttributes( ann.attributes);
                w.setCaption( null);
                wi.stamp = entry.stamp;
            }
        }
    }

    //--- directory attributes

    async loadDirAttributesTemplate (url) {
        this.dirAttributesPlaceholder = await getText( url);
        if (this.dirAttributesPlaceholder === undefined) console.warn(`cannot load directory attributes template ${url}`);
    }

    dirAttributesUrl (path=undefined) {
        let url = `./dir-attributes/${this.opts.service}/${encodeURIComponent( this.root)}`;
        return path ? `${url}/${path}` : url;
    }

    async openDirWindow (path, x, y) {
        let wi = this.dirWindows.get( path);
        if (wi) {
            if (wi.window && wi.window.isOpen()) wi.window.raise();
            return;
        }
        wi = { window: undefined, stamp: this.dirStamps[path] || 0, saving: false, loading: true };
        this.dirWindows.set( path, wi);

        let attributes = wi.stamp ? await getText( this.dirAttributesUrl( path)) : undefined;
        wi.loading = false;
        wi.window = new AttributesWindow( `${this.root}/${path}`, null,
            () => { if (this.dirWindows.get( path) === wi) this.dirWindows.delete( path); },
            {
                attributes,
                placeholder: this.dirAttributesPlaceholder,
                height: this.opts.dirAttributesHeight,
                saveAction: (attrs) => this.saveDirAttributes( path, attrs),
                x, y
            });
        this.checkDirWindow( path, wi); // might have changed while loading
    }

    async saveDirAttributes (path, attributes) {
        let wi = this.dirWindows.get( path);
        if (!wi) return false;
        wi.saving = true;
        try {
            let res = await postWithStamp( this.dirAttributesUrl(), { path, attributes }, wi.stamp, `attributes of ${path}`);
            if (!res) return false;
            wi.stamp = res.stamp;
            if (wi.window) wi.window.setCaption( null);
            if (res.stamp) this.dirStamps[path] = res.stamp; else delete this.dirStamps[path];
            this.update(); // don't wait for the "paths" broadcast
        } catch (err) {
            dialogs.alert( `failed to store attributes of ${path}: ${err.message}`, "Directory Attributes");
            return false;
        } finally {
            wi.saving = false;
        }
    }

    async checkDirWindow (path, wi) {
        let stamp = this.dirStamps[path] || 0;
        if (!wi.window || !wi.window.isOpen() || wi.saving || wi.loading || stamp === wi.stamp) return;
        let w = wi.window;
        if (w.isModified()) {
            w.setCaption( CHANGED_ON_SERVER);
        } else {
            wi.loading = true;
            let attributes = stamp ? await getText( this.dirAttributesUrl( path)) : "";
            wi.loading = false;
            if (w.isModified()) {
                w.setCaption( CHANGED_ON_SERVER);
            } else {
                w.setAttributes( attributes);
                w.setCaption( null);
                wi.stamp = stamp;
            }
        }
    }
}

function getAnnotations(e, attrSym, lblSym) {
    let s = "";
    if (e.isDir) {
        if  (e.total) s = `${e.annotated}/${e.total}`;
        if (e.attributes) {
            if (s.length > 0) s += " ";
            s += attrSym;
        }
    } else {
        if (e.attributes) s = attrSym;
        if (e.labels) {
            if (s.length > 0) s += " ";
            s += lblSym;
        }
    }

    return s;
}

// the text content of `url` or undefined if it can't be retrieved
async function getText (url) {
    try {
        let response = await fetch( url, { cache: "no-cache" });
        return response.ok ? await response.text() : undefined;
    } catch (e) { return undefined; }
}

// parse the content of a YOLO label file (lines "<class> <x-center> <y-center> <width> <height>" in relative
// coordinates) into label rectangles [{x0,y0,x1,y1,cls}] as used by LabeledImg. Invalid lines are ignored
export function parseYoloLabels (text) {
    let rects = [];
    for (const line of (text || "").split("\n")) {
        let v = line.trim().split(/\s+/).map( Number);
        if (v.length >= 5 && v.every( Number.isFinite)) {
            let [cls, cx, cy, w, h] = v;
            rects.push( { x0: cx - w/2, y0: cy - h/2, x1: cx + w/2, y1: cy + h/2, cls });
        }
    }
    return rects;
}

// is the element a text input (in which case we should not intercept keys)
function isTextInput (e) {
    return e && (e.tagName === "TEXTAREA" || e.tagName === "INPUT" || e.isContentEditable);
}

// valid filename suffixes of cut images: one or more "__<group>" with [A-Za-z0-9-] words separated by single '_'
export const CUT_SUFFIX_RE = /^(__[A-Za-z0-9-]+(_[A-Za-z0-9-]+)*)+$/;

// the next suffix after `suffix`: "__<n>" -> "__<n+1>", "<s>" -> "<s>_2" (and then "<s>_3" ...)
function incrementSuffix (suffix) {
    let m = suffix.match( /^(.*_)(\d+)$/);
    return m ? `${m[1]}${Number( m[2]) + 1}` : `${suffix}_2`;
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
