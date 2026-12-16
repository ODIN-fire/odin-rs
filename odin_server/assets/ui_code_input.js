/*
 * Copyright 2026 Peter Mehlitz
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *    http://apache.org
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

// we don't have to import code_input.js here since it is a script. This module can also be imported if the code-input
// library is not loaded (i.e. the CodeService is not used), in which case CodeInputs are plain textareas without
// syntax highlighting
import * as ui from "../odin_server/ui.js";

const hasCodeInput = (typeof codeInput !== "undefined");

export function isCodeInputAvailable() {
    return hasCodeInput;
}

// create a code input element for the given (registered) template and language.
// If `placeholder` is set it is shown grayed out while the input is empty (it is not part of the input value, i.e. it
// is not returned by `getCode(..)`). This is typically a template of the respective format. Typing the
// `placeholderKey` (default "Alt+Enter", or e.g. "Ctrl+Enter", "Alt+Shift+P") into the empty input turns the placeholder
// into regular input (that can then be edited). Note the placeholder defaults to the language name if not set
export function CodeInput(eid, template, lang, width, height, placeholder=undefined, placeholderKey="Alt+Enter") {
    let e = document.createElement( hasCodeInput ? "code-input" : "textarea");
    e.classList.add("ui_code_input");
    if (!hasCodeInput) e.classList.add("ui_textarea");

    if (placeholder) e.setAttribute("placeholder", placeholder); // code-input syncs it to its textarea
    if (placeholderKey) {
        let keySpec = parseKeySpec( placeholderKey);
        // capture phase so that we get it before the textarea handlers (e.g. the indent plugin)
        e.addEventListener("keydown", (event) => {
            if (matchesKeySpec( event, keySpec) && usePlaceholder(e)) {
                event.preventDefault();
                event.stopPropagation();
            }
        }, true);
    }

    if (eid) e.id = eid;
    // needs to use setAttribute as those are intercepted
    e.setAttribute("template", template);
    e.setAttribute("language", lang);
    e.spellcheck = false;

    if (width) {
        e.style.minWidth = width;
        e.style.maxWidth = width;
    }
    if (height) {
        e.style.minHeight = height;
        e.style.maxHeight = height;
    }

    // make sure we scroll to keep the cursor visible
    e.addEventListener("input", () => {
        e.scrollTop = e.scrollHeight;
    });

    return e;
}

function initializeCodeInput(e) {
    if (e.tagName !== "TEXTAREA" && e.children.length == 0) {
        let te = document.createElement("textarea");
        te.classList.add("ui_textarea");
        te.dataset.codeInputFallback = true;
        e.appendChild(te);
    }
}
ui.registerUiClassInitializer("ui_code_input", initializeCodeInput);

export function setCode(o, code) {
    let e = getCodeInput(o);
    let ta = textArea(e);
    if (ta) {
        ta.value = code ? code : "";
        if (ta !== e && e.update instanceof Function) e.update(); // re-highlight
    }
}

// set (or remove if null/empty) the placeholder text that is shown while the input is empty
export function setPlaceholder(o, placeholder) {
    let e = getCodeInput(o);
    if (placeholder) e.setAttribute("placeholder", placeholder); else e.removeAttribute("placeholder");
}

export function getPlaceholder(o) {
    return getCodeInput(o).getAttribute("placeholder");
}

// turn the placeholder text into regular input if the input is empty. Returns true if the placeholder was used
export function usePlaceholder(o) {
    let e = getCodeInput(o);
    let placeholder = e.getAttribute("placeholder");
    let ta = textArea(e);
    if (placeholder && ta && ta.value.length == 0) {
        setCode(e, placeholder);
        ta.setSelectionRange(0, 0); // start editing at the top
        ta.dispatchEvent(new Event("input", { bubbles: true })); // notify listeners as if it was typed
        e.scrollTop = 0; // the input listener scrolls to the end, but we start editing at the top
        ta.scrollTop = 0;
        return true;
    }
    return false;
}

// "Ctrl+Shift+Enter" -> { key: "enter", ctrl: true, shift: true, alt: false, meta: false }
function parseKeySpec(spec) {
    let parts = spec.split("+").map( p => p.trim().toLowerCase());
    let key = parts.pop();
    return { key, ctrl: parts.includes("ctrl"), shift: parts.includes("shift"), alt: parts.includes("alt"),
             meta: parts.includes("meta") || parts.includes("cmd") };
}

function matchesKeySpec(event, ks) {
    return event.key.toLowerCase() === ks.key && event.ctrlKey === ks.ctrl && event.shiftKey === ks.shift &&
           event.altKey === ks.alt && event.metaKey === ks.meta;
}

export function clearCode(o) {
    setCode(o, null);
}

export function getCode(o) {
    let ta = textArea( getCodeInput(o));
    return ta ? ta.value : null;
}

// the textarea that holds the source (code-input element or plain textarea fallback)
function textArea(e) {
    if (!e) return null;
    if (e.tagName === "TEXTAREA") return e;
    return e.textareaElement || e.querySelector("textarea");
}

function getCodeInput(o) {
    let e = ui.elementOf(o);
    if (e && e.classList.contains("ui_code_input")) {
        return e;
    }
    throw "not a code-input";
}

//--- standard highlighters

// register a template if the code-input library is loaded. `createTemplate` is a function since templates and plugins
// can only be instantiated with the library
function registerTemplate(name, createTemplate) {
    if (hasCodeInput) codeInput.registerTemplate( name, createTemplate());
}

function escapeHtml(str) {
  return str
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

//--- Fortran NameList parser

// One master regex, alternatives ordered so quotes/comments are
// matched whole before anything inside them can be mistaken for code.
const NML_TOKEN_RE = /(?<comment>![^\n]*)|(?<string>'(?:[^']|'')*'|"(?:[^"]|"")*")|(?<nlend>&END\b)|(?<nlstart>&[A-Za-z_]\w*)|(?<slash>\/)|(?<boolean>\.(?:TRUE|FALSE|T|F)\.)|(?<number>[+-]?(?:\d+\.\d*|\.\d+|\d+)(?:[dDeE][+-]?\d+)?)|(?<ident>[A-Za-z_]\w*)|(?<op>[=,():*])/gi;

function highlightNamelist(resultElement) {
    // resultElement is the <code> inside <pre>. code-input has already set
    // its innerHTML to the escaped raw text before calling this function;
    // textContent gives us the raw (decoded) source back regardless.
    const source = resultElement.textContent;

    let html = "";
    let lastIndex = 0;
    let match;

    NML_TOKEN_RE.lastIndex = 0;
    while ((match = NML_TOKEN_RE.exec(source)) !== null) {
        if (match.index > lastIndex) {
            html += escapeHtml(source.slice(lastIndex, match.index));
        }

        const g = match.groups;
        const text = escapeHtml(match[0]);

        if (g.comment) html += `<span class="token-comment">${text}</span>`;
        else if (g.string) html += `<span class="token-string">${text}</span>`;
        else if (g.nlend)
            html += `<span class="token-namelist-delim">${text}</span>`;
        else if (g.nlstart)
            html += `<span class="token-namelist-delim">${text}</span>`;
        else if (g.slash)
            html += `<span class="token-namelist-delim">${text}</span>`;
        else if (g.boolean)
            html += `<span class="token-boolean">${text}</span>`;
        else if (g.number) html += `<span class="token-number">${text}</span>`;
        else if (g.ident) html += `<span class="token-variable">${text}</span>`;
        else if (g.op) html += `<span class="token-operator">${text}</span>`;

        lastIndex = NML_TOKEN_RE.lastIndex;
    }
    html += escapeHtml(source.slice(lastIndex));

    resultElement.innerHTML = html;
}

function instantiateNmlIndent() {
    // (defaultSpaces, numSpaces, bracketPairs, escTabToChangeFocus)
    // 4-space indentation; { } and [ ] auto-indent/unindent, which
    // covers JSON's only two bracket types.
    return new codeInput.plugins.Indent(true, 4, true);
}

registerTemplate( "nml-highlight", () => new codeInput.Template(highlightNamelist, true, true, false, [ instantiateNmlIndent() ])
);

// [ new codeInput.plugins.Indent(true, 2) ]

//--- JSON parsing

const JSON_TOKEN_RE = /(?<string>"(?:\\.|[^"\\])*")|(?<number>-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)|(?<keyword>true|false|null)|(?<punct>[{}\[\],:])/g;

function highlightJson(resultElement) {
  // resultElement is the <code> inside <pre>. code-input has already set
  // its innerHTML to the escaped raw text before calling this function;
  // textContent gives us the raw (decoded) source back regardless.
  const source = resultElement.textContent;

  let html = "";
  let lastIndex = 0;
  let match;

  JSON_TOKEN_RE.lastIndex = 0;
  while ((match = JSON_TOKEN_RE.exec(source)) !== null) {
    if (match.index > lastIndex) {
      html += escapeHtml(source.slice(lastIndex, match.index));
    }

    const g = match.groups;
    const text = escapeHtml(match[0]);

    if (g.string) {
      // A string is a "key" if, skipping whitespace, the next
      // character after it is a colon.
      let i = JSON_TOKEN_RE.lastIndex;
      while (i < source.length && /\s/.test(source[i])) i++;
      const isKey = source[i] === ":";
      html += `<span class="${isKey ? "token-key" : "token-string"}">${text}</span>`;
    } else if (g.number) {
      html += `<span class="token-number">${text}</span>`;
    } else if (g.keyword) {
      const cls = match[0] === "null" ? "token-const" : "token-boolean";
      html += `<span class="${cls}">${text}</span>`;
    } else if (g.punct) {
      html += `<span class="token-punctuation">${text}</span>`;
    }

    lastIndex = JSON_TOKEN_RE.lastIndex;
  }
  html += escapeHtml(source.slice(lastIndex));

  resultElement.innerHTML = html;
}

function instantiateJsonIndent() {
    // (defaultSpaces, numSpaces, bracketPairs, escTabToChangeFocus)
    // 4-space indentation; { } and [ ] auto-indent/unindent, which
    // covers JSON's only two bracket types.
    return new codeInput.plugins.Indent(true, 4, { "{": "}", "[": "]" }, true);
}

registerTemplate( "json-highlight", () => new codeInput.Template( highlightJson, true, true, false, [ instantiateJsonIndent() ])
);


//--- WKT parsing

const WKT_TOKEN_RE = /(?<srid>SRID\s*=\s*\d+\s*;)|(?<geomtype>\b(?:MULTIPOLYGON|MULTILINESTRING|MULTIPOINT|GEOMETRYCOLLECTION|POLYHEDRALSURFACE|COMPOUNDCURVE|CURVEPOLYGON|CIRCULARSTRING|MULTICURVE|MULTISURFACE|LINESTRING|POLYGON|TRIANGLE|POINT|TIN)\b)|(?<dim>\b(?:ZM|Z|M)\b)|(?<empty>\bEMPTY\b)|(?<number>-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)|(?<punct>[(),])/gi;

function highlightWkt(resultElement) {
  // resultElement is the <code> inside <pre>. code-input has already set
  // its innerHTML to the escaped raw text before calling this function;
  // textContent gives us the raw (decoded) source back regardless.
  const source = resultElement.textContent;

  let html = "";
  let lastIndex = 0;
  let match;

  WKT_TOKEN_RE.lastIndex = 0;
  while ((match = WKT_TOKEN_RE.exec(source)) !== null) {
    if (match.index > lastIndex) {
      html += escapeHtml(source.slice(lastIndex, match.index));
    }

    const g = match.groups;
    const text = escapeHtml(match[0]);

    if (g.srid)          html += `<span class="token-key">${text}</span>`;
    else if (g.geomtype) html += `<span class="token-key">${text}</span>`;
    else if (g.dim)      html += `<span class="token-operator">${text}</span>`;
    else if (g.empty)    html += `<span class="token-key">${text}</span>`;
    else if (g.number)   html += `<span class="token-number">${text}</span>`;
    else if (g.punct)    html += `<span class="token-punctuation">${text}</span>`;

    lastIndex = WKT_TOKEN_RE.lastIndex;
  }
  html += escapeHtml(source.slice(lastIndex));

  resultElement.innerHTML = html;
}

registerTemplate( "wkt-highlight", () => new codeInput.Template(highlightWkt, true, true, false, [])
);

//--- YAML parsing

// YAML is line oriented with context dependent plain (unquoted) scalars, i.e. we only highlight what can be
// recognized locally: comments, document markers, mapping keys (plain or quoted, followed by ': ' or ':' at line end),
// quoted strings, anchors/aliases, tags, block scalar indicators, sequence/flow indicators and complete plain scalar
// values that are numbers, booleans or null. Alternatives are ordered so that comments and quoted strings are matched
// whole. Block scalar content ('|' or '>' followed by more indented lines) is highlighted as string. Note this is a
// highlighter, not a validator (e.g. 'a: b: c' highlights 'b' as a key)
const YAML_VALUE_END = String.raw`(?=[ \t]*(?:#|,|\]|\}|$))`;  // end of a complete scalar value
const YAML_VALUE_START = String.raw`(?<=^|[\s\[{,])`;        // start of a scalar value (after ': ', '- ', flow start..)
const YAML_TOKEN_RE = new RegExp([
    String.raw`(?<comment>(?:^|(?<=\s))#[^\n]*)`,
    String.raw`(?<docmark>^(?:---|\.\.\.)(?=\s|$))`,
    String.raw`(?<qstring>"(?:\\.|[^"\\\n])*"|'(?:[^'\n]|'')*')`,
    String.raw`(?<key>[^\s#\-?:,\[\]{}&*!|>'"%@\x60][^\n#:,\[\]{}]*?(?=[ \t]*:(?:\s|$)))`,
    String.raw`(?<anchor>[&*][^\s,\[\]{}]+)`,
    String.raw`(?<tag>![^\s,\[\]{}]*)`,
    String.raw`(?<block>[|>][-+]?\d*(?=[ \t]*(?:#|$)))`,
    String.raw`(?<keyword>${YAML_VALUE_START}(?:true|True|TRUE|false|False|FALSE|null|Null|NULL|~)${YAML_VALUE_END})`,
    String.raw`(?<number>${YAML_VALUE_START}(?:[-+]?(?:\d[\d_]*(?:\.\d*)?|\.\d+)(?:[eE][-+]?\d+)?|0x[0-9a-fA-F]+|0o[0-7]+|[-+]?\.(?:inf|Inf|INF)|\.(?:nan|NaN|NAN))${YAML_VALUE_END})`,
    String.raw`(?<punct>^[ \t]*-(?=\s|$)|(?<=\s)-(?=\s)|[\[\]{},]|:(?=\s|$))`
].join("|"), "gm");

function highlightYaml(resultElement) {
    // resultElement is the <code> inside <pre>. code-input has already set
    // its innerHTML to the escaped raw text before calling this function;
    // textContent gives us the raw (decoded) source back regardless.
    const source = resultElement.textContent;

    let html = "";
    let lastIndex = 0;
    let match;

    YAML_TOKEN_RE.lastIndex = 0;
    while ((match = YAML_TOKEN_RE.exec(source)) !== null) {
        if (match[0].length == 0) { YAML_TOKEN_RE.lastIndex++; continue; } // safety net against empty matches
        if (match.index > lastIndex) {
            html += escapeHtml(source.slice(lastIndex, match.index));
        }

        const g = match.groups;
        const text = escapeHtml(match[0]);

        if (g.comment)      html += `<span class="token-comment">${text}</span>`;
        else if (g.docmark) html += `<span class="token-namelist-delim">${text}</span>`;
        else if (g.qstring) {
            // quoted strings followed by ':' are keys
            let i = YAML_TOKEN_RE.lastIndex;
            while (i < source.length && (source[i] === " " || source[i] === "\t")) i++;
            const isKey = source[i] === ":" && (i+1 >= source.length || /\s/.test(source[i+1]));
            html += `<span class="${isKey ? "token-key" : "token-string"}">${text}</span>`;
        }
        else if (g.key)     html += `<span class="token-key">${text}</span>`;
        else if (g.anchor)  html += `<span class="token-variable">${text}</span>`;
        else if (g.tag)     html += `<span class="token-const">${text}</span>`;
        else if (g.block) {
            html += `<span class="token-operator">${text}</span>`;
            // the block scalar content consists of the following lines that are blank or indented more than this line
            let lineStart = source.lastIndexOf("\n", match.index) + 1;
            let indent = source.slice(lineStart).match(/^[ \t]*/)[0].length;
            let lineEnd = source.indexOf("\n", YAML_TOKEN_RE.lastIndex);
            if (lineEnd >= 0) {
                html += escapeHtml(source.slice(YAML_TOKEN_RE.lastIndex, lineEnd + 1)); // rest of indicator line
                let blockEnd = lineEnd + 1;
                while (blockEnd < source.length) {
                    let nl = source.indexOf("\n", blockEnd);
                    let line = source.slice(blockEnd, nl < 0 ? source.length : nl);
                    if (line.trim().length > 0 && line.match(/^[ \t]*/)[0].length <= indent) break;
                    blockEnd = (nl < 0) ? source.length : nl + 1;
                }
                html += `<span class="token-string">${escapeHtml(source.slice(lineEnd + 1, blockEnd))}</span>`;
                YAML_TOKEN_RE.lastIndex = blockEnd;
            }
        }
        else if (g.keyword) {
            const cls = /^(true|false)$/i.test(match[0]) ? "token-boolean" : "token-const";
            html += `<span class="${cls}">${text}</span>`;
        }
        else if (g.number)  html += `<span class="token-number">${text}</span>`;
        else if (g.punct)   html += `<span class="token-punctuation">${text}</span>`;

        lastIndex = YAML_TOKEN_RE.lastIndex;
    }
    html += escapeHtml(source.slice(lastIndex));

    resultElement.innerHTML = html;
}

function instantiateYamlIndent() {
    // (defaultSpaces, numSpaces, bracketPairs, escTabToChangeFocus)
    // YAML does not allow tabs for indentation - use 2 spaces, with auto-indent for flow collections
    return new codeInput.plugins.Indent(true, 2, { "{": "}", "[": "]" }, true);
}

registerTemplate( "yaml-highlight", () => new codeInput.Template( highlightYaml, true, true, false, [ instantiateYamlIndent() ])
);
