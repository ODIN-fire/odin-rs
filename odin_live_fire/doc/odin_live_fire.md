# odin_live_fire

`odin_live_fire` is a bin (application) crate that is a reduced version of [`odin_live`](../odin_live/odin_live.md).
Its purpose is to provide an interactive fire simulation environment for the conterminous US (CONUS) without the data
import overhead of a full `odin_live` server, which continuously retrieves and processes satellite, weather and sensor
data (GOES-R, orbital satellites, HRRR, NEXRAD and more) that requires substantial CPU, memory and disk resources.
`odin_live_fire` is therefore suitable to run on less powerful machines (e.g. laptops in the field).

It only uses public data sources and includes the following services:

- basic [`odin_cesium`](../odin_cesium/odin_cesium.md) services (clock, view and imagery)
- [`odin_share`](../odin_share/odin_share.md) service (both for shared data and messaging)
- [`odin_landfire`](../odin_landfire/odin_landfire.md) landfire.gov seasonal fuel and vegetation data
- [`odin_nfdrs`](../odin_nfdrs/odin_nfdrs.md) NFDRS fire danger rating system
- [`odin_elmfire`](../odin_elmfire/odin_elmfire.md) ELMFIRE fire spread simulations
- [`odin_lookout`](../odin_lookout/odin_lookout.md) [ALERTWest](https://www.alertwest.org/) web cameras (on-demand subscriptions)

It uses the same configuration files as `odin_live` for these services (`landfire.ron`, `lf_2025_conus.ron`,
`nfdrs.ron`, `openmeteo.ron`, `elmfire.ron`, `sf_bay_area.ron`, `scrub.ron` and `spa_server.ron`). The server is reachable under the
`live_fire` URL path, e.g. `http://localhost:9009/live_fire` with the default `spa_server.ron`.

## Features

None of the features are enabled by default, i.e. a plain `cargo build` creates a server that does not authenticate
users.

| feature        | category       | description |
|----------------|----------------|-------------|
| `auth-passkey` | authentication | login with passkeys (requires `localhost` or HTTPS with a DNS name) |
| `auth-totp`    | authentication | login with authenticator app codes (works on IP-only LANs) |
| `auth-pw`      | authentication | login with passwords (bootstrapping / fallback) |

The authentication features enable `odin_server/auth` and are configured as described in the
[`odin_live` User Authentication](../odin_live/odin_live.md#user-authentication) section.
