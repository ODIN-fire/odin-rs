# odin_image

`odin_image` is the image processing utility crate of ODIN. It wraps and extends the
[image](https://crates.io/crates/image) and [imageproc](https://crates.io/crates/imageproc) crates with functions that
are shared between other ODIN crates (e.g. `odin_lookout` for webcam images and `odin_orbital` for satellite snapshots):

- general image functions (`lib.rs`): luma conversion, histogram equalization, image comparison, tiling (sub-image
  iteration, tile grids and masks), horizon detection, focus/fractal dimension/compressibility metrics, HSV and
  gray/white statistics, text drawing with the default font
- `smoke`: detection of smoke patterns from tiled image statistics
- `ocr` (feature `ocr`): text recognition of image overlays (e.g. camera names and timestamps)
- `super_res`: super resolution (upscaling) of images with configurable models, either in-process ONNX models (feature
  `onnx`, see `odin_onnx::img2img`) or external programs

### Features

| feature    | |
|------------|---|
| `ocr`      | text recognition with PP-OCR models and MNN inference (`ocr-rs` crate) |
| `ocr_metal`| `ocr` with Metal GPU acceleration (macOS) |
| `onnx`     | in-process ONNX super resolution models (`odin_onnx`, i.e. the `ort` ONNX runtime). Without it `super_res` only supports external programs |
| `binaries` | builds the command line tools in `src/bin/` (e.g. `super_res`, `blur`, `rgb_equalize`, `detect_smoke`) |

`odin_lookout` and `odin_orbital` enable `onnx` by default (their own `onnx` feature), `odin_lookout` also `ocr`.

### Data directory

The resources of `odin_image` are not part of the repository. They are located in `$ODIN_ROOT/data/odin_image/`.
Models are always task specific, hence each task (OCR, super resolution, ..) has its own model directory, i.e. code
that loads models of a task only has to look into its directory (e.g. all `*.ron` files in `super_res/` are super
resolution model descriptions):

```text
$ODIN_ROOT/data/odin_image/
├── DejaVuSansMono.ttf                 default font for drawing text into images (load_default_font)
├── ocr/                               OCR models (feature "ocr", see ocr::default_ocr_model_dir)
│   ├── PP-OCRv6_small_det.mnn         text detection model
│   ├── PP-OCRv6_small_rec.mnn         text recognition model
│   └── ppocr_keys_v6_small.txt        character set of the recognition model
└── super_res/                         super resolution models (see super_res::default_super_res_model_dir)
    ├── <name>.ron                     model description (SuperResModelConfig)
    ├── <model-file>.onnx              ONNX model (with optional external weights file, e.g. <model-file>.data)
    └── ..
```

Missing resources only disable the respective function: without `ocr/` models OCR fails to initialize, without a
`super_res/` directory there are no super resolution models.

## Super resolution models

Each model in `$ODIN_ROOT/data/odin_image/super_res/` is described by a `<name>.ron` file that is deserialized into a
`super_res::SuperResModelConfig`. The file stem is the model **name**, which is used in derived filenames (e.g.
`<snapshot>__sr-<name>.jpg`) and hence has to consist of ASCII alphanumeric characters, `_` and `-` (without `__` and
not starting or ending with `_`). Hidden files (e.g. `._*` files of external drives) are ignored.

| field               | type            | default    | |
|---------------------|-----------------|------------|---|
| `label`             | String          | required   | short name shown to users (e.g. in the "img" choice of image windows) |
| `info`              | String          | none       | description shown once the upscaled image is displayed (e.g. architecture and license) |
| `scale`             | u32             | required   | upscale factor of the model (e.g. 4). ONNX outputs are checked against it |
| `targets`           | [String]        | `[]` (all) | kinds of images the model is announced for: `"webcam"` (odin_lookout snapshots) and/or `"satellite"` (odin_orbital snapshots) |
| `max_output_pixels` | u64             | 64000000   | inputs with more than `max_output_pixels / scale²` pixels are rejected (8000x8000 output pixels are 256MB as RGBA image in browsers) |
| `backend`           | SuperResBackend | required   | `Onnx(..)` or `External(..)`, see below |

### ONNX backend

```ron
SuperResModelConfig(
    label: "general 4x",
    info: "4x Real-ESRGAN general v3 (BSD-3)",
    scale: 4,
    targets: ["webcam", "satellite"],
    backend: Onnx( file: "real_esrgan_general_x4v3.onnx", tiling: ( tile: 256, overlap: 16, threads: 0 ) ),
)
```

- `file`: the model file, relative to the model directory. External weights (e.g. a `.data` file) have to be next to it
- `tiling` (optional, `odin_onnx::img2img::Img2ImgConfig`): `tile` is the width/height of the tile cores in input pixels
  (default 256, ignored for models with fixed input sizes), `overlap` the context pixels added on each side of a tile
  that are discarded in the output (default 16, avoids seams), `threads` the number of inference threads (default 0,
  i.e. the ONNX runtime default)

Models need a single `[1,3,H,W]` float input and a single `[1,3,H*scale,W*scale]` float output with RGB values in
\[0,1\], which is the common format of PyTorch super resolution models exported to ONNX (e.g. Real-ESRGAN, RealPLKSR or
DAT exports). Inputs can have dynamic or fixed sizes (fixed size tiles are padded with replicated border pixels).
ONNX models are loaded on their first use and then kept in memory. This backend requires the `onnx` feature.

A tested model is the Real-ESRGAN general x4v3 ONNX export of the Qualcomm AI Hub (BSD-3, fixed 128x128 input, about
1.6s for a 1454x814 webcam image on an M-series CPU in release builds):
`https://qaihub-public-assets.s3.us-west-2.amazonaws.com/qai-hub-models/models/real_esrgan_general_x4v3/releases/v0.70.0/real_esrgan_general_x4v3-onnx-float.zip`
(copy both the `.onnx` and the `.data` file into the model directory). Note that inference is about 15x slower in
debug builds.

### External backend

```ron
SuperResModelConfig(
    label: "upscayl standard",
    scale: 4,
    targets: ["webcam"],
    backend: External(
        cmd: "$ODIN_ROOT/bin/upscayl-bin",
        args: "-i {input} -o {output} -s {scale} -m {model_dir} -n upscayl-standard-4x",
        timeout: "10m"
    ),
)
```

The fields of `External(..)` are those of an `odin_common::process::ExtProcConfig` (the common configuration of
external programs run by ODIN), written without the `ExtProcConfig` struct name:

- `cmd`: the executable, either a path or a name that is looked up in `PATH`. Env vars such as `$ODIN_ROOT` are
  expanded
- `args`: the argument template - whitespace separated arguments (it can span several lines) with env vars (`$NAME`
  or `${NAME}`) and the variables `{input}` (input image path), `{output}` (output image path, the format is
  determined by its extension), `{scale}` and `{model_dir}`. Variables are also replaced inside of arguments (e.g.
  `--output={output}`), other variables are rejected when the model is loaded
- `timeout` (optional, default `"10m"`): the program is killed if it takes longer
- `short_name`, `description` (optional): not needed here (the model has `label` and `info`)

The program runs without stdin and stdout. It has to create the output file and exit with status 0, otherwise the
last line of its stderr output is reported as error. This is the way to use programs that are not linked into ODIN
(e.g. AGPL licensed `upscayl-bin` or GPU based tools such as `repixel-cli`). Programs that derive their output name
from the input (such as `repixel-cli` with `--suffix`) need a wrapper script that writes `{output}`.

### Availability and processing

`super_res::super_res_registry()` loads the model directory once per process. Only models whose resources exist (model
file or program) are listed - invalid descriptions (syntax errors, invalid names, missing files or programs, ONNX
models without the `onnx` feature) are reported on the console and skipped. Servers announce the models of their
target (`SuperResRegistry::model_infos(target)`, `[{name, label, scale, info}]`) to clients, i.e. adding or removing
models requires a server restart.

`SuperResRegistry::upscale(name, src, dst)` is blocking and processes one request at a time (models use all cores).
Outputs are written to a temporary `<dst-stem>.tmp.<ext>` file next to `dst` that is renamed once complete, i.e. `dst`
only exists if it is complete. JPEG outputs are written with quality 95.

Super resolution models are trained on photos. On satellite images they smooth textures and can invent detail, hence
their images are for viewing only and never replace the original images (snapshot servers store them as separate
`<file>__sr-<name>.<ext>` files, see `odin_server::add_snapshot_super_res_route`).

### Trying models

The `super_res` tool lists the available models of a model directory and upscales single images:

```shell
cargo run --release -p odin_image --features binaries,onnx --bin super_res -- --list
cargo run --release -p odin_image --features binaries,onnx --bin super_res -- realesr-general-x4v3 in.jpg out.jpg
```

`--model-dir <dir>` uses another directory than `$ODIN_ROOT/data/odin_image/super_res`, e.g. to try models before they are
announced to clients.
