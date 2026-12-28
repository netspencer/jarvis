# Jarvis household protocol

## Project goal

Build a composable smart-home runtime, Mac UI and device packages in Blood. A household owns a single executable on its home Mac. Rex provides transport and operator access. The same household capabilities must work through HTTP and MCP. Two primary integration targets are [Muse via Personal Agent Protocol 1.0](https://personalagentprotocol.org/docs/1.0/spec) and [Grok Bot via Streamable HTTP](https://docs.grok.com/grok-bot/mcp). Each needs an end-to-end test with an authorized account before we claim compatibility.

## Local agent endpoint

Build with `./blood/build.sh`. Set the same absolute `JARVIS_DB` and private device directory as the controller. A separate loopback listener isolates integrations from browser cookies, the display, audio and pairing routes. No agent has shell or database access through this interface.

```sh
cd blood
umask 077
bin/jarvis grant 'Local reader' read > ../.local/reader.token
bin/jarvis agent
```

The default address is `http://127.0.0.1:8799`. Use the returned secret as an Authorization bearer token. Never include it in a prompt, URL or checked-in configuration. A token belongs to one named principal and stays valid until revoked. List IDs with `bin/jarvis devices` and invalidate one with `bin/jarvis revoke ID`. A restore invalidates existing grants. A browser pairing code and an agent token are never interchangeable.

| Grant | Additional access |
| --- | --- |
| read (default) | Household snapshot, vacuum location and state, room names, saved routes. These are sensitive home data. |
| edit | Change groceries, undo your edits and manage reminders. |
| control | Send display, scene and physical vacuum requests. Give this only to an agent trusted to act without a second approval. |

`GET /v1/tools` returns the authorized catalog with JSON Schemas. `POST /v1/call` accepts the same object as the params of MCP tools/call. For example, send `{"name":"house.snapshot","arguments":{}}`. For every change, include a fresh `request_id` **inside arguments** and reuse that ID and grant on retries. An ID collision with different arguments is rejected. Accepted or uncertain physical work is never proof of completion. Check observations before asking to do anything again.

`POST /mcp` supports the [Streamable HTTP](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports) JSON response mode using the Blood mcp package. It handles the 2025-06-18 and 2025-11-25 handshake versions and 2026-07-28 per-request metadata. Clients must send JSON and accept JSON and event streams. No server-initiated messages, GET stream or server session ID. Run `node --test blood/agent.test.mjs` against a built binary to exercise both transports on a temporary, disconnected household.

The tool catalog describes the household operations. Missing devices and unconfigured providers still reject commands. Local administration, account management, voice recordings, the raw house model and arbitrary URLs stay outside the agent interface.
