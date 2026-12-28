---
title: "Family computer on a Mac with two Apple TVs - Plan"
type: feat
date: 2026-12-18
artifact_contract: ce-unified-plan/v1
product_contract_source: ce-plan-bootstrap
execution: code
---

# Family computer on a Mac with two Apple TVs - Plan

## Goal Capsule

**Objective.** Someone in the kitchen can say “Add coffee to groceries and show the list.” Another family member can check off coffee on their phone and everyone watching the selected TV sees it disappear. If the TV is unavailable, the family still gets the correct list.

**Means.** Run one Rust service on the always-on Mac. Use a phone for voice and control, a dedicated Mac window for presentation, and AirPlay to either Apple TV (KTD1–KTD5).

**Start here.** Prove the two Apple TV paths with a harmless test window. Then get live phone edits onto a TV without any API keys. Only add voice once that loop works.

**Delivery.** One engineer owns the initial implementation, tests, and local installation. A second household member runs the final trial without coaching. The household controls pairing and screen selection. Stop a rollout if list edits duplicate, a shared screen reveals unrelated content, or a revoked device still has access.

---

## Product Contract

### Summary

The household has one shared grocery list. Each phone gets its own conversation. A family member can temporarily put the list on a screen for everyone. The Mac remembers household data between restarts. A phone can also use the list away from home through Tailscale.

### Problem Frame

A conversation can end while the activity continues. The person asking for coffee, the person looking at the list, and the person shopping can all be different. They need a shared, editable record and a clear answer about what actually happened.

### Requirements

**Everyday use**

- R1. Two paired controllers can add, read, check off and restore items against one durable list. Refreshing, retrying or reconnecting must preserve completed actions.
- R2. Support text and push-to-talk. Show what was heard, give a brief spoken response on the originating phone, and provide Stop and manual playback. Direct list controls work when speech or the model fails.
- R3. Show and dismiss a live grocery view on the active Mac presentation window. Demonstrate it separately on both Apple TVs. Handle “show that” within the same conversation.
- R4. Offer one follow-through action after the core demo. A household reminder appears in the app when due and remains available until acknowledged.

**Trust and availability**

- R5. Shared screens only receive approved household content. Keep private conversation context, configuration, microphone audio and credentials off the presentation channel.
- R6. Restrict remote access to approved devices. After a restart, recover the list and due reminders. Keep presentations blank until someone explicitly starts a new one.

### Success Criteria

- The same spoken request succeeds on each receiver in separate trials. A second device changes the visible list without another prompt.
- With the display closed, the phone confirms the saved item and explains that the display is unavailable. The next attempt to show the list does not add the item again.
- A family member can complete the flow on their own, including correcting a mistaken addition and stopping a spoken response.

### Scope Boundaries

The first demo ends at U5. The household pilot adds reminders, one optional lighting scene and operational checks. Defer wake words, dedicated room microphones, personal calendars, general memory, autonomous TV switching, simultaneous independent displays, voice identification and purchases. No locks, alarm controls or open-ended commands in this release.

---

## Planning Contract

### Assumptions

The Mac stays awake with a graphical user signed in during the pilot. It can already AirPlay to both Apple TVs. The actual receiver names, exact macOS version, behavior when locked, phone browser and existing home automation setup still need checking. No repository or existing application was present in the starting folder. All paths below are proposed.

Use a shared household profile for content, distinct device credentials, and an initial pilot with two phones or a phone and a second browser. Assume a personal Anthropic API account and ElevenLabs credentials for live tests. Keep both providers replaceable. A working Home Assistant installation is optional.

### Key Technical Decisions

- KTD1. Ship one native Rust binary with embedded React assets and a separate SQLite file. Use Tokio and [Axum WebSockets](https://docs.rs/axum/latest/axum/extract/ws/) for connected clients, [tokio-rusqlite](https://docs.rs/tokio-rusqlite/latest/tokio_rusqlite/) for database work and [reqwest](https://docs.rs/reqwest/latest/reqwest/) for HTTP. Keep deployment to one Mac. Defer Cloudflare until an integration needs a public callback.
- KTD2. Treat the two Apple TVs as destinations a person selects in [macOS Screen Mirroring](https://support.apple.com/guide/mac-help/stream-video-and-audio-with-airplay-mchld7e543a0/mac). Share only the presentation window. The service controls that window. An acknowledgement from the browser proves the view rendered there. It cannot prove an AirPlay connection or identify the physical receiver. Use a single active presentation and confirm it visually.
- KTD3. Route every interaction through the same Rust operations. Use [Rig tools](https://rig.rs/docs/concepts/tools/) and its [Anthropic provider](https://rig.rs/docs/integrations/model_providers/anthropic) to translate language into a bounded set of actions. Validate each call in Rust. Buttons and scheduled jobs can call the service directly. Store receipts separately from short-lived conversational context.
- KTD4. Start with a short recording sent on release to [ElevenLabs transcription](https://elevenlabs.io/docs/api-reference/speech-to-text/convert) and a complete confirmation sent to [streaming speech synthesis](https://elevenlabs.io/docs/api-reference/text-to-speech/stream). This simplifies turn boundaries and testing. Measure short commands before adopting realtime transcription, whose [commit guide](https://elevenlabs.io/docs/eleven-api/guides/how-to/speech-to-text/realtime/transcripts-and-commit-strategies) describes an initial two-second buffer.
- KTD5. Use [Tailscale Serve](https://tailscale.com/docs/features/tailscale-serve) for HTTPS on enrolled phones, both on Wi-Fi and away from home. Bind Axum to loopback. The Mac presentation browser uses localhost directly. The Apple TVs receive AirPlay and need no household account. The initial phone path requires Tailscale. Enable macOS Screen Mirroring separately over the home network. A dedicated LAN listener for future room hardware is a separate decision.

### Build order and effort

Planning estimates assume one engineer familiar with Rust and React, existing hardware and available accounts. Each range includes that unit’s checks. Allow about **5–8 focused days to the voice demo**, then **2–4 more days for the pilot**, plus a week of ordinary use. New smart home installation and unattended TV routing are outside these estimates.

| Unit | Depends on | Estimate | What can be demonstrated |
|---|---|---:|---|
| U1 | Existing equipment | ½ day | A dedicated window reaches each Apple TV |
| U2 | Empty project | 1–1½ days | Two authorized devices edit one list |
| U3 | U1, U2 | 1 day | A phone drives the live presentation |
| U4 | U2, U3 | 1–2 days | A typed request changes and shows the list |
| U5 | U4 | 1½–3 days | The same request works out loud |
| U6 | U2, U4 | 1 day | A due reminder survives a restart |
| U7 | U4, existing home hub | ½–1 day | One approved scene works, if available |
| U8 | U3–U6 | 1–2 days | Reboot, restore and household trial |

U1 can run alongside U2. If hardware is unavailable, use the Mac window to exercise U3–U5 and leave the physical TV acceptance check open. Skip U7 if no home hub is configured.

### How a request moves through the house

The service receives a turn once. A saved action and a presentation have separate outcomes.

```mermaid
flowchart TD
  A["Phone records one request"] --> B["Mac transcribes and checks tools"]
  B --> C["Save grocery and receipt in SQLite"]
  C --> D{"Presentation enabled?"}
  D -->|No| E["Phone confirms save only"]
  D -->|Yes| F["Update the Mac window"]
  F -->|Render confirmed| G["Phone confirms save and render"]
  F -->|Timeout| H["Keep the item and report uncertainty"]
  F -.-> I["Apple TV selected in macOS"]
```

### Interfaces and durable state

The following names define a starting contract. Keep one Cargo package and one frontend under `web/`. Compile assets at build time. Keep data and secrets outside the binary so upgrades can be rolled back.

| Surface | Contract | Rule |
|---|---|---|
| Phone at `/control` | Snapshot, list controls, microphone, text, last action and Undo | Only authenticated controllers may issue requests |
| Mac at `/display` | Blank screen, test card, groceries card | Local display credential, read-only, no transcript or arbitrary HTML |
| `POST /api/commands` | Stable client request ID, operation and typed arguments | For direct actions. Return the saved receipt on replay |
| `POST /api/turns` | Unique turn ID and text or audio | Start once. A retry returns the existing turn and results |
| `GET /api/turns/{id}` | Outcome per action and available playback | Only the initiating session can retrieve the turn |
| `POST /api/turns/{id}/stop` | Cancel the active turn | Reject new work for the turn and discard late output |
| `/ws` | Role-filtered updates, display commands and acknowledgements | Reconnect from authoritative state. Discard stale revisions |

**SQLite.** Start with devices and revocation times, grocery items with stable IDs and completion state, a monotonic list revision, turns, operation receipts, and later reminders. Commit each list mutation, revision and receipt in one transaction. Persist a unique request key per caller and a unique action key per turn and step. A repeated key with a different payload is a conflict. Within a turn, return the original receipt for identical normalized mutations across model steps. Quantities must be explicit. A newly requested action in another turn is distinct. Updates set the desired checked state explicitly. An already-open item with the same trimmed, case-insensitive name returns “already on the list.”

**Failure handling.** Persist the turn before dispatch. A restarted service marks unfinished turns interrupted, returns any completed receipts and asks the user to retry only missing work. Never replay an entire interrupted conversation automatically. A display timeout leaves saved data intact. Drop expired presentation commands. Keep cancel and dismiss separate.

**Privacy.** Send only the deliberate recording and spoken reply text to ElevenLabs, and only the transcript and minimum relevant shared context to the model. Keep raw audio and session history in memory with a short lifetime. Clear buffers after use. Store action outcomes and timing locally, omit raw transcripts, credentials and audio from logs. Disclose cloud processing in the microphone setup. Provider retention is separate from local deletion.

---

## Implementation Units

### U1. Prove the two AirPlay routes

Covers R3, R5 and R6. Start with the actual hardware. Record the results in `docs/airplay-check.md`.

1. Give the receivers distinct names. Open a dedicated Mac window containing a large harmless “A” and an updating clock. From Control Center, choose Screen Mirroring, select the first receiver and share only that window. Check for a passcode or a prompt. Verify the other TV and the rest of the desktop stay private.
2. Blank the window, stop AirPlay, select the second receiver and show “B”. Switch back. Record setup time, prompts, audio destination, whether a frozen frame remains and what happens to existing playback.
3. Repeat after the Mac locks, the TV sleeps and the Mac restarts. Record exactly what has to be reopened or reselected. If window-only sharing is unavailable, test a dedicated extended display with harmless content. Keep the family view disabled if it could expose the desktop.

**Exit.** Document a repeatable manual path on each receiver. If daily receiver selection prevents independent use at U3, continue the phone work and evaluate an independently paired foreground tvOS app on each TV before expanding the TV pilot. Require a live client acknowledgement before treating either as directly addressable.

### U2. Ship the shared list and private access

Covers R1, R5 and R6. Create `Cargo.toml`, `src/main.rs`, `src/auth.rs`, `src/store.rs`, `src/groceries.rs`, `migrations/001_core.sql` and `web/src/Control.tsx`. Commit dependency lockfiles. Provide a clean test profile with temporary data and no cloud credentials.

1. Serve the frontend, health endpoint and authenticated API on `127.0.0.1:8787` for controllers. Proxy the port with [Serve in background mode](https://tailscale.com/docs/reference/tailscale-cli/serve). Restrict tailnet access to the household. Issue a separate single-use display credential from the Mac admin command and exchange it locally on a second loopback port, 8788, outside Serve.
2. Generate a short-lived single-use pairing code from a local admin command. Exchange it over HTTPS for a revocable controller session. Rate-limit attempts, validate browser origins and use secure, HttpOnly, SameSite cookies for phones. Use a separate local display origin and reject browser origins outside the configured pair. Derive roles from the server record.
3. Implement snapshot, add, complete and restore. Update both controllers after commit. Fetch a fresh snapshot after a revision gap. Keep local controls usable when cloud APIs fail.

**Verify in `tests/groceries.rs` and `tests/access.rs`.** Drop the reply after saving coffee, resend the same request, and verify one row and one receipt. Race two check-offs and refresh. Try an expired code, an unpaired write, a display write, an unexpected WebSocket origin and a revoked connection. All unauthorized actions must fail.

### U3. Show a live view on the Mac

Depends on U1 and U2. Covers R1, R3 and R5. Add `src/display.rs`, `web/src/Display.tsx` and `web/tests/display.spec.ts`.

1. Open a separate, blank presentation window. Let the Mac user enable a temporary presentation session after confirming a test card on the intended TV. Start with a 15-minute session and a 2-minute idle timeout for a visible card. Display availability on the phone as “Mac window ready” or “Set up AirPlay.”
2. Send only the approved groceries view, its revision, a command ID, presentation session ID and deadline. Acknowledge after rendering. Wait up to three seconds for a matching acknowledgement. Without a server response confirming that acknowledgement by the deadline, the window clears itself and the phone treats the presentation as unconfirmed. Keep the visible list updated from committed changes. Provide Dismiss on the phone.
3. Blank on dismiss, session expiry, connection loss or page reload. Use a client-side timer so the Mac window can blank even if the server crashes. Before changing receivers, dismiss and end the old session. AirPlay loss alone may be invisible to the browser. A receiver can retain a frozen frame.

**Verify.** Add coffee, show it, check it off on a second phone, then dismiss. Repeat on the other TV. Close the window during Show and inject an old acknowledgement after reconnect. Also drop just the acknowledgement while the browser stays online. The phone must report an unconfirmed presentation and the window must clear. Requests naming a particular room prompt manual route selection until routing is verifiable.

**Usability check.** Start from an expired session with neither TV selected. Have a second person set up their chosen TV, show groceries and dismiss the card with only the on-screen instructions. If they need the developer, record the failed step and follow the U1 fallback before scaling to more rooms.

### U4. Add one bounded agent loop

Depends on U2 and U3. Covers R1–R3 and R5. Add `src/agent.rs`, `src/tools.rs`, `src/turns.rs` and `tests/turns.rs`. Start with a scripted model adapter, then run a live Rig request with one configured tool-capable Claude model.

- Expose `groceries.list`, `groceries.add`, `groceries.set_checked`, `display.show_groceries` and `display.dismiss` as logical tools. Map their names to provider-compatible identifiers. The model receives available capabilities. Rust supplies caller identity, operation IDs and authorization. Enforce a limit of five model turns and a deadline.
- Execute dependent actions in order. For “add and show”, confirm the addition first, then show the latest committed revision. For a missing display, return “Coffee is on the list. The Mac display isn’t ready.” For an ambiguous item, ask which one before updating. Resolve “that” only within the caller’s active session.
- Build confirmations from tool results. If the model stops responding after a write, return the stored outcome directly. Give Undo the saved item ID and check for intervening edits before reversal.

**Verify.** Exercise malformed calls, an invented tool, repeated provider output, two concurrent conversations and a model failure immediately after commit. Retrying a turn must retrieve receipts without issuing another write. A typed instruction to display private conversation content must fail.

### U5. Complete the spoken loop

Depends on U4. Covers R2, R3 and R5. Add `src/voice.rs`, `web/src/voice.ts`, `tests/voice.rs` and `web/tests/voice.spec.ts`.

1. Request [microphone permission](https://developer.mozilla.org/en-US/docs/Web/API/MediaDevices/getUserMedia) from a deliberate gesture on the phone’s HTTPS page. Show recording state. Cap input at 20 seconds. Release submits once. Cancel, page hiding or a lost gesture ends capture and discards unsent audio.
2. Use a supported browser recording format verified against the transcription endpoint, with mono WAV as the interoperability fallback. Send audio to the Mac. Transcribe on release, skip empty input and run the agent once. Treat partial captions as display-only if streaming is added later.
3. Speak a short receipt on the same phone. Start with MP3 playback and a visible Replay control for [browser autoplay restrictions](https://developer.mozilla.org/en-US/docs/Web/Media/Guides/Autoplay). Stop clears playback locally first. Allocate the turn ID on the phone before upload. Record Stop by caller and turn ID even if it arrives first, and reject a delayed upload for that canceled turn. Cancel pending provider work, block new dispatch and ignore late chunks by turn ID. Reconcile any action already in flight.

**Verify.** Try “milk,” a full add-and-show request, silence, permission denial, throttling and speech provider failure. Force Stop to arrive before the upload. Press Stop before transcription, between saving and showing, and during playback. Verify completed changes remain visible, a canceled recording cannot start a new action and stale audio stays silent. Record release-to-text and release-to-first-audio times on the actual phone.

**First demo.** With the window shared to TV A, speak the example in the Goal Capsule. Check off coffee on a second controller. Dismiss, end the session, switch manually to TV B, confirm the test card and open a new presentation session. Repeat the identical spoken request. Verify one active coffee entry on B, then check it off and restore it. Close the display and repeat with tea. Verify that tea is saved and the phone reports the display failure.

### U6. Add one dependable reminder

Depends on U2 and U4. Covers R4 and R6. Add `migrations/002_reminders.sql`, `src/reminders.rs`, `web/src/Reminders.tsx` and `tests/reminders.rs`.

Support create, list, cancel and acknowledge through the same handlers for controls and tools. Use the household timezone, initially `America/Los_Angeles`. Ask for a time if the request only says “tomorrow morning.” Confirm the resolved date and local time. Store the UTC due instant, timezone and state. A local scheduler makes a reminder due once in SQLite. Recheck overdue rows after launch and wake. Show the due item on connected controllers and on next open. Closed-phone push and unattended speaker announcements are deferred.

**Verify.** Advance a fake clock over a due time while the service is down. Restart twice and verify one pending card. Acknowledge on one device and check the other. Test a canceled reminder and ambiguous daylight-saving times. Repeat the same creation call in two model steps of a single turn and verify one durable reminder.

### U7. Connect one lighting scene if available

Depends on U4 and a configured Home Assistant instance. Covers the smart home extension of R2 and R5. Add `src/home.rs` and `tests/home.rs`. Use the [Home Assistant WebSocket API](https://developers.home-assistant.io/docs/api/websocket/) from the Mac to expose a single preconfigured lighting scene. Resolve the friendly name to an allowlisted entity server-side. Keep tokens on the Mac. Disable the tool when unconfigured.

**Verify.** Run the scene once and observe the actual light. Distinguish a service accepting an action from confirmed device state. Reject unknown entities, handle a disconnected hub and avoid repeating an uncertain command. If a hub is needed later, [Home Assistant documents a macOS VM setup](https://www.home-assistant.io/installation/macos/).

### U8. Install and rehearse recovery

Depends on U3–U6. Covers R1–R6. Add `ops/launchd/`, `docs/runbook.md`, `tests/recovery.rs` and `web/tests/household.spec.ts`. Package the release and write down the data directory, service account, configuration, backup location, update procedure and manual AirPlay steps.

- Start the Rust service as a user [LaunchAgent](https://developer.apple.com/library/archive/documentation/MacOSX/Conceptual/BPSystemStartup/Chapters/CreatingLaunchdJobs.html) for the pilot. Configure crash restart. Keep secrets out of browser assets, logs and source control. Verify the Mac stays awake with the display off. Test a restart after login. [Tailscale’s macOS comparison](https://tailscale.com/docs/concepts/macos-variants) lists pre-login support only for the CLI daemon variant. Record login, browser and AirPlay recovery separately.
- Make a nightly [SQLite online backup](https://www.sqlite.org/backup.html) and a pre-upgrade snapshot to a protected location off the Mac. Restore into an isolated profile and compare items, receipts and reminders. On rollback, stop writes, preserve the current database, restore the prior binary and use a compatible snapshot only if required. Reconcile later edits before resuming. After a database restore, invalidate restored sessions and pairing codes before reopening access. Re-pair approved devices. Verify that a phone revoked after the snapshot stays denied.
- Verify access from a phone over cellular with Tailscale connected. Disconnect Tailscale and confirm denial. Shut down cloud access and verify direct local list controls from the Mac. Document the limitation if the phone cannot reach the tailnet.

**Verify.** Kill the service during a request and bring it back. Reconcile results, reconnect clients, check that no previous presentation reappears and run the full demo again after a reboot and login.

---

## Verification Contract

Create the following checks with the implementation. The names below are proposed repository entry points. No code or tests exist yet.

| Check | When | Required evidence |
|---|---|---|
| `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` | Every change | Formatting and lint pass |
| `cargo test --locked` | Every change | Temporary SQLite, fake clock, scripted provider and disconnect tests pass without cloud keys |
| `npm run build` and `npm run test:e2e` in `web/` | UI and release changes | Two controller contexts and a display pass against a disposable Rust server |
| Live phone trial | U5 and each voice change | Record 10 attempts including short requests. Aim for 9 correct on first try, no duplicate writes, and median first audio within 3 seconds of release |
| TV and recovery trial | U1, U3 and U8 | Log the actual receiver, visual result, previous TV state, confirmations, login steps and recovery time |
| Household trial | Seven ordinary days | Record missed or corrected items, unintended display starts, occasions requiring developer help and whether another person independently uses it |

For clean builds, install frontend dependencies from the lockfile, build the web assets, then build the Rust release with `cargo build --release --locked`. Provide a development profile using sample data, a scripted model, fake speech and a fake clock. Document a separate live profile for the Mac with model ID, personal API keys, voice ID, household timezone, data path and optional home hub credentials. Never run automated tests against the family database.

The performance targets are starting hypotheses. If the voice trial misses them, compare upload, transcription, tool, model and playback timing before changing transports. If handoff between TVs is the pain point, prioritize a dedicated receiver experiment before adding microphones.

---

## Definition of Done

**Demo.** U1–U5 pass on both Apple TVs one at a time. Another household member can make a change and see it reflected. A failed presentation, canceled turn or repeat request never silently corrupts the list.

**Pilot.** U6 and U8 pass, the household can recover without developer intervention using the runbook, and the live trial records actual results. Mark U7 as verified or disabled. Any unauthorized disclosure or duplicated write blocks wider rollout.

**Next release.** Choose the next feature from the trial. If everyone likes the voice flow but reaching for a phone is the obstacle, add a single kitchen microphone and speaker with local wake-word detection, a physical mute control and echo handling. If shared planning is the main request, add one read-only family calendar and a “tomorrow” card. Test the new feature in one room before expanding.
