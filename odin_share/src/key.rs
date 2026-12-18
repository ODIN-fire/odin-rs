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

//! item keys and key patterns.
//!
//! Keys are path-like strings with `/` separated, non-empty elements (e.g. `incident/czu/origin`). Canonical keys have no
//! leading, trailing or repeated separators and don't contain glob meta characters (`*?[]{}`) or control characters.
//!
//! Key patterns use SQLite `GLOB` semantics (case sensitive, `*` matches any sequence including `/`, `?` any single
//! character, `[...]` a character class with `^` negation), extended by
//! - `**` (same as `*`, but `**/` and `/**` also match zero path elements, i.e. `**/view` matches `view`)
//! - `{a,b,..}` alternatives (expanded into several GLOB patterns that are combined with OR)

use crate::errors::{OdinShareError, Result};

/// max number of GLOB patterns a key pattern can expand into
pub const MAX_PATTERN_ALTERNATIVES: usize = 64;

const META_CHARS: &[char] = &['*', '?', '[', ']', '{', '}'];

/// return the canonical form of `key`, or an error if it is empty or contains invalid characters
pub fn canonical_key (key: &str)->Result<String> {
    if let Some(c) = key.chars().find( |c| META_CHARS.contains(c) || c.is_control()) {
        return Err( OdinShareError::InvalidKey( format!("invalid character {c:?} in key '{key}'")))
    }
    let elems: Vec<&str> = key.trim().split('/').filter( |e| !e.is_empty()).collect();
    if elems.is_empty() {
        return Err( OdinShareError::InvalidKey( format!("empty key '{key}'")))
    }
    Ok( elems.join("/"))
}

/// return the canonical form of a key prefix (path), which can be empty (the root)
pub fn canonical_prefix (prefix: &str)->Result<String> {
    if prefix.trim().trim_matches('/').is_empty() { Ok( String::new()) } else { canonical_key( prefix) }
}

/// the last element of a key (e.g. `origin` for `incident/czu/origin`)
pub fn key_name (key: &str)->&str {
    key.rsplit('/').next().unwrap_or(key)
}

/// a compiled key pattern, i.e. the list of SQLite GLOB patterns it expands into
#[derive(Debug,Clone,PartialEq)]
pub struct KeyPattern {
    globs: Vec<String>,
}

impl KeyPattern {
    pub fn new (pattern: &str)->Result<Self> {
        Ok( KeyPattern { globs: expand_pattern( pattern)? })
    }

    /// the SQLite GLOB patterns this key pattern expands into
    pub fn globs (&self)->&[String] { &self.globs }

    /// does `key` match any of our GLOB patterns
    pub fn matches (&self, key: &str)->bool {
        self.globs.iter().any( |g| glob_match( g, key))
    }

    /// SQL condition for the given column name with one `?` parameter per GLOB pattern (see [`KeyPattern::globs`])
    pub fn sql_condition (&self, column: &str)->String {
        let conds: Vec<String> = self.globs.iter().map( |_| format!("{column} GLOB ?")).collect();
        if conds.len() == 1 { conds.into_iter().next().unwrap() } else { format!("({})", conds.join(" OR ")) }
    }
}

/// expand a key pattern into SQLite GLOB patterns (see module doc)
pub fn expand_pattern (pattern: &str)->Result<Vec<String>> {
    let p = pattern.trim().trim_start_matches('/');
    if p.is_empty() { return Err( OdinShareError::InvalidKey( "empty key pattern".to_string())) }

    let p = rewrite_double_stars( p);
    let mut globs: Vec<String> = Vec::new();
    expand_braces( &p, &mut globs, pattern)?;

    let mut result: Vec<String> = Vec::with_capacity( globs.len());
    for g in globs {
        let g = collapse_stars( &g);
        if !g.is_empty() && !result.contains( &g) { result.push( g) }
    }
    if result.is_empty() { return Err( OdinShareError::InvalidKey( format!("pattern '{pattern}' does not match anything"))) }
    Ok( result)
}

/// map `**` path elements to alternatives that also match zero path elements. Remaining `**` become `*`
fn rewrite_double_stars (p: &str)->String {
    let mut s = p.replace( "/**/", "{/,/*/}");
    if let Some(rest) = s.strip_prefix( "**/") { s = format!( "{{,*/}}{rest}") }
    if let Some(head) = s.strip_suffix( "/**") { s = format!( "{head}{{,/*}}") }
    s.replace( "**", "*")
}

fn collapse_stars (s: &str)->String {
    let mut out = String::with_capacity( s.len());
    for c in s.chars() {
        if !(c == '*' && out.ends_with('*')) { out.push(c) }
    }
    out
}

/// recursively expand the first top level `{..}` group of `p` into `out`
fn expand_braces (p: &str, out: &mut Vec<String>, orig: &str)->Result<()> {
    match find_brace_group( p, orig)? {
        None => {
            if out.len() >= MAX_PATTERN_ALTERNATIVES {
                return Err( OdinShareError::InvalidKey( format!("pattern '{orig}' has too many alternatives (max {MAX_PATTERN_ALTERNATIVES})")))
            }
            out.push( p.to_string());
            Ok(())
        }
        Some((start, end)) => {
            let (head, group, tail) = (&p[..start], &p[start+1..end], &p[end+1..]);
            for alt in split_top_level( group) {
                expand_braces( &format!("{head}{alt}{tail}"), out, orig)?;
            }
            Ok(())
        }
    }
}

/// byte positions of the first top level `{` and its matching `}` (ignoring braces inside `[..]` classes)
fn find_brace_group (p: &str, orig: &str)->Result<Option<(usize,usize)>> {
    let mut depth = 0;
    let mut start = None;
    let mut in_class = false;
    for (i,c) in p.char_indices() {
        match c {
            '[' if !in_class => in_class = true,
            ']' if in_class => in_class = false,
            '{' if !in_class => {
                if depth == 0 { start = Some(i) }
                depth += 1;
            }
            '}' if !in_class => {
                if depth == 0 { return Err( OdinShareError::InvalidKey( format!("unbalanced '}}' in pattern '{orig}'"))) }
                depth -= 1;
                if depth == 0 { return Ok( Some( (start.unwrap(), i))) }
            }
            _ => {}
        }
    }
    if depth > 0 { Err( OdinShareError::InvalidKey( format!("unbalanced '{{' in pattern '{orig}'"))) } else { Ok(None) }
}

/// split a brace group content at top level commas
fn split_top_level (s: &str)->Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0;
    let mut last = 0;
    for (i,c) in s.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            ',' if depth == 0 => { parts.push( &s[last..i]); last = i+1; }
            _ => {}
        }
    }
    parts.push( &s[last..]);
    parts
}

/// match `text` against a single SQLite GLOB `pattern` (same semantics as the SQLite GLOB operator)
pub fn glob_match (pattern: &str, text: &str)->bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut backtrack: Option<(usize,usize)> = None; // (pattern idx after '*', text idx)

    while ti < t.len() {
        if pi < p.len() {
            match p[pi] {
                '*' => {
                    backtrack = Some( (pi+1, ti));
                    pi += 1;
                    continue
                }
                '?' => { pi += 1; ti += 1; continue }
                '[' => {
                    if let Some((matched, next_pi)) = match_class( &p, pi, t[ti]) {
                        if matched { pi = next_pi; ti += 1; continue }
                    }
                }
                c => if c == t[ti] { pi += 1; ti += 1; continue }
            }
        }
        // mismatch - backtrack to the last '*' (if any) and let it consume one more char
        match backtrack {
            Some((bp, bt)) => { pi = bp; ti = bt + 1; backtrack = Some( (bp, bt+1)); }
            None => return false
        }
    }
    while pi < p.len() && p[pi] == '*' { pi += 1 }
    pi == p.len()
}

/// match char `c` against the class starting at `p[start] == '['`. Returns (matched, index after class), or None if the
/// class is not terminated (in which case SQLite does not match anything)
fn match_class (p: &[char], start: usize, c: char)->Option<(bool,usize)> {
    let mut i = start + 1;
    let negated = i < p.len() && p[i] == '^';
    if negated { i += 1 }

    let mut matched = false;
    let mut first = true;
    while i < p.len() {
        if p[i] == ']' && !first { return Some( (matched != negated, i+1)) }
        if i+2 < p.len() && p[i+1] == '-' && p[i+2] != ']' {
            if p[i] <= c && c <= p[i+2] { matched = true }
            i += 3;
        } else {
            if p[i] == c { matched = true }
            i += 1;
        }
        first = false;
    }
    None
}
