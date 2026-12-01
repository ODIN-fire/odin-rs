# odin_actor

The `odin_actor` crate provides an implementation of a typed [actor model](https://en.wikipedia.org/wiki/Actor_model)
that serves as the common basis for ODIN applications.

*Actors* are objects that execute concurrently and only communicate through asynchronous *Messages*. Actors do not share their internal *State* and are only represented to the outside by *ActorHandles*. The only operation supported by ActorHandles is to send messages to the actor, which are then queued in an (actor internal) *Mailbox* and processed by the actor in the order in which they were received. In reaction to received messages actors can send messages or mutate their internal state:

```diagram
         ╭──────╮
   ─────▶︎│Handle│─────x:X──╮ Message
       ┌─┴──────┴──────────│───┐
       │ Actor   State   ┌─▼─┐ │
       │          ▲      ├─:─┤ MailBox
       │          │      └───┘ │
       │          ▼        │   │
       │   receive(m) ◀︎────╯   │
       │     match m           │
       │       X => process_x  │
       │    ...          ───────────▶︎ send messages to other actors
       └───────────────────────┘ 
```

From a Rust perspective this is a library that implements actors as async tasks that process input received through 
actor-owned channels and encapsulate actor specific state that is not visible to the outside. It is an architectural
abstraction layer on top of async runtimes (such as [tokio](https://tokio.rs/)).

In `odin_actor` we map the message interface of an actor to an `enum` containing variants for all message types 
understood by this actor (variants can be anything that satisfies Rust's `Send` trait). The actor state is a user
defined `struct` containint the data that is owned by this actor. Actor behavior defined as a `trait` impl that
consists of a single `receive` function that matches the variants of the actor message enum to user defined expressions. 

Please refer to the respective chapter in the `odin_book` for more details.

The `odin_actor` crate mostly provides a set of macros that implement a DSL for defining and instantiating these
actor components, namely

- [`define_actor_msg_set`] to define an enum for all messages understood by an actor
- [`impl_actor`] to define the actor as a 3-tuple of actor state, actor message set and a `receive` function that provides
  the (possibly state dependent) behavior for each input message (such as sending messages to other actors) 
- [`spawn_actor`] to instantiate actors and start their message receiver tasks

Here is the "hello world" example of `odin_actor`, consisting of a single Greeter actor:

```rust
use tokio;
use odin_actor::prelude::*;
use anyhow::{anyhow,Result};

// define actor message set ①
#[derive(Debug)] pub struct Greet(&'static str);
define_actor_msg_set! { pub GreeterMsg = Greet }

// define actor state ②
pub struct Greeter { name: &'static str }

// define the actor tuple (incl. behavior) ③
impl_actor! { match msg for Actor<Greeter,GreeterMsg> as
    Greet => term! { println!("{} sends greetings to {}", self.name, msg.0); }
}

// instantiate and run the actor system ④
#[tokio::main]
async fn main() ->Result<()> {
    let mut actor_system = ActorSystem::new("greeter_app");

    let actor_handle = spawn_actor!( actor_system, "greeter", Greeter{name: "me"})?;
    actor_handle.send_msg( Greet("world")).await?;

    actor_system.process_requests().await?;

    Ok(())
}
```

This breaks down into the following four parts:

1. define actor message set
2. define actor state 
3. define the actor tuple (incl. behavior) 
4. instantiate and run the actor system


## Creating and running an `ActorSystem`

The basic steps to bring an `ActorSystem` to life are:

1. create the `ActorSystem` context
2. spawn the `Actor` instances to run in it
3. send `_Start_` messages to all of them
4. await for the actor system to process all requests

Step 1 creates the `ActorSystem` itself and sets its execution context, including trace support (i.e. observability and 
error/warn/info/debug log level support through respective explicit macro calls in the code) and termination handlers (graceful
ctrl-C shutdown)

Step 2 uses the `spawn_actor!{ .. }` and `spawn_pre_actor!{ .. }` macros which receive the actor state objects as arguments
and then (transparently) wrap them into `Actor` instances (representing tasks), returning `ActorHandle` objects that can
be used in initialization of subsequent actors. Use `PreActorHandle` instances to break cyclic `Actor` dependencies

Step 3 is usually performed by calling the `ActorSystem::timeout_start_all(..)` function and awaiting its result, hence this
has to happen from an `async` context. This is usually using a timeout duration to detect cases in which actors fail to initialize
in time.

Step 4 involves an `await` which therfore needs to be executed from an `async` function/block. This blocks until there is no
more active actor left in the `ActorSystem`.

For convenience we provide the `run_actor_system!{ .. }` macro that performs steps 1, 3 and 4. It is called like this:

```rust,ignore
use odin_actor::prelude::*;

run_actor_system!( actor_system => {
   // step 2: spawn actors
   Ok(())
});
```

This macro automatically creates a `main` function with an explicitly built (multi-threaded) tokio runtime and imports both
the `tokio` and `anyhow` crates which therefore need to be dependencies of the application crate (listed in its Cargo.toml).
It also sets the `odin_build` bin context (see `odin_build::set_bin_context!()`), i.e. it can only be used in binary targets
(`src/bin/*.rs` or `src/main.rs`). Once the actor system has terminated the runtime is shut down with the configured
`shutdown_timeout` (see below), i.e. the process does not hang on blocking tasks (e.g. GDAL or file operations started
with `spawn_blocking`) that cannot be aborted.

See the [Tracing](#tracing) section below for how to enable log output or tokio-console monitoring of such applications.


## Tracing

ODIN uses the [tracing](https://docs.rs/tracing) crate for diagnostic output. Libraries emit events through the
`odin_actor` logging macros (`trace!`, `debug!`, `info!`, `warn!`, `error!`) or the `tracing` macros directly, and tokio
(built with the `tracing` feature) emits task and resource instrumentation. Events only reach any output if a global
*subscriber* is installed. There can be only one global subscriber per process, which consists of *layers* that
represent different output sinks. We support two sinks:

| sink      | output                                                                                   | build time                         | runtime                          |
|-----------|------------------------------------------------------------------------------------------|------------------------------------|----------------------------------|
| `log`     | formatted events on stdout, filtered by `RUST_LOG`                                        | always available                   | `ODIN_TRACE=log`                 |
| `console` | task/actor monitoring with the external [tokio-console](https://github.com/tokio-rs/console) | `odin_actor/tokio_console` feature | `ODIN_TRACE=console`             |

Both can be combined with `ODIN_TRACE=log,console`. Any other `ODIN_TRACE` value (e.g. the formerly used `ODIN_TRACE=1`)
selects `log`. If `ODIN_TRACE` is not set no subscriber is installed at all.

### Runtime activation

The subscriber is installed by `odin_actor::init_tracing()`, which is called automatically by the `run_actor_system!{..}`
macro. Applications that create their `ActorSystem` manually have to call it themselves before anything is traced:

```rust,ignore
use odin_actor::prelude::*;

#[tokio::main]
async fn main ()->anyhow::Result<()> {
    init_tracing(); // no effect unless ODIN_TRACE is set
    let mut actor_system = ActorSystem::new("main");
    ...
}
```

`init_tracing()` is the only place in which ODIN applications should install a subscriber (it is idempotent). Server
crates with a `trace_server` feature (`odin_server`, `odin_wind`) therefore only add an HTTP `TraceLayer` to their
routers, the output of which has to be enabled with `ODIN_TRACE=log`.

Examples:

```sh
> ODIN_TRACE=log cargo run --bin odin_live                         # log output with default filter "info"
> ODIN_TRACE=log RUST_LOG=warn,odin_actor=debug cargo run ...      # log output with explicit filter
> ODIN_TRACE=console cargo run --features odin_actor/tokio_console ...  # tokio-console only
> ODIN_TRACE=log,console cargo run --features odin_actor/tokio_console ...
```

If `ODIN_TRACE` contains `console` but the application was built without the `tokio_console` feature a warning is
printed and the `console` sink is ignored.

### The `RUST_LOG` filter

The `log` sink uses the [`EnvFilter`](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/filter/struct.EnvFilter.html)
of `tracing_subscriber`, which reads `RUST_LOG` (defaulting to `info` if it is not set). Its value is a comma separated
list of *directives* of the form `[target][[span]][{field=value}][=level]`:

- `level` - one of `off`, `error`, `warn`, `info`, `debug`, `trace` (a level enables all levels above it)
- `target` - the module path prefix of the event source, e.g. a crate name like `odin_actor` or a module like
  `odin_server::spa`. A directive without target sets the default level
- `[span]`, `{field=value}` - restrict a directive to events within a given span or with given field values (rarely needed)

The most specific matching directive wins, e.g.

```sh
RUST_LOG=info                                  # info and above for everything
RUST_LOG=warn,odin_orbital=debug               # warnings, but debug for odin_orbital
RUST_LOG=error,odin_actor::tokio_rt=trace,tower_http=debug
```

Note that `RUST_LOG` only filters the `log` sink - the `console` sink always receives the tokio instrumentation it needs.

### Build time activation of `tokio_console`

The `console` sink requires the [console-subscriber](https://docs.rs/console-subscriber) crate, which is an optional
dependency of `odin_actor` that is only included with its `tokio_console` feature. This feature can be set when building
any application without having to define it in the application crate (Cargo allows features of direct dependencies on
the command line):

```sh
> cargo build --release --bin odin_live --features odin_actor/tokio_console
```

Some application crates (e.g. `odin_live`) also define a `tokio_console` feature that forwards to `odin_actor/tokio_console`.
External crates can also enable it permanently in their `Cargo.toml`:

```toml
[dependencies]
odin_actor = { version = <version>, features = ["tokio_console", ...] }
```

The feature also makes our own `odin_actor::spawn(name, fut)` and `odin_actor::spawn_blocking(name, fn_once)` functions
use a [`tokio::task::Builder`](https://docs.rs/tokio/latest/tokio/task/struct.Builder.html) to associate names
(e.g. actor names) with tokio tasks, which are then shown in tokio-console. There is no programmatic access to task names
so they are not needed otherwise.

Both the `tokio::task::Builder` and the console instrumentation require the `tokio_unstable` configuration, which has
to be set either through `RUSTFLAGS="--cfg tokio_unstable"` or - preferably - in a `<project>/.cargo/config.toml` file:

```toml
[build]
rustflags = ["--cfg", "tokio_unstable"]
```

This is set for the `odin-rs` workspace, and is required for all ODIN applications since `odin_job` also uses a
`tokio::task::Builder`.

### Rationale

- **build time features decide what is available, runtime settings decide what is active** - including the console
  sink in a build does not mean it is used, i.e. a build artifact never silently opens a port. Conversely a feature is
  only required for the sink that has significant dependency impact (`console`)
- **one variable for all sinks** - `ODIN_TRACE` selects the sinks, `RUST_LOG` only filters the `log` sink. We do not use
  `RUST_LOG` alone to enable tracing since it is often set globally in user environments for other tools
- **one subscriber** - all sinks are layers of a single subscriber that is installed in a single place
  (`init_tracing()`). Previously the console subscriber, the `ODIN_TRACE` log subscriber and `trace_server` features
  each tried to install their own global subscriber, of which only the first one succeeded. Layers also mean `log` and
  `console` are not mutually exclusive anymore
- **encapsulated conditional compilation** - `run_actor_system!{..}` is expanded in application crates. All feature
  dependent code is inside `odin_actor` functions, i.e. application crates do not need their own `cfg` attributes

### Runtime cost

| configuration | cost |
|---------------|------|
| `ODIN_TRACE` not set | no subscriber is installed and the global max level stays `OFF`. Each tracing macro call is reduced to a comparison of its static level with this max level (a relaxed atomic load and a branch) - arguments are not evaluated or formatted. This is the default for production use |
| `tokio_console` feature built but not active | compiles the gRPC stack of `console-subscriber` (`tonic`, `prost`, `hyper`), which increases build time and binary size. Task names add a negligible cost to task spawning. No runtime cost otherwise (no port, no recording) |
| `log` | the `RUST_LOG` filter result is cached per macro call site, i.e. disabled events stay cheap. Enabled events are formatted and written synchronously to stdout on the calling thread, i.e. the cost is proportional to the number of enabled events. Note that `debug` and `trace` levels of `odin_actor` report every actor message and can significantly slow down busy actor systems |
| `console` | records all tokio task, resource and async-op events (spawns, polls, wakes), aggregates them in a background thread and serves them through a gRPC server on `127.0.0.1:6669` (can be changed with the `TOKIO_CONSOLE_BIND` env var). Data of completed tasks is retained for a configurable period (`TOKIO_CONSOLE_RETENTION`, default 1h), i.e. memory grows with the number of tasks.<br>**This adds noticeable overhead to each task poll and should only be used for debugging** |


## Actor Configuration

General actor system settings are kept in an `ActorConfig`, which is loaded automatically on first use from the fixed
`actor.ron` config resource of `odin_actor` (since it does not contain credentials applications don't have to load it).
Like other configs it can be overridden globally (`$ODIN_ROOT/configs/odin_actor/actor.ron`) or per application
(`$ODIN_ROOT/configs/<bin-crate>/<bin-name>/odin_actor/actor.ron`). Missing fields or a missing file use the built-in
defaults, an invalid file is reported on the console.

```rust,ignore
ActorConfig(
    channel_bounds: 16,         // default bounds of actor channels
    server_channel_bounds: 64,  // default bounds of server actor channels (SpaServer etc.)
    terminate_timeout: "5s",    // max time for actors to process _Terminate_ before they are aborted
    shutdown_timeout: "5s",     // max time to wait for remaining blocking tasks before the process exits
)
```

Channel bounds are used by `spawn_actor!(..)` without explicit bounds and by `PreActorHandle::new(sys,id)`. Use
`PreActorHandle::with_bounds(sys, id, server_channel_bounds())` for servers, `actor_config()`, `default_channel_bounds()`
and `server_channel_bounds()` provide access to the configured values.

## Terminating an `ActorSystem`

Actor systems terminate once there is no more active actor, i.e. all have terminated their associated message processing tasks. There
are three ways actors can be terminated:

* programmatically by the actor handler return values (`ReceiveAction` enum with `Continue`, `Stop` and `RequestTermination` variants)
* programmatically by sending `_Terminate_` messages to actors or calling and awaiting `request_termination(..)` on an `ActorSystemHandle`
* manually by sending SIGINT to the actor system process (e.g. by ctrl-C keyboard input). A second SIGINT exits the
  process immediately

Termination is bounded: actors that have not finished processing their `_Terminate_` message within the configured
`terminate_timeout` are reported and aborted. Actors that cannot function (e.g. a server that cannot bind its address)
should report the error on the console and call `request_termination(..)` to shut down the whole actor system.

There are respective `cont!{..}`, `stop!{..}` and `term!{..}` macros to associate return values to messages from within the actor
message handlers. Usually the only `Stop` response is from the automatically provided `_Terminate_` handler. `RequestTermination`
differs from `Stop` by sending a `_Terminate_` to the actor, i.e. it makes sure all pending messages are still processed.
