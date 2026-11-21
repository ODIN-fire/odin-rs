# ODIN coding rules

## configuration errors

Configuration errors (e.g. missing or unreadable files referenced by a config, invalid config values, failed
initialization of a configured data source) always have to be printed to the console with
`odin_common::report_config_error(..)` (or `eprintln!`), in addition to the optional logging macros
(`error!`, `warn!`, ..). Logging might not be enabled, and silently dropping a data source because of a config error
is not acceptable. Report the offending path/value in the message, and check configured resources early (e.g.
`DemSource::check()` when a client is constructed) instead of only failing on first use.
