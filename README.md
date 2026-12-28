# Jarvis • Blood experiment

Jarvis runs a home controller, a presentation display and a private Ecovacs map. This branch builds both web interfaces from Blood to WebAssembly and runs a native Blood HTTP server on loopback.

Run `./blood/build.sh` and `./blood/preview.sh start` on a configured Apple Silicon Mac. The [controller](http://127.0.0.1:8797/) and [display](http://127.0.0.1:8798/) use native Blood services for pairing, household state, reminders, voice, display sessions and Ecovacs. Rust and Python are optional baseline references.

See the [device packages](blood/pkg), [home Mac and Rex setup](docs/home-mac.md) and [HTTP, MCP, Muse and Grok Bot integration](docs/house-protocol.md).

See [setup, stack research and limitations](docs/blood-port.md) for the toolchain, pairing, provider configuration, backup and tests. The [pre-port baseline](https://github.com/netspencer/jarvis/tree/baseline/pre-blood) remains available independently.
