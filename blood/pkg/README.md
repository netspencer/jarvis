# Smart home packages

These libraries are written in Blood 0.0.25. They request no capabilities and have no foreign bindings. The caller supplies JSON and bytes and owns credentials, HTTP, decompression, storage and authorization.

| Package | Purpose | Dependencies |
| --- | --- | --- |
| smarthome | Common vacuum readings, battery ranges and room eligibility | Standard library |
| houseprotocol | Scoped tool definitions, input validation and canonical command envelopes | smarthome |
| ecovacs | T90S Omni queries, command envelopes, work state, map geometry and signed route packets | smarthome |
| homeassistant | Home Assistant entity validation, service requests and state decoding | smarthome |

Run `./blood/check-packages.sh` from the repository root to test them in isolation. The [sample consumer](../examples/house/main.blood) reads two synthetic devices through the same type. Use its path dependencies in your own workspace and omit the adapters you don't need. Sources are covered by the repository MIT license.

An Ecovacs query can be passed to a read-only transport. Keep the broader `Command` type behind the household's action policy. Building a command never sends it. Check a fresh map revision, selected room and station before dispatch. Do not replay a physical action after an uncertain result.

The adapters describe the tested subset of the protocols. Package interfaces are experimental. No registry publication is required.
