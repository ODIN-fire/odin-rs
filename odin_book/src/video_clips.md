# Video Clips

Crates with user interfaces can provide scripts that record short demo video clips (e.g. for the gallery of the
ODIN web site). The scripts drive a headless Chrome through the [Chrome DevTools Protocol](https://chromedevtools.github.io/devtools-protocol/)
(CDP) against a running ODIN server and record it in real time, i.e. live data updates are part of the clip.
Clips show captions and an enlarged overlay cursor that highlights the points of interaction (clicks have a ripple
effect).

Requirements are `node` >= 22 (for its built-in WebSocket and fetch), Google Chrome (the path can be set with the
`CHROME` environment variable) and `ffmpeg` with `libx264`.

## shared support

The common functions are in `odin_book/doc/clip/`:

- `rec.mjs` - generic CDP browser driving and recording: Chrome launch (headless with GPU rendering and a temporary
  profile, unless a Chrome with remote debugging is already running on the given port), page attachment, mouse and
  key input, the overlay cursor, captions and title cards, and the `Recorder` that converts the screencast into a
  constant frame rate H.264 video. The recorder can be paused - paused periods (e.g. waiting for new data) are cut
  from the video
- `odin_clip.mjs` - ODIN specific support on top of it:
  - `runClip({scenario, out, ready, prep, record})` handles the command line, launches the browser, loads the
    scenario, runs the (not recorded) `prep` phase on a new page and records the `record` phase
  - `Clip` provides captions (keys of the scenario `captions` object), cut waits (`waitCut`, `waitChangeCut`), animated
    interactions with `odin_server/ui.js` components (`openWindow`, `togglePanel`, `clickButton`, `toggleCheckBox`,
    `choose`, `slide`, `dblclickRow`, `pickRect` ..) and Cesium camera moves (`flyTo`, `flyBox`, `orbit`)
  - in-page finders for `ui.js` elements (`window.__odin`, e.g. `__odin.button(wid, label)`) and camera helpers
    (`window.__cam`)

## crate clip scripts

Clip scripts are kept in the `doc/clip/` directory of the respective crate (e.g. `odin_nexrad/doc/clip/`). They
consist of

- the clip script (e.g. `nexrad_clip.mjs`) with a "UI bindings" section that holds all dependencies on the user
  interface of the crate (window id, element ids, panel titles, button labels, list columns), followed by the `prep`
  and `record` action sequences
- one or more scenario files (e.g. `norcal_storm.mjs`) with everything that depends on location, data and wording:
  server URL, video size, areas and views, names, durations and all captions. Scenarios are copied and adapted to
  record the same clip for other locations or data situations

All clip scripts support the same options:

```sh
node <crate>_clip.mjs [--scenario <file.mjs>] [--url <page-url>] [--out <file.mp4>] [--web <file.mp4>] [--port <cdp-port>] [--skip-prep]
```

`--web` also creates a smaller version for web pages, `--skip-prep` records from an already prepared page of a running
browser. Note that clips can change server state (e.g. computed data products), which is shared with other users of
the same server.

## recording quality

The page is rendered with a device pixel ratio of 2 (scenario `pixelRatio`), which the screencast scales down to the
inner window size (scenario `width` and `height`). This supersampling gives smoother lines and text, similar to the
manual screen recording of `odin_cesium` (alt+shift+PrintScreen). Frames are captured as PNG (scenario `frameFormat`)
to avoid JPEG artifacts around thin colored lines and small text, and are encoded as H.264 in limited range BT.709
(crf 16, web versions crf 23).
