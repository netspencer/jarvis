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

## Muse and Grok Bot

The `connector` command starts a **separate** listener on 127.0.0.1:8800. This is the only listener designed to sit behind a managed public TLS proxy. It offers discovery and MCP. Browser routes, the local token interface and normal HTTP tools are absent. Leave this mode off until the issuer, proxy and identities are ready. A cloud bot cannot use the Mac's loopback or a laptop's Rex tunnel by itself.

1. Choose a dedicated public HTTPS origin and a trusted authorization server. Set `JARVIS_DOMAIN` and `JARVIS_ISSUER` to their lowercase DNS names, without schemes, paths or ports. The issuer must support [Poppy sign-in and client metadata](https://personalagentprotocol.org/docs/1.0/spec#oauth), including protected resources for both the origin and its /mcp URL. This project is the resource server. It does not implement or provision the issuer.
2. Configure a private file at `JARVIS_INTROSPECTION_FILE` containing only the Base64 credentials for Basic authentication to the issuer's [RFC 7662](https://www.rfc-editor.org/rfc/rfc7662.html) endpoint at /introspect. Protect the file with mode 0600. This profile expects active bearer access tokens with an expiry, exact issuer, single string MCP audience, subject, client ID and space-delimited scopes. It rejects key-bound tokens. Use a dedicated introspection policy that never marks refresh tokens active here.
3. On the home Mac, set `JARVIS_SUBJECT` and `JARVIS_CLIENT` from the trusted issuer for the intended user and client. With the same DB, domain and issuer, run `bin/jarvis link 'Muse staging' read`. Repeat with a distinct client for Grok Bot. The local grant limits the issuer scopes `jarvis:read`, `jarvis:edit` and `jarvis:control`. The latter two include the access described in the table. No unlinked identity can use a tool. Use devices and revoke to remove the binding.
4. Run `bin/jarvis connector`. Terminate TLS at the proxy, enforce limits on requests, redact credentials and bodies, and forward only POST /mcp and GET /.well-known/{poppy.json,oauth-protected-resource,oauth-protected-resource/mcp}. Set upstream Host to `127.0.0.1:8800`. Browser origins are rejected. Do not proxy the controller or give cloud agents a Rex login.
5. For Muse, check the public domain with the [implementation kit](https://personalagentprotocol.org/kit/company). This implements the token-only MCP path in section 7. Poppy-Session claims are ignored. There is no shared conversation or browser session. For [Grok Bot](https://docs.grok.com/grok-bot/mcp), use an OAuth Streamable HTTP connector at the HTTPS /mcp URL. Begin with read-only access and verify revocation before enabling edits.

### Grok Bot setup

Grok Bot [accepts custom remote MCP servers](https://docs.grok.com/grok-bot/computer-and-apps#connect-an-app). In the desktop client, go to **Connect apps** and select **Add a custom connector**.

| Field | Value |
| --- | --- |
| Name | Jarvis |
| Type | Remote HTTPS |
| Server URL | `https://<JARVIS_DOMAIN>/mcp` |
| OAuth client ID | The client registered at the issuer and linked on the home Mac |
| OAuth client secret | Supply only if the issuer registered a confidential client |
| Custom headers | Leave blank |

Save with **Add plugin**. Sign in through the issuer. Verify the read grant returns exactly four tools. Ask for the vacuum state, verify edits are absent, revoke the test device on the Mac and confirm the next call fails. Repeat separately for Muse. Keep write access off until both identity and scope checks work in the actual client.

The emitted discovery document was checked against the [official JSON Schema](https://personalagentprotocol.org/kit/company/schemas/poppy.schema.json). The test suite uses synthetic identities and no external authorization server. Public HTTPS, provider sign-in, client registration, marketplace review and actual agent calls remain unverified. No household details belong in discovery.
