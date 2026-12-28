# Jarvis • Blood experiment

Jarvis runs a home controller, a presentation display and a private Ecovacs map. This branch builds both web interfaces from Blood to WebAssembly and runs a native Blood HTTP server on loopback.

See the [stack research, build instructions and migration boundaries](docs/blood-port.md). The existing Rust service and device bridge are still required. The [pre-port baseline](https://github.com/netspencer/jarvis/tree/baseline/pre-blood) remains available independently.
