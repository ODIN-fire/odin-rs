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

use odin_share::{key::*, rusqlite};

#[test]
fn test_canonical_key () {
    assert_eq!( canonical_key("/incident//czu/origin/").unwrap(), "incident/czu/origin");
    assert_eq!( canonical_key("view").unwrap(), "view");
    assert!( canonical_key("").is_err());
    assert!( canonical_key("///").is_err());
    assert!( canonical_key("a/*/b").is_err());
    assert!( canonical_key("a/[b]").is_err());
    assert!( canonical_key("a/{b}").is_err());
    assert!( canonical_key("a/b\n").is_err());

    assert_eq!( canonical_prefix("/").unwrap(), "");
    assert_eq!( canonical_prefix("a/b/").unwrap(), "a/b");
    assert_eq!( key_name("a/b/c"), "c");
}

#[test]
fn test_pattern_expansion () {
    assert_eq!( expand_pattern("a/b").unwrap(), vec!["a/b"]);
    assert_eq!( expand_pattern("/a/*").unwrap(), vec!["a/*"]);
    assert_eq!( expand_pattern("**/view").unwrap(), vec!["view", "*/view"]);
    assert_eq!( expand_pattern("a/**").unwrap(), vec!["a", "a/*"]);
    assert_eq!( expand_pattern("a/**/b").unwrap(), vec!["a/b", "a/*/b"]);
    assert_eq!( expand_pattern("{a,b}/c").unwrap(), vec!["a/c", "b/c"]);
    assert_eq!( expand_pattern("{a,b}/{c,d}").unwrap(), vec!["a/c", "a/d", "b/c", "b/d"]);
    assert_eq!( expand_pattern("a/{b,{c,d}}").unwrap(), vec!["a/b", "a/c", "a/d"]);
    assert_eq!( expand_pattern("a/[{]x").unwrap(), vec!["a/[{]x"]); // braces in classes are literal
    assert_eq!( expand_pattern("**").unwrap(), vec!["*"]);

    assert!( expand_pattern("").is_err());
    assert!( expand_pattern("{a,b").is_err());
    assert!( expand_pattern("a}").is_err());
    assert!( expand_pattern("{a,b}{c,d}{e,f}{g,h}{i,j}{k,l}{m,n}").is_err()); // 128 alternatives
}

/// check that our matcher behaves exactly like SQLite GLOB
#[test]
fn test_glob_match_vs_sqlite () {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    let sqlite_glob = |p: &str, t: &str|->bool {
        conn.query_row( "select ?2 glob ?1", [p, t], |r| r.get::<_,bool>(0)).unwrap()
    };

    let patterns = [
        "*", "a*", "*b", "a/*", "a/*/c", "*/c", "a?c", "a/?", "[ab]/c", "[^ab]/c", "[a-c]*", "[]]x", "[^]]x",
        "a[-]b", "a[x-]b", "incident/*/origin", "*czu*", "a**b", "", "a", "[a", "a/b/c"
    ];
    let texts = [
        "a", "b", "ab", "a/b", "a/b/c", "a/x/y/c", "abc", "a/c", "b/c", "c/c", "d/c", "]x", "xx", "a-b", "axb",
        "incident/czu/origin", "incident/czu/x/origin", "x/czu/y", "", "[a", "A/b"
    ];

    for p in patterns {
        for t in texts {
            assert_eq!( glob_match(p,t), sqlite_glob(p,t), "pattern '{p}' text '{t}'");
        }
    }
}

#[test]
fn test_key_pattern () {
    let p = KeyPattern::new("**/view/*").unwrap();
    assert!( p.matches("view/bay_area"));
    assert!( p.matches("user/x/view/bay_area"));
    assert!( !p.matches("viewpoints/bay_area"));
    assert_eq!( p.sql_condition("key"), "(key GLOB ? OR key GLOB ?)");

    let p = KeyPattern::new("incident/{czu,dixie}/**").unwrap();
    assert!( p.matches("incident/czu"));
    assert!( p.matches("incident/dixie/origin"));
    assert!( !p.matches("incident/caldor/origin"));
    assert!( !p.matches("Incident/czu"));
}
