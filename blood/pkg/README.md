# Smart home packages

The four protocol libraries below use Blood 0.0.25 with no capabilities or foreign bindings. The caller supplies JSON and bytes and owns credentials, HTTP, decompression, storage and authorization.

| Package | Purpose | Dependencies |
| --- | --- | --- |
| smarthome | Common vacuum readings, battery ranges and room eligibility | Standard library |
| houseprotocol | Scoped tool definitions, input validation and canonical command envelopes | smarthome |
| ecovacs | T90S Omni queries, command envelopes, work state, map geometry and signed route packets | smarthome |
| homeassistant | Home Assistant entity validation, service requests and state decoding | smarthome |

Run `./blood/check-packages.sh` from the repository root to test them in isolation. The [sample consumer](../examples/house/main.blood) reads two synthetic devices through the same type. Use its path dependencies in your own workspace and omit the adapters you don't need. Sources are covered by the repository MIT license.

An Ecovacs query can be passed to a read-only transport. Keep the broader `Command` type behind the household's action policy. Building a command never sends it. Check a fresh map revision, selected room and station before dispatch. Do not replay a physical action after an uncertain result.

The adapters describe the tested subset of the protocols. Package interfaces are experimental. No registry publication is required.

## Native Apple packages

These packages use Blood's Objective-C interop. Copy the directories you need together with their dependencies, then declare explicit path dependencies and `allow_ffi: true` as in the [standalone example](../examples/appledemo/package.blood). The example builds without the server, browser, app code, Xcode project or household configuration.

| Package | Exports | Dependencies |
| --- | --- | --- |
| objc | Linear one-shot callback handle for the compiler's block ABI | Standard library |
| foundation | Object handles, string and date conversions, collections and autorelease pools | objc |
| eventkit | Event store, authorization, calendar discovery and event queries | foundation, objc |
| homekit | Service and characteristic access, home identifiers, lock states and notification bindings | foundation, objc |
| appleui | AppKit and UIKit window, control and delegate operations | foundation |

These are low-level bindings. Keep borrowed objects inside their autorelease pool, retain objects that must outlive a callback and balance block creation with release. UI must run on the main thread. Only call selectors applicable to the loaded framework and the receiver. The caller owns signing, permission prompts, callback registration and data policy. For HomeKit, link the framework in a signed Mac Catalyst app. See the [Blood apps](../apple) for working examples.
