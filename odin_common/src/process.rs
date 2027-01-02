/*
 * Copyright © 2024, United States Government, as represented by the Administrator of
 * the National Aeronautics and Space Administration. All rights reserved.
 *
 * The “ODIN” software is licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License. You may obtain a copy
 * of the License at http://www.apache.org/licenses/LICENSE-2.0.
 *
 * Unless required by applicable law or agreed to in writing, software distributed under
 * the License is distributed on an "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND,
 * either express or implied. See the License for the specific language governing permissions
 * and limitations under the License.
 */

use std::{path::Path, process::Stdio, time::{Duration, Instant}};
use keepawake::KeepAwake;
use odin_build::{OdinBuildResult, get_bin_context};
use tokio::process::Command;
use which::which;
use serde::Deserialize;

use crate::{define_error, fs::{EnvPathBuf, filename_of_path, path_to_lossy_string}};

/// execute the provided `exit_func` upon receiving a ctrl-c signal.
/// Note this does *not* automatically exit the process if not done so from `exit_func`.
pub fn set_ctrlc_handler<F> (mut exit_func: F)
    where F: FnMut()->() + Send + 'static
{
    ctrlc::set_handler( move || {
        exit_func();
    });
}

/// just an alias for std::process::exit()
#[inline] pub fn exit(exit_code: i32)-> ! { std::process::exit(exit_code) }

/// create an optional keep_awake object to prevent the machine from going to sleep
/// this is using the optional ODIN_KEEP_AWAKE environment variable, recognizing a comma separated list of "display", "idle" and "sleep" values
pub fn keep_awake()->Option<KeepAwake> {
    match std::env::var("ODIN_KEEP_AWAKE") {
        Ok(s) => {
            let vs = s.as_str().split(',').collect::<Vec<&str>>();
            let mut display: bool = vs.contains(&"display");
            let mut idle: bool = vs.contains(&"idle");
            let mut sleep: bool = vs.contains(&"sleep");

            if display || idle || sleep {
                let bin = if let Some(ctx) = get_bin_context() { ctx.bin_name.as_str() } else { "ODIN" };
                let reason = format!("ODIN_KEEP_ALIVE={}", s);

                match keepawake::Builder::default().app_name( bin).reason( &reason).display( display).idle( idle).sleep( sleep).create() {
                    Ok(keep_alive) => {
                        println!("{}", reason);
                        Some(keep_alive)
                    }
                    Err(e) => {
                        eprintln!("failed to create keep_alive object: {}", e);
                        None
                    }
                }

            } else {
                eprintln!("warning: unrecognized ODIN_KEEP_ALIVE ignored (possible comma separated values: 'display','idle','sleep') : {}", s);
                None
            }
        }
        _ => None
    }
}


// this needs to be awaited
#[macro_export]
macro_rules! run_cmd {
    ($p:expr $(, $a:expr )* ) => {
        async {
            use tokio::process::Command;

            let exe = $p;
            let mut cmd = Command::new( &exe);
            cmd $( .arg($a) )*;

            cmd.kill_on_drop(true);
            println!("executing command {:?}", cmd.as_std());
            let mut child_proc = cmd.spawn().map_err( |e|
                std::io::Error::new( std::io::ErrorKind::Other, format!("executing {:?} failed: {}", exe, e))
            )?;
            child_proc.wait().await
        }
    };
}

#[macro_export]
macro_rules! run_captured_cmd {
    ($p:expr $(, $a:expr )* ) => {
        async {
            use tokio::process::Command;

            let exe = $p;
            let mut cmd = Command::new( &exe);
            cmd $( .arg($a) )*;

            cmd.kill_on_drop(true);
            cmd.output().await
        }
    };
}


async fn execute_cmd( cmd: &mut Command) -> std::io::Result<()> {
    cmd.kill_on_drop(true);

    let mut child_proc = cmd.spawn()?;
    let status = child_proc.wait().await?;

    Ok(())
}

/// configuration object for an external program run by ODIN (normally provided as RON file), e.g.
/// ```ron
/// ExtProcConfig(
///     cmd: "$ODIN_ROOT/bin/upscayl-bin",
///     args: "-i {input} -o {output} -m $ODIN_ROOT/bin/upscayl-models -n high-fidelity-4x",
///     short_name: "upscayl",
///     description: "super-resolution with realesrgan-x4plus",
///     timeout: "10m",
/// )
/// ```
/// `cmd` is the program (a path or a name that is looked up in `PATH`, env vars such as `$ODIN_ROOT` are expanded).
/// `args` is the argument template: whitespace separated arguments with env vars (`$NAME` or `${NAME}`, expanded when the
/// [`ExtProc`] is created) and variables (`{name}`, replaced when it is executed, also inside of arguments such as
/// `--output={output}`). `short_name`, `description` and `timeout` (max run time, e.g. "90s" or "10m") are optional
#[derive(Deserialize,Debug,Clone)]
pub struct ExtProcConfig {
    pub cmd: EnvPathBuf,
    #[serde(default)]
    pub args: String,
    #[serde(default)]
    pub short_name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, deserialize_with="de_some_duration")]
    pub timeout: Option<Duration>,
}

fn de_some_duration<'a,D> (deserializer: D)->Result<Option<Duration>,D::Error> where D: serde::Deserializer<'a> {
    crate::datetime::deserialize_duration( deserializer).map( Some)
}

/// error type associated with construction and execution of ExtProc instances
define_error!{ pub OdinProcError =
    ParseError(String) : "parse error: {0}",
    InvalidFilename(String) : "invalid filename {0}",
    NotFoundError(String) : "executable not found {0}",
    WhichError(#[from] which::Error) : "{0}",
    ArgError(String) : "argument error {0}",
    SpawnError(String) : "{0}",
    ExitError(String) : "{0}",
    Timeout(String) : "{0}",
    IOError(#[from] std::io::Error) : "IO error: {0}",
    OpFailed(String) : "operation failed: {0}"
}
pub type ProcResult<T> = std::result::Result<T,OdinProcError>;

/// abstraction for external programs that can be run by ODIN.
/// `exe` is the full pathname, which is checked to exist and to be executable at construction. `args` are the argument
/// templates (env vars are already expanded), in which `{name}` variables are replaced by the values of the `argv`
/// that are passed into `exec_argv(..)` / `exec_argv_blocking(..)`. Programs run without stdin and stdout. A non-zero
/// exit status is an error that contains the last line of the program's stderr output, programs that run longer than
/// `timeout` are killed
#[derive(Debug,Clone)]
pub struct ExtProc {
    pub exe: String,
    pub args: Vec<String>,
    pub short_name: String,
    pub description: String,
    pub timeout: Option<Duration>,
}

impl ExtProc {

    /// construct a new ExtProc with availability consistency checks.
    /// check (once at construction time) if this denotes a valid executable (either given as a binary path or reachable through the
    /// PATH env) and if the argument template string is valid
    /// `arg_template` is a &str with constant and variable argument values (e.g. `--foo 12 {input}`)
    /// (variables are names wrapped in '{'..'}')
    pub fn new (exe: &str, arg_template: &str, short_name: &str, description: &str)->ProcResult<Self> {
        let path = which( exe)?;
        let exe = path.to_str().ok_or( OdinProcError::InvalidFilename( exe.to_string()))?.to_string();
        let args = Self::parse_arg_template( arg_template)?;
        Ok( Self { exe, args, short_name: short_name.to_string(), description: description.to_string(), timeout: None } )
    }

    /// set the max run time of the program
    pub fn with_timeout (mut self, timeout: Duration)->Self {
        self.timeout = Some(timeout);
        self
    }

    /// split the argument template into (whitespace separated) arguments, expand env vars and check the `{name}`
    /// variables
    pub fn parse_arg_template (arg_template: &str)->ProcResult<Vec<String>> {
        arg_template.split_whitespace().map( |a| {
            let a = expand_env_vars( a).map_err( OdinProcError::ParseError)?;
            variable_names( &a).map_err( OdinProcError::ParseError)?;
            Ok(a)
        }).collect()
    }

    /// the names of the `{name}` variables in the argument templates (in order of appearance, without duplicates)
    pub fn variables (&self)->Vec<String> {
        let mut vars: Vec<String> = Vec::new();
        for a in &self.args {
            for v in variable_names( a).unwrap_or_default() { if !vars.contains( &v) { vars.push( v) } }
        }
        vars
    }

    /// the arguments with all variables replaced by their `argv` values (error if a variable has no value)
    pub fn expand_args (&self, argv: &[(&str,&str)])->ProcResult<Vec<String>> {
        self.args.iter().map( |a| expand_variables( a, argv)).collect()
    }

    /// run the program (async) with the variable values `argv` and additional environment variables `env`
    pub async fn exec_argv (&self, argv: &[(&str,&str)], env: Option<&[(&str,&str)]>)->ProcResult<()> {
        let mut cmd = Command::new( &self.exe);
        cmd.args( self.expand_args( argv)?);
        if let Some(env) = env { for (k,v) in env.iter() { cmd.env(k,v); } }
        cmd.stdin( Stdio::null()).stdout( Stdio::null()).stderr( Stdio::piped()).kill_on_drop(true);

        let child = cmd.spawn().map_err( |e| self.spawn_error( e))?;
        let output = match self.timeout {
            Some(timeout) => match tokio::time::timeout( timeout, child.wait_with_output()).await {
                Ok(res) => res?,
                Err(_) => return Err( self.timeout_error()) // dropping the future kills the child (kill_on_drop)
            }
            None => child.wait_with_output().await?
        };
        self.check_status( output.status, &output.stderr)
    }

    /// run the program (blocking) with the variable values `argv` and additional environment variables `env`, e.g.
    /// from blocking tasks or threads
    pub fn exec_argv_blocking (&self, argv: &[(&str,&str)], env: Option<&[(&str,&str)]>)->ProcResult<()> {
        let mut cmd = std::process::Command::new( &self.exe);
        cmd.args( self.expand_args( argv)?);
        if let Some(env) = env { for (k,v) in env.iter() { cmd.env(k,v); } }
        cmd.stdin( Stdio::null()).stdout( Stdio::null()).stderr( Stdio::piped());

        let mut child = cmd.spawn().map_err( |e| self.spawn_error( e))?;
        let mut stderr = child.stderr.take();
        let reader = std::thread::spawn( move || { // read concurrently so that the child can't block on a full pipe
            let mut buf = Vec::new();
            if let Some(stderr) = stderr.as_mut() { let _ = std::io::Read::read_to_end( stderr, &mut buf); }
            buf
        });

        let t0 = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait()? { break status }
            if self.timeout.is_some_and( |timeout| t0.elapsed() > timeout) {
                let _ = child.kill();
                let _ = child.wait();
                return Err( self.timeout_error())
            }
            std::thread::sleep( Duration::from_millis( 50));
        };
        let stderr = reader.join().unwrap_or_default();
        self.check_status( status, &stderr)
    }

    fn name (&self)->&str {
        if self.short_name.is_empty() { &self.exe } else { &self.short_name }
    }

    fn spawn_error (&self, e: std::io::Error)->OdinProcError {
        OdinProcError::SpawnError( format!("executing {:?} failed: {e}", self.exe))
    }

    fn timeout_error (&self)->OdinProcError {
        OdinProcError::Timeout( format!("{} timed out after {}s", self.name(), self.timeout.unwrap_or_default().as_secs()))
    }

    fn check_status (&self, status: std::process::ExitStatus, stderr: &[u8])->ProcResult<()> {
        if status.success() { return Ok(()) }
        let stderr = String::from_utf8_lossy( stderr);
        let msg = stderr.lines().rev().map( str::trim).find( |l| !l.is_empty()).unwrap_or("");
        Err( OdinProcError::ExitError( format!("{} failed ({status}): {msg}", self.name())))
    }
}

impl TryFrom<&ExtProcConfig> for ExtProc {
    type Error = OdinProcError;

    fn try_from (config: &ExtProcConfig)->ProcResult<Self> {
        let path = which( &config.cmd)?;
        let exe = path.to_str().ok_or( OdinProcError::InvalidFilename( format!("{:?}", config.cmd)))?.to_string();
        let args = ExtProc::parse_arg_template( &config.args)?;

        Ok( Self { exe, args, short_name: config.short_name.clone(), description: config.description.clone(), timeout: config.timeout } )
    }
}

/// expand `$NAME` and `${NAME}` env vars in `s` (`$ODIN_ROOT` is always set), and a leading `~/`. Unset vars are errors
fn expand_env_vars (s: &str)->Result<String,String> {
    let value = |name: &str| if name == "ODIN_ROOT" {
        Ok( odin_build::root_dir().to_string_lossy().to_string())
    } else {
        std::env::var( name).map_err( |_| format!("env var {name} not set (in '{s}')"))
    };
    let is_name_char = |c: char| c.is_ascii_alphanumeric() || c == '_';

    let mut res = String::with_capacity( s.len());
    let mut rest = s;
    if let Some(r) = rest.strip_prefix("~/") { res.push_str( &value("HOME")?); res.push('/'); rest = r; }

    while let Some(i) = rest.find('$') {
        res.push_str( &rest[..i]);
        let after = &rest[i+1..];
        if let Some(braced) = after.strip_prefix('{') {
            let end = braced.find('}').ok_or_else( || format!("unclosed '${{' in '{s}'"))?;
            res.push_str( &value( &braced[..end])?);
            rest = &braced[end+1..];
        } else {
            let end = after.find( |c: char| !is_name_char(c)).unwrap_or( after.len());
            if end == 0 { res.push('$'); } else { res.push_str( &value( &after[..end])?); }
            rest = &after[end..];
        }
    }
    res.push_str( rest);
    Ok(res)
}

/// the `{name}` variable names of an argument template (names are `[A-Za-z0-9_-]`)
fn variable_names (arg: &str)->Result<Vec<String>,String> {
    let mut names = Vec::new();
    let mut rest = arg;
    while let Some(i) = rest.find('{') {
        let after = &rest[i+1..];
        let end = after.find('}').ok_or_else( || format!("unclosed '{{' in argument '{arg}'"))?;
        let name = &after[..end];
        if name.is_empty() || !name.chars().all( |c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return Err( format!("invalid variable '{{{name}}}' in argument '{arg}'"))
        }
        names.push( name.to_string());
        rest = &after[end+1..];
    }
    Ok(names)
}

/// replace the `{name}` variables of `arg` with their `argv` values
fn expand_variables (arg: &str, argv: &[(&str,&str)])->ProcResult<String> {
    let mut res = String::with_capacity( arg.len());
    let mut rest = arg;
    while let Some(i) = rest.find('{') {
        res.push_str( &rest[..i]);
        let after = &rest[i+1..];
        let end = after.find('}').ok_or_else( || OdinProcError::ArgError( format!("unclosed '{{' in argument '{arg}'")))?;
        let name = &after[..end];
        let (_, v) = argv.iter().find( |(k,_)| *k == name).ok_or_else( || OdinProcError::ArgError( format!("no value for {{{name}}}")))?;
        res.push_str( v);
        rest = &after[end+1..];
    }
    res.push_str( rest);
    Ok(res)
}
