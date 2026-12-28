# Jarvis

Jarvis runs a home controller, a presentation display and a private Ecovacs map. Blood builds one macOS executable with a native Blood window, two embedded Blood WebAssembly clients, a scheduler, an Ecovacs observer and a scoped HTTP and MCP interface. The Mac uses launchd for supervision and Rex for remote operator access.

For a JavaScript-free Mac build, run `./blood/build.sh --native-only`. It writes `blood/bin/native/jarvis` and `blood/bin/native/Jarvis.app` separately, leaving the web-enabled build in place. The native window includes household and vacuum controls. The interactive 3D map, route replay and browser display require the web build.

All first-party native code is Blood. [Reusable Apple bindings](blood/pkg) call Apple's frameworks directly. The Blood UI dependency and native libraries still use C internally. The web build uses JavaScript for browser APIs and Three.js. Muse and Grok Bot are integration targets. External OAuth and HTTPS deployment are required for cloud use.

Run `./blood/build.sh` and `./blood/preview.sh start` on a configured Apple Silicon Mac. The [controller](http://127.0.0.1:8797/) and [display](http://127.0.0.1:8798/) use native Blood services for pairing, household state, reminders, voice, display sessions and Ecovacs. The default runtime requires no Rust, Python or Home Assistant service.

See the [device packages](blood/pkg), [home Mac and Rex setup](docs/home-mac.md) and [HTTP, MCP, Muse and Grok Bot integration](docs/house-protocol.md).

[Private home connections](docs/home-connections.md) add an agenda and read-only Apple Home observations to a paired browser. The optional [Apple apps](blood/apple) call EventKit and HomeKit directly from Blood. The Blood controller works without either app.

See [setup, stack research and limitations](docs/blood-port.md) for the toolchain, pairing, provider configuration, backup and tests. The [archived stack](https://github.com/netspencer/jarvis/tree/baseline/pre-blood) remains available independently.
