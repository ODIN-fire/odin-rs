#
# Copyright 2026 Peter Mehlitz
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#    http://apache.org
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.
#

"""generate the grayscale odin_* crate dependency diagram used in structure.md

usage (from any directory):  python3 odin_book/doc/mkdeps.py [<output.svg>]
(default output is odin_book/src/img/odin-crate-deps.svg). Requires cargo and Graphviz (`tred`, `dot`) in the PATH,
otherwise only uses the Python standard library.

The graph contains all workspace crates with an `odin_` prefix (except odin_book) and their normal (non-dev, non-build)
odin_* dependencies. It is transitively reduced with `tred` so that it only shows edges that are not implied by other
edges. Optional (feature) dependencies are dashed. Crates are shaded by category: SYSTEM and INFRA are listed below,
crates with a `src/main.rs` are applications, all others are domain crates. Update the sets if crates are added or
change their role.
"""
import json, os, re, subprocess, sys

SYSTEM = { "odin_build", "odin_macro", "odin_action", "odin_common", "odin_job", "odin_actor", "odin_server" }
INFRA = { "odin_gdal", "odin_image", "odin_dem", "odin_cesium", "odin_share", "odin_scrub", "odin_wx", "odin_onnx" }
EXCLUDED = { "odin_book" }

# node attributes per category (grayscale)
STYLE = {
    "system": 'fillcolor="#505050", fontcolor="white"',
    "infra":  'fillcolor="#a8a8a8"',
    "domain": 'fillcolor="#e4e4e4"',
    "app":    'fillcolor="white", penwidth=2.0',
}

BOOK_DIR = os.path.dirname( os.path.dirname( os.path.abspath( __file__)))  # odin_book/
WS_DIR = os.path.dirname( BOOK_DIR)                                         # workspace root
DEFAULT_OUTPUT = os.path.join( BOOK_DIR, "src", "img", "odin-crate-deps.svg")


def run (args, input=None):
    try:
        return subprocess.run( args, input=input, capture_output=True, text=True, check=True, cwd=WS_DIR).stdout
    except FileNotFoundError:
        sys.exit( f"error: '{args[0]}' not found (requires cargo and Graphviz)")
    except subprocess.CalledProcessError as e:
        sys.exit( f"error: '{' '.join(args)}' failed:\n{e.stderr}")


def category (pkg):
    name = pkg["name"]
    if name in SYSTEM: return "system"
    if name in INFRA: return "infra"
    if os.path.isfile( os.path.join( os.path.dirname( pkg["manifest_path"]), "src", "main.rs")): return "app"
    return "domain"


def dot_source (meta):
    pkgs = sorted( [p for p in meta["packages"] if p["name"].startswith("odin_") and p["name"] not in EXCLUDED],
                   key=lambda p: p["name"])
    names = { p["name"] for p in pkgs }

    lines = [
        "digraph odin {",
        '  rankdir=TB; nodesep=0.15; ranksep=0.6; bgcolor="white";',
        '  node [shape=box, style="rounded,filled", fontname="Helvetica", fontsize=11, color="#404040", penwidth=1.0, height=0.3];',
        '  edge [color="#808080", arrowsize=0.6];',
    ]
    for p in pkgs:
        lines.append( f"  {p['name']} [{STYLE[category(p)]}];")
    for p in pkgs:
        deps = { (d["name"], bool( d.get("optional"))) for d in p["dependencies"] if d["name"] in names and d["kind"] is None }
        for (dep, is_optional) in sorted( deps):
            lines.append( f"  {p['name']} -> {dep}{' [style=dashed]' if is_optional else ''};")
    lines.append("}")
    return "\n".join( lines) + "\n"


def main ():
    output = sys.argv[1] if len( sys.argv) > 1 else DEFAULT_OUTPUT

    meta = json.loads( run( ["cargo", "metadata", "--format-version", "1", "--no-deps"]))
    reduced = run( ["tred"], dot_source( meta))
    svg = run( ["dot", "-Tsvg"], reduced)

    # drop comments (the Graphviz version header and per node/edge comments) to avoid version-only diffs
    svg = re.sub( r"<!--.*?-->\n", "", svg, flags=re.DOTALL)

    with open( output, "w") as f:
        f.write( svg)
    print( f"wrote {output}")


if __name__ == "__main__":
    main()
