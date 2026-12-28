# Running Jarvis in Blood

The [baseline](https://github.com/netspencer/jarvis/tree/baseline/pre-blood) points to `92b6940`. This experiment keeps the household database, pairing identities and physical device connection in one place. Switching controllers requires no database migration. Both can affect the same home.

## Stack decision

Use Blood 0.0.25 for the native HTTP entry point, the shared state transitions and both browser UIs. Compile the browser package to a single WebAssembly module with no host imports. Keep Three.js for the house, browser APIs for audio and sockets, and the established service for durable writes. The fastest way to evaluate this design is to run the same scenarios on both controllers using a disposable database.

| Evidence | What we took from it |
| --- | --- |
| [Blood](https://blood-lang.org/), [0.0.25 release](https://github.com/anomalyco/blood/releases/tag/v0.0.25) and [package guide](https://github.com/anomalyco/blood/blob/v0.0.25/docs/guide/packages.md) | Pin the compiler in the workspace and the HTTP dependencies in the lock file. Fetch package receipts before checking and building with `--frozen`. |
| [Blood Watch at 405932f](https://github.com/anomalyco/blood-watch/tree/405932fd8ca80c6b254bff035e17442fb6856058) and its [browser port](https://github.com/anomalyco/blood-watch/blob/405932fd8ca80c6b254bff035e17442fb6856058/web/port.blood) | A concrete prior implementation of native HTTP plus a dependency-free core and a browser state machine. We adopted its packed buffer pattern and attributed it in [THIRD_PARTY](../blood/THIRD_PARTY.md). Our bridge also drives live 3D, fetch, timers and media. |
| [blood-web at 0cad9e7](https://github.com/anomalyco/blood-web/tree/0cad9e775519704e4b986a0b8c9a15ffa6078bd4) | Its islands and DOM patcher are promising. The project describes itself as very early and lists an HTTP host as missing. A retained Three.js canvas keeps the orbit camera, picking and GPU resources alive independently of UI updates. Revisit the patcher if more controls need incremental updates. |
| [Blood HTTP package](https://github.com/anomalyco/blood/blob/v0.0.25/pkg/http/README.md) | Upstream calls its TLS and crypto early and unaudited. Bind to loopback, contact a fixed local service, and keep external TLS, cloud login and secrets out of the experiment. |
| [Kit Langton’s announcement on X](https://x.com/kitlangton/status/2135472599459320165), [follow-up](https://x.com/kitlangton/status/2135472601015427407), [Blood’s request for ports](https://x.com/blood_lang/status/2135520165886587268) and [demo](https://x.com/blood_lang/status/2135521645368615173) | These posts helped identify the project and other experiments. They do not establish production readiness or Jarvis performance. We based the decision on the source above and local runs. |
| [Blood desktop UI](https://github.com/anomalyco/blood/tree/v0.0.25/pkg/ui) | A future Mac app can call the same core events and read the same state. Prototype a native status window first. The current HTML fragments and Three.js renderer are web-specific. |

## How it works

- [Native server](../blood/server/main.blood) serves the controller and forwards allowlisted API routes to `127.0.0.1:8787`. It checks host and request origin, forwards only the controller session cookie, and checks room revision and robot readiness again before forwarding a clean. Rust still authorizes, deduplicates and dispatches the operation. The extra read cannot eliminate changes between check and dispatch.
- [Blood core](../blood/core) owns pairing views, controls, command bodies, consent, confirmation, SVG paths and markers, history and the display state machine. [Browser exports](../blood/browser/port.blood) provide separate controller and display sessions. [The bridge](../blood/bridge.js) copies JSON events and frames through WASM memory. Neither interface mounts React.
- [Controller host](../blood/host.js) handles browser I/O, scene projection, hit testing and media. It reuses [Three.js rendering](../web/src/floorScene.ts) and [audio support](../web/src/voice.ts). Status polls every two seconds while visible. Household state and map metadata refresh every 5.5 seconds. Positions depend on Ecovacs observations. The dock is a fallback when the robot reports docked, and replay advances recorded points rather than inferring speed or filling gaps.
- [Display host](../blood/display.js) runs on the existing display origin with its own pairing, WebSocket and timeout handling. The [Blood display](../blood/core/screen.blood) accepts approved grocery fields, validates presentation IDs, and requests a render acknowledgement. Closing, disconnecting or exhausting the acknowledgement deadline clears the card. The original React entry points remain available.
- [Rust](../src/server.rs) still owns SQLite, sessions, reminders, command receipts, presentation coordination, assistant providers and device integration. The existing Ecovacs bridge still handles the vendor protocol and private map files. Long upstream calls may delay other work. There is no remote Blood listener, native Mac app, or standalone Blood replacement for the household daemon.

## Build on macOS

Use Xcode command line tools, Rust and Cargo, Node and npm, and Homebrew LLVM and LLD for the wasm32 target. The tested Apple Clang lacked that target. From a checkout of this branch, install the pinned [official toolchain](https://blood-lang.org/install.sh) locally and build.

```sh
brew install llvm lld
mkdir -p .local
curl -fsSL https://blood-lang.org/install.sh -o .local/install.sh
sh .local/install.sh --version 0.0.25 --root "$PWD/.local/toolchain"
npm ci --prefix web
./blood/build.sh
cargo build
```

The [build script](../blood/build.sh) checks and tests Blood, builds the native program and WASM, then builds the original web assets and adds the display bundle. Running Vite alone afterwards clears the display bundle. Keep generated binaries, local configuration, household models, telemetry and credentials out of Git.

If the existing service already listens on 8787, leave it running. For an isolated development installation with those ports free, start the adapter in its own terminal. The development profile uses simulated providers.

```sh
mkdir -p .local/demo
target/debug/jarvis serve --profile dev --data-dir "$PWD/.local/demo" \
  --db-path "$PWD/.local/demo/jarvis.sqlite" \
  --control-addr 127.0.0.1:8787 --display-addr 127.0.0.1:8788
```

Run the native controller from the Blood directory so it can resolve its public assets.

```sh
(cd blood && bin/jarvis)
```

Open [Blood controller](http://127.0.0.1:8797/) or [original controller](http://127.0.0.1:8787/control). The two ports share the existing controller cookie on the same host. Signing out affects both. Use the [pairing procedure](runbook.md) with the database of the service you started if needed. The [Blood display](http://127.0.0.1:8788/assets/jarvis-tv.html) requires the **branch-built display service** with its extra assets. A separately running baseline still serves its [original display](http://127.0.0.1:8788/display). No production launch settings change in this checkout.

## Verification and next migration steps

Run `cargo test` and `npm --prefix web run test:e2e` after building. Install Chromium with `(cd web && npx playwright install chromium)` when needed. [Blood browser tests](../web/tests/blood.spec.ts) use synthetic geometry, intercepted vacuum commands, fake audio and disposable Jarvis services. They cover the WASM clients and adapter contracts. They do not send physical commands or exercise the native proxy end to end. Check the native listener separately with `curl -fsS http://127.0.0.1:8797/health`. An unauthenticated GET on `/api/vacuum` should return 401.

For the initial port we also built a separate copy of the native server with only the loopback ports changed. A Chrome session paired through that server with a disposable development adapter, added groceries, issued a typed request, submitted synthetic multipart audio, fetched the MP3 reply and signed out. This was a separate smoke test. The browser suite does not need an active home or a running listener on 8797.

Next, run both implementations of each read-only projection against the same sanitized snapshots and compare results. Move command validation and persistence behind typed Blood interfaces one operation at a time. Preserve receipt IDs and crash recovery before switching the writer. Never shadow a physical command by issuing it twice. Keep the working controller available until pairing, revocation, offline behavior and replay pass on both implementations.
