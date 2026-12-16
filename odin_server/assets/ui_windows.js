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
// Functionality is added by class expression mixins (`TrackableImg`, `LabeledImg`, `SaveableImg`, `AttributedImg`) that
// can be combined, e.g. `class MyWindow extends SaveableImg( LabeledImg( ImageWindow)) {..}`. Mixins add their controls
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

        e.closeCheck = () => this.confirmClose(); // called by the titlebar close button before closing
        imageWindows.add( this);
        e.closeAction = () => { // called by ui.closeWindow/removeWindow
            imageWindows.delete( this);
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

        // `opts.showBelow`: an (edited) ImageWindow that should stay on top of this one
        let below = this.opts.showBelow;
        if (below && below.isOpen && below.isOpen()) below.raise();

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

// mixin that adds a "track viewpoint" checkbox (opts: `trackAction`). If checked, mouse positions over the image are shown with a vertical
// and a horizontal line and reported as `trackAction({x, y, width, height, isFrozen})`, with x,y relative to the image
// center in [-1,1] (x positive to the right, y positive upwards) and width,height being the image size in pixels.
// Clicking on the image freezes/unfreezes the current position, Esc exits tracking mode. `trackAction(undefined)` is
// called when tracking is stopped or the mouse leaves the image (unless the position is frozen). The current position
// is reported again if the image is changed (e.g. to update camera dependent viewpoint displays)
export const TrackableImg = (Base) => class extends Base {
    constructor (...args) {
        super( ...args);

        this.trackAction = this.opts.trackAction;
        this.isTracking = false;
        this.isFrozen = false;
        this.trackPos = undefined; // { x, y } relative to image center in [-1,1]

        this.vLine = this.createTrackLine();
        this.hLine = this.createTrackLine();
        this.addOverlay( this.vLine);
        this.addOverlay( this.hLine);

        this.cbTrack = ui.CheckBox("track viewpoint", (e)=>this.setTracking( ui.isCheckBoxSelected(e.target)));
        this.addControls( ui.HorizontalSpacer(1), this.cbTrack);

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
            ui.HorizontalSpacer(1),
            ui.RowContainer()( // so that label buttons wrap as a group
                ui.Button("add", ()=>this.addRect()),
                (this.delButton = ui.Button("del", ()=>this.deleteSelected())),
                ui.Button("clear", ()=>this.clearRects())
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
// for `isModified()`
export const SaveableImg = (Base) => class extends Base {
    constructor (...args) {
        super( ...args);

        this.saveAction = this.opts.saveAction;
        this.addControls( ui.HorizontalSpacer(1), ui.Button("save", ()=>this.save()));
    }

    async save () {
        if (this.saveAction) {
            let data = this.saveData();
            if ((await this.saveAction( data)) !== false) this.setUnmodified();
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

// an ImageWindow to annotate images with viewpoint tracking, labeling rectangles, YAML attributes and a "save" button
// that calls `opts.saveAction({image, rects, attributes})`. Supported opts are those of the respective mixins
// (`trackAction`, `rects`, `saveAction`, `attributes`, `attributesTemplate`, `attributesLang`, `attributesHeight`,
// `attributesPlaceholder`)
export class AnnotationImageWindow extends AttributedImg( SaveableImg( LabeledImg( TrackableImg( ImageWindow)))) {
    constructor (title, id, closeAction, imgUri, caption=undefined, opts={},
                 viewerWidth=600, viewerHeight=600, x=undefined, y=undefined,
                 minScale=0, maxScale=2.0, scaleStep=0.05) {
        super( title, id, closeAction, imgUri, caption, viewerWidth, viewerHeight, x, y, minScale, maxScale, scaleStep,
               { attributesTemplate: "yaml-highlight", attributesLang: "YAML", ...opts });
    }
}

// is the element a text input (in which case we should not intercept keys)
function isTextInput (e) {
    return e && (e.tagName === "TEXTAREA" || e.tagName === "INPUT" || e.isContentEditable);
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
