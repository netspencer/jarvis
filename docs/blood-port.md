# Running Jarvis in Blood

The [baseline](https://github.com/netspencer/jarvis/tree/baseline/pre-blood) points to `92b6940`. Jarvis runs a standalone Blood controller, display, reminder scheduler and Ecovacs observer. The database and device files stay private to the installation.

## Stack decision

Blood 0.0.25 compiles the native services and the browser state machines. Both web interfaces share one zero-import WebAssembly module. The device observer and display are separate processes so their work can continue independently of the controller.

| Evidence | What we took from it |
| --- | --- |
| [Blood](https://blood-lang.org/), [0.0.25 release](https://github.com/anomalyco/blood/releases/tag/v0.0.25) and [package guide](https://github.com/anomalyco/blood/blob/v0.0.25/docs/guide/packages.md) | Pin the compiler in the workspace and the HTTP dependencies in the lock file. Fetch package receipts before checking and building with `--frozen`. |
| [Blood Watch at 405932f](https://github.com/anomalyco/blood-watch/tree/405932fd8ca80c6b254bff035e17442fb6856058) and its [browser port](https://github.com/anomalyco/blood-watch/blob/405932fd8ca80c6b254bff035e17442fb6856058/web/port.blood) | A concrete prior implementation of native HTTP plus a dependency-free core and a browser state machine. We adopted its packed buffer pattern and attributed it in [THIRD_PARTY](../blood/THIRD_PARTY.md). Our bridge also drives live 3D, fetch, timers and media. |
| [blood-web at 0cad9e7](https://github.com/anomalyco/blood-web/tree/0cad9e775519704e4b986a0b8c9a15ffa6078bd4) | Its islands and DOM patcher are promising. The project describes itself as very early and lists an HTTP host as missing. A retained Three.js canvas keeps the orbit camera, picking and GPU resources alive independently of UI updates. Revisit the patcher if more controls need incremental updates. |
| [Blood HTTP package](https://github.com/anomalyco/blood/blob/v0.0.25/pkg/http/README.md) | Upstream calls its TLS and crypto early and unaudited. Bind to loopback, contact a fixed local service, and keep external TLS, cloud login and secrets out of the experiment. |
| [Kit Langton’s announcement on X](https://x.com/kitlangton/status/2135472599459320165), [follow-up](https://x.com/kitlangton/status/2135472601015427407), [Blood’s request for ports](https://x.com/blood_lang/status/2135520165886587268) and [demo](https://x.com/blood_lang/status/2135521645368615173) | These posts helped identify the project and other experiments. They do not establish production readiness or Jarvis performance. We based the decision on the source above and local runs. |
| [Blood desktop UI](https://github.com/anomalyco/blood/tree/v0.0.25/pkg/ui) | The [native Mac window](../blood/server/desktop.blood) uses Blood UI and the same scoped HTTP tools as remote clients. The 3D renderer remains web-specific. |

## What runs

| Process | Responsibility |
| --- | --- |
| `bin/jarvis desktop` | Native Mac client using a private [local or Rex-forwarded grant](home-mac.md). |
| `bin/jarvis agent` | Local [HTTP and MCP tools](house-protocol.md) on 127.0.0.1:8799. |
| `bin/jarvis connector` | Optional OAuth and Poppy integration on 127.0.0.1:8800, with a separately operated HTTPS front end. |
| `bin/jarvis serve` | The [controller](http://127.0.0.1:8797/) and same-origin HTTP API. Blood validates pairing, session roles, origin and host. It handles the home snapshot, assistant turns, command receipts, groceries, reminders, room requests and model delivery. |
| `bin/jarvis display` | The [presentation display](http://127.0.0.1:8798/) and separate display-only API. Polling, acknowledgement deadlines, session expiry and local blanking protect the grocery card. This listener does not serve controller routes. |
| `bin/jarvis scheduler` | Marks due reminders and expires stale display cards, interrupted turns and unclaimed jobs, even with no browser open. |
| `bin/jarvis watch` | Renews a US account via macOS Keychain, selects exactly one T90S OMNI, reads battery, work state, dock, positions, trace, cached maps and room polygons. It owns the one-pass room command and history archive. Optional when Ecovacs is unconfigured. |

The [Blood server](../blood/server) uses the existing [SQLite schema](../migrations) with [additive tables](../blood/server/schema.sql). Blood calls [SQLite](../blood/server/sqlite.blood), [libcurl](../blood/server/transport.blood), [macOS Keychain](../blood/pkg/keychain), [CommonCrypto](../blood/server/native.blood), [OpenSSL EVP](../blood/server/vendor.blood) and [liblzma and Zstandard](../blood/server/codec.blood) directly through allowlisted FFI declarations. Jarvis ships no C source. The Blood toolchain, its UI package and these libraries still use native code. SQL, permissions, protocol handling and household state transitions live in Blood. [Controller](../blood/host.js) and [display](../blood/display.js) hosts supply browser APIs. [Blood WebAssembly](../blood/browser/port.blood) supplies the views and interaction state, including [request and feed lifetimes](../blood/core/client.blood), [map geometry, selection and framing](../blood/core/geometry.blood), [WAV encoding](../blood/core/wav.blood) and [display acknowledgements](../blood/core/screen.blood). The browser hosts instantiate Wasm, apply HTML, manage timers and fetches, handle browser events and own [Three.js rendering](../web/src/floorScene.ts) and [media devices](../web/src/voice.ts).

The [previous implementation and deployment guide](https://github.com/netspencer/jarvis/tree/baseline/pre-blood) are preserved in the rollback tag. Stop its jobs before starting Jarvis. Use a separate checkout and a copy of the pre-cutover database if you need to roll back. Never run both observers against a robot at once.

## Build and run on Apple Silicon

For the Mac app, CLI and services without web assets, install the pinned Blood toolchain, Xcode command line tools and `brew install xz zstd openssl`. Run `./blood/build.sh --native-only`. This build skips Node, npm, the WebAssembly linker, browser bundles and browser tests. It embeds only the database migrations and schema. Run `blood/bin/native/jarvis agent` using the [same agent setup](house-protocol.md) and use `blood/bin/native/Jarvis.app` with the [desktop grant](home-mac.md). The executable keeps HTTP and MCP available. Controller and display HTML, scripts, CSS and Wasm return 404. The default build and preview jobs still use `blood/bin/jarvis`.

For the web build, install Xcode command line tools, Node and npm. The build targets Homebrew under `/opt/homebrew`. Apple Clang builds the native application. Homebrew LLVM builds the browser module. Use the pinned [Blood installer](https://blood-lang.org/install.sh) and LLVM with wasm32 support.

```sh
brew install llvm lld xz zstd openssl
mkdir -p .local
curl -fsSL https://blood-lang.org/install.sh -o .local/install.sh
sh .local/install.sh --version 0.0.25 --root "$PWD/.local/toolchain"
npm ci --prefix web
./blood/build.sh
./blood/preview.sh start
./blood/preview.sh status
(cd blood && bin/jarvis pair "Controller")
(cd blood && bin/jarvis display-code "Presentation display")
```

Use the two five-minute codes on their respective pages. Never paste codes in an issue or log. `preview.sh` runs this login's loopback services. Use `./blood/preview.sh stop` to unload them. After rebuilding, stop and start to pick up the new executable. The binary embeds both web clients and database migrations. Set an absolute `JARVIS_DB` outside the `blood/` working directory. Use `bin/jarvis devices` and `bin/jarvis revoke ID` locally.

The default database is `.local/native/house.sqlite`. Set `JARVIS_DB` to an absolute file in a private directory for a different instance. A copied database has independent edits and revocation state. Cookies on the same host can overlap across ports. Use separate browser profiles for independent installations. Never run two observers issuing commands to the same physical device.

## Ecovacs US

The [pinned DeebotUniverse client](https://github.com/DeebotUniverse/client.py/tree/35173e72d9582263c418e878b1796e8225b5d4c5) was the protocol reference for [sign-in](../blood/server/enroll.blood), [portal requests](../blood/server/ecovacs.blood), [geometry](../blood/pkg/ecovacs/map.blood) and [trace decoding](../blood/pkg/ecovacs/tracking.blood). The optional setup step downloads one pinned reference file, verifies its checksum and imports the client configuration locally. It does not execute Python. Keep the resulting files private.

```sh
export JARVIS_ECOVACS_DIR="$PWD/.local/ecovacs"
./blood/configure-ecovacs.sh
# For a new account or an expired session only
(cd blood && bin/jarvis enroll)
(cd blood && bin/jarvis probe)
./blood/preview.sh stop
./blood/preview.sh start
```

Preserve the verified `ecovacs-client-id` when migrating an existing setup. The account entry is `Jarvis Ecovacs` for `US` in Keychain. Watch mode never enters a password or requests an email. Enrollment uses local macOS dialogs. `bin/jarvis forget` removes the shared US Keychain entry and will affect the baseline too. An existing private history file can seed the archive. Supply a matching `ecovacs-<revision>.glb` in the device directory for 3D. An optional `ecovacs-rooms.json` contains a previously verified layout for offline browsing. Floor plans, room names, recordings, tokens and databases must stay out of Git.

The controller polls every two seconds while visible. Radio and cloud delays affect freshness. Historical playback advances points and preserves gaps. When the active map is unknown the saved layout is view-only. Room cleaning requires a current revision, a matching room, fresh observations and an idle or docked robot. The [observer](../blood/server/observer.blood) claims a short-lived job before I/O, fetches the map and work state again, and checks revocation before sending a single one-pass command. An uncertain reply is never retried. Do not interpret a queued request as observed cleaning.

## Optional providers and limitations

The preview script does not configure cloud speech, Anthropic or Home Assistant secrets. The standalone CLI can run with a private environment. Use `JARVIS_PROFILE=live` and the relevant `ANTHROPIC_API_KEY`, `JARVIS_ANTHROPIC_MODEL`, `ELEVENLABS_API_KEY` and `ELEVENLABS_VOICE_ID` settings for cloud features. An intentional recording goes to ElevenLabs. A request outside the local grammar may send its transcript to Anthropic. Transcripts and replies are stored in SQLite. Audio is processed in memory. Replaying a live voice reply requests synthesis again and may incur provider charges.

The [assistant](../blood/server/assistant.blood) handles one operation per turn. Its local grammar includes “Add milk to groceries”, “List reminders”, “Show groceries” and “Vacuum status”. The browser releases the second phase only for an active turn. Cancellation cannot recall external operations already submitted. The assistant supports single-step requests. General-purpose discovery and regions outside the US are unsupported. See [home Mac and Rex](home-mac.md) for remote access. Synchronous provider calls can delay the controller. Home Assistant uses `HA_URL`, `HA_TOKEN`, `HA_SCENE_NAME`, `HA_SCENE_ENTITY` and optionally `HA_VACUUM_ENTITY`. Use HTTPS or loopback. Direct Ecovacs mode takes precedence over a hub vacuum.

## Recovery and testing

From `blood/`, run `bin/jarvis verify` and `bin/jarvis backup /absolute/new-file.sqlite`. An existing destination is refused. Restore offline into a fresh path using `JARVIS_DB=/absolute/new-home.sqlite bin/jarvis restore /absolute/backup.sqlite`. Confirm integrity and pair again before switching over. Restores revoke sessions and discard pending physical actions. Backups contain private household data. Backups are manual.

The build runs Blood tests, browser type checks and the HTTP and MCP integration test. Run `./blood/check-packages.sh` to build the standalone example, followed by `npm --prefix web run test:e2e` for browser tests. The [test fixture](../web/tests/helpers/server.ts) launches the packaged binary in an empty directory with a disposable database and no real provider keys or device credentials. Install Chromium with `(cd web && npx playwright install chromium)` if needed. The suite exercises simulated movement and recordings. Live providers and physical movement require separate verification.
