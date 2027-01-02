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

use std::time::Duration;
use odin_build::{TestDir, TestRoot};
use odin_common::process::*;

// run with "cargo test --test test_proc test_ext_proc -- --exact --nocapture"

#[tokio::test]
async fn test_ext_proc() {
    let spec = r#"
        ExtProcConfig(
            cmd: "cargo",
            args: "{cargo_cmd} -v",
            short_name: "cargo_cmd",
            description: "test command"
        )
    "#;

    let conf: ExtProcConfig = ron::from_str( spec).unwrap();
    let ext_proc = ExtProc::try_from( &conf).unwrap();

    println!("{:?}", ext_proc);
    assert!( !ext_proc.exe.is_empty());
    assert_eq!( ext_proc.variables(), vec!["cargo_cmd"]);
    assert!( ext_proc.timeout.is_none());

    ext_proc.exec_argv( &[("cargo_cmd", "version")], None).await.unwrap();
}

#[test]
fn test_arg_template () {
    let root = TestRoot::new(); // $ODIN_ROOT is expanded
    // whitespace (including line continuations) separates arguments, variables are also replaced inside of arguments
    let args = ExtProc::parse_arg_template( "-i {input}   --out={output}\n   -m $ODIN_ROOT/models -s {scale}x").unwrap();
    assert_eq!( args.len(), 7);
    assert_eq!( args[2], "--out={output}");
    assert_eq!( args[4], format!("{}/models", root.path().to_string_lossy()));

    let p = ExtProc { exe: "x".into(), args, short_name: "x".into(), description: String::new(), timeout: None };
    assert_eq!( p.variables(), vec!["input", "output", "scale"]);
    let argv = p.expand_args( &[("input","a.jpg"), ("output","b.jpg"), ("scale","4")]).unwrap();
    assert_eq!( argv[2], "--out=b.jpg");
    assert_eq!( argv[6], "4x");
    assert!( matches!( p.expand_args( &[("input","a.jpg")]), Err(OdinProcError::ArgError(_)))); // missing values

    assert!( ExtProc::parse_arg_template( "-i {input").is_err());
    assert!( ExtProc::parse_arg_template( "-i {in put}").is_err()); // split into "{in" and "put}"
    assert!( ExtProc::parse_arg_template( "-m $ODIN_TEST_UNSET_VAR_4711/x").is_err());
    assert_eq!( ExtProc::parse_arg_template( "-c $ 5").unwrap(), vec!["-c", "$", "5"]);
}

#[test]
fn test_ext_proc_config () {
    let conf: ExtProcConfig = ron::from_str( r#"ExtProcConfig( cmd: "sh", args: "-c {script}", timeout: "90s" )"#).unwrap();
    assert_eq!( conf.timeout, Some( Duration::from_secs(90)));
    assert!( conf.short_name.is_empty());
    assert!( ExtProc::try_from( &ron::from_str::<ExtProcConfig>( r#"ExtProcConfig( cmd: "odin-no-such-program-4711" )"#).unwrap()).is_err());
}

#[cfg(unix)]
#[test]
fn test_exec_blocking () {
    let dir = TestDir::new("ext_proc_blocking");
    let out = dir.join("out.txt");
    let p = ExtProc::new( "sh", "-c {script}", "sh", "test shell").unwrap();

    p.exec_argv_blocking( &[("script", &format!("echo hello > {}", out.display()))], None).unwrap();
    assert_eq!( std::fs::read_to_string( &out).unwrap().trim(), "hello");

    // non-zero exit status is an error with the last stderr line
    match p.exec_argv_blocking( &[("script", "echo first >&2; echo 'bad input' >&2; exit 3")], None) {
        Err(OdinProcError::ExitError(msg)) => assert!( msg.contains("bad input"), "{msg}"),
        other => panic!("expected ExitError, got {other:?}")
    }

    // env vars are passed
    p.exec_argv_blocking( &[("script", &format!("echo $ODIN_TEST_VAR > {}", out.display()))], Some(&[("ODIN_TEST_VAR", "42")])).unwrap();
    assert_eq!( std::fs::read_to_string( &out).unwrap().trim(), "42");

    // programs that take too long are killed
    let p = p.with_timeout( Duration::from_millis( 300));
    let t0 = std::time::Instant::now();
    assert!( matches!( p.exec_argv_blocking( &[("script", "sleep 10")], None), Err(OdinProcError::Timeout(_))));
    assert!( t0.elapsed() < Duration::from_secs(5));
}

#[cfg(unix)]
#[tokio::test]
async fn test_exec_async () {
    let p = ExtProc::new( "sh", "-c {script}", "sh", "test shell").unwrap();
    p.exec_argv( &[("script", "exit 0")], None).await.unwrap();

    match p.exec_argv( &[("script", "echo 'no such file' >&2; exit 1")], None).await {
        Err(OdinProcError::ExitError(msg)) => assert!( msg.contains("no such file"), "{msg}"),
        other => panic!("expected ExitError, got {other:?}")
    }

    let p = p.with_timeout( Duration::from_millis( 300));
    let t0 = std::time::Instant::now();
    assert!( matches!( p.exec_argv( &[("script", "sleep 10")], None).await, Err(OdinProcError::Timeout(_))));
    assert!( t0.elapsed() < Duration::from_secs(5));
}
