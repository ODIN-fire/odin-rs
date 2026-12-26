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
// for `isModified()`. Since "save" does not close the window it is followed by a "close" button (closing a window
// with unsaved changes has to be confirmed, like with the titlebar close button)
export const SaveableImg = (Base) => class extends Base {
    constructor (...args) {
        super( ...args);

        this.saveAction = this.opts.saveAction;
        this.addControls( ui.HorizontalSpacer(0.5), ui.Button("save", ()=>this.save()), ui.Button("close", ()=>this.close()));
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
// Directory rows show if the directory has attributes (✎) and how many of the snapshots below it (all levels) are
// annotated (labels or attributes). Double clicking a snapshot opens its image window, double clicking a directory its
// attributes window. Open windows are updated if the annotation is changed by another client, unless they have unsaved
// changes (in which case they show a notice and saving asks if the other changes should be overwritten). Removing a
// snapshot or path only updates the tree (images are invariant, open windows stay open).
// `opts`:
//   service         - MOD_PATH of the server side SpaService (for directory attribute routes)
//   annotationUrl   - POST url to store snapshot annotations (`{file, rects, attributes, stamp}`, returns the new entry)
//   removeUrl       - POST url to remove a snapshot (`{file}`) or a dataset path (`{path}`)
//   createImageWindow(entry, wopts) - create the AnnotationImageWindow (or subclass) for `entry`. `wopts` contains
//                     `rects`, `attributes`, `saveAction`, `closeAction`, `x` and `y`, which have to be passed on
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
        let w = this.opts.createImageWindow( entry, {
            rects: ann.rects,
            attributes: ann.attributes,
            saveAction: (data) => this.saveAnnotation( file, data),
            closeAction: () => { if (this.windows.get( file) === wi) this.windows.delete( file); },
            x, y
        });
        wi.window = w;
        let current = this.entries.find( e => e.file === file); // might have changed while loading
        if (current) this.checkWindow( current);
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
