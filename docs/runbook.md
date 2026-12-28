# Jarvis Family Computer — Operations & Household Recovery Runbook

This manual covers everyday household use, TV switching, reboot/crash recovery, device pairing, backups, upgrades, and rollback. It is written so **any household member** can operate and recover the system without developer help.

---

## 1. Architecture Overview

Jarvis runs as **one native Rust binary** (`~/.local/bin/jarvis`) on the always-on household Mac, with the compiled React web UI embedded inside the binary. All household data and secrets live **outside** the binary and **outside** git so upgrades are safe and reversible.

| Component | Location / Address | Purpose & Trust Boundary |
|---|---|---|
| Release binary | `~/.local/bin/jarvis` | Single service hosting API, WebSockets, scheduler, and embedded UI |
| Controller surface | `http://127.0.0.1:8787` (`/control`) | Phones & controllers. Exposed privately over HTTPS via **Tailscale Serve** (`https://<mac>.<tailnet>.ts.net`). Rejects display cookies and unknown browser origins. |
| Local Mac display | `http://127.0.0.1:8788` (`/display`) | Mac presentation window **only**. Never proxied over Tailscale. Read-only approved household views; never receives transcripts, private conversation context, audio, or credentials. |
| SQLite database | `~/.local/share/jarvis/jarvis.sqlite` | Durable groceries, revisions, turns, operation receipts, devices, and reminders (configurable via `JARVIS_DATA_DIR` / `JARVIS_DB_PATH`). |
| Secret environment config | `~/.config/jarvis/env` (`chmod 600`) | Profile, timezone, origins, and cloud API keys. Never committed to git, never bundled in browser assets, never printed in logs. |
| Service logs | `~/Library/Logs/jarvis/` | `stdout.log`, `stderr.log`, `backup-stdout.log`, `backup-stderr.log`. Raw transcripts, audio bytes, API keys, pairing codes, and cookies are never logged. |
| Backups | `$JARVIS_BACKUP_DIR` (off-Mac / synced folder) | Nightly SQLite online backups (03:15 local) and manual pre-upgrade snapshots. |
| LaunchAgents | `~/Library/LaunchAgents/com.jarvis.*.plist` | Starts Jarvis at user login, restarts on crash, and triggers nightly backups. |

**Privacy & Failure Invariants:**
- Cloud voice sends only the deliberate push-to-talk recording and spoken reply text to ElevenLabs, and only the transcript plus minimum shared household context to Anthropic.
- If the TV/display is unavailable, groceries and reminders still save normally and direct list buttons work even if cloud APIs fail.
- After any restart or crash, the presentation window starts **blank**, unfinished turns are marked **interrupted** (never auto-replayed), and all committed groceries and due reminders are preserved.

---

## 2. Quick Household Guide: Putting Groceries on a TV & Switching TVs

### Start Showing on an Apple TV
1. On the Mac, open (or focus) the dedicated browser window at `http://127.0.0.1:8788/display`. Confirm it is **blank**.
2. Click **Control Center** (top-right of Mac menu bar) -> **Screen Mirroring** -> select the desired Apple TV -> choose **share ONLY the presentation window** (never share the full desktop).
3. In the `/display` window, click **Show Test Card** and look at the TV to confirm the Test Card appears on the right room's TV and nothing else from the Mac is visible.
4. Click **Confirm & Enable Session** on `/display` (starts a 15-minute session; visible cards auto-blank after 2 minutes of inactivity).
5. On any paired phone, confirm the status reads **Mac window ready**, then use **Show on TV** or say *"Add coffee to groceries and show the list."*

### Switch to the Other Apple TV (Follow Exact Order)
> Always blank before stopping AirPlay — an Apple TV can hold a frozen frame if disconnected while a card is visible.

1. **Dismiss** any visible grocery card (tap **Dismiss** on your phone or click **Blank** on `/display`).
2. Click **End Session** on the Mac `/display` window and confirm the window is blank.
3. Open macOS **Control Center -> Screen Mirroring** and **stop AirPlay** to the current TV.
4. In **Control Center -> Screen Mirroring**, select the **other Apple TV** and share **only** the presentation window.
5. Show and visually confirm the **Test Card** on the new TV.
6. Click **Confirm & Enable Session** on `/display`.

> **Safety Rule:** If window-only sharing is unavailable and the Mac desktop or notifications appear on the TV, stop AirPlay immediately and keep the presentation session disabled (see [docs/airplay-check.md](airplay-check.md)).

---

## 3. Configuration: Dev Profile vs Live Profile

> **CRITICAL WARNING:**
> - **NEVER** run `cargo test`, Playwright E2E tests, or dev commands against the live household database (`~/.local/share/jarvis/jarvis.sqlite`). Always use a temporary or separate dev directory.
> - **NEVER** commit `~/.config/jarvis/env`, `.env`, API keys, or SQLite database files to git. Keep `~/.config/jarvis/env` set to `chmod 600`.

### Environment Variable Reference

| Variable | Dev Profile (`dev`) | Live Profile (`live`, in `~/.config/jarvis/env`) | Notes |
|---|---|---|---|
| `JARVIS_PROFILE` | `dev` | `live` | `dev` uses scripted LLM + fake STT/TTS; `live` uses Anthropic + ElevenLabs |
| `JARVIS_DATA_DIR` | `./data` (or `/tmp/...`) | `/Users/<user>/.local/share/jarvis` | Directory holding `jarvis.sqlite` |
| `JARVIS_DB_PATH` | *(optional override)* | *(defaults to `<JARVIS_DATA_DIR>/jarvis.sqlite`)* | Explicit SQLite path if overridden |
| `JARVIS_TIMEZONE` | `America/Los_Angeles` | `America/Los_Angeles` | IANA household timezone for reminders |
| `JARVIS_CONTROL_ADDR` | `127.0.0.1:8787` | `127.0.0.1:8787` | Always loopback; proxied by Tailscale Serve |
| `JARVIS_DISPLAY_ADDR` | `127.0.0.1:8788` | `127.0.0.1:8788` | Always loopback; local Mac only |
| `JARVIS_CONTROL_ORIGIN` | `http://127.0.0.1:8787` | `https://<mac>.<tailnet>.ts.net,http://127.0.0.1:8787` | Comma-separated allowed controller origins (strictly enforced on HTTP mutations & `/ws`) |
| `JARVIS_DISPLAY_ORIGIN` | `http://127.0.0.1:8788` | `http://127.0.0.1:8788` | Single local display origin |
| `JARVIS_SECURE_COOKIES` | `false` | `true` | Requires HTTPS for controller cookies in live mode |
| `ANTHROPIC_API_KEY` | *(not needed)* | `sk-ant-...` | Personal Anthropic API key |
| `JARVIS_ANTHROPIC_MODEL` | *(not needed)* | e.g. `claude-sonnet-4-5` | Configured tool-capable Claude model ID |
| `ELEVENLABS_API_KEY` | *(not needed)* | `sk_...` | ElevenLabs API key for STT/TTS |
| `ELEVENLABS_VOICE_ID` | *(not needed)* | `<voice-id>` | ElevenLabs voice ID for spoken confirmations |
| `HA_URL` | *(unset)* | *(optional)* `ws://homeassistant.local:8123/api/websocket` | Optional Home Assistant WebSocket URL (`ws://` or `wss://`, U7); leave unset to disable |
| `HA_TOKEN` | *(unset)* | *(optional)* `<long-lived-token>` | Optional Home Assistant token; stays strictly on Mac |
| `HA_VACUUM_ENTITY` | *(unset)* | *(optional)* `vacuum.robot` | One approved vacuum, independent of lighting |
| `HA_SCENE_ENTITY` | *(unset)* | *(optional)* `scene.kitchen_evening` | Allowlisted Home Assistant scene entity ID |
| `HA_SCENE_NAME` | *(unset)* | *(optional)* `Kitchen Evening` | Friendly name exposed to the model |
| `JARVIS_BACKUP_DIR` | *(not needed)* | e.g. `/Users/<user>/Library/Mobile Documents/com~apple~CloudDocs/jarvis-backups` | Protected off-Mac or synced backup directory |
| `JARVIS_BACKUP_RETENTION_DAYS` | *(not needed)* | `30` | Days to retain nightly backups (`0` disables pruning) |

### Cleaning

Jarvis runs without Home Assistant. The Cleaning panel supports either a direct T90S connection or a controllable Home Assistant vacuum. For direct readings set `JARVIS_ECOVACS_STATUS_FILE` to the absolute path of `~/.config/jarvis/ecovacs-status.json` before starting Jarvis. This takes precedence over Home Assistant vacuum control. Run `uv run ops/scripts/ecovacs-discover.py --mac --map --watch` on a US account for local Mac login prompts. The process keeps the session in memory and saves private snapshots. With room tracking enabled, the reader waits two seconds between active polls, five seconds while awaiting a new job and 30 seconds when idle. Network requests add to these intervals. The controller checks for new snapshots every two seconds. Readings expire after 90 seconds. The optional map is a snapshot at login, remains on disk alongside status, and is available at `GET /api/vacuum/map` only to paired controllers. Stop the watcher with Ctrl-C when running interactively.

To enable **one-room cleaning** add `--rooms` to the watcher command. This is opt-in, including in dev. Pair a controller, tap the floor plan or its room list, verify the name and press the named Clean button. Blank names appear as Room followed by the Ecovacs ID. The reader requires a private configuration directory and exactly one matching T90S. It exposes a local Unix socket in that directory. No cleaning action runs at sign-in or on room selection.

The paired `GET /api/vacuum/rooms` endpoint returns a floor plan, room IDs, labels and revision. Send `vacuum.clean_room` through the command endpoint with `room_id` and `revision` from that response. The bridge checks the active map and state again before sending a single `clean_V2` freeClean request. A changed map, missing ID or busy robot prevents dispatch. No automatic retry or whole-home fallback occurs. Wait for a status update and check the Ecovacs app before retrying an uncertain request. This action is available to paired controllers only, outside the language model tools. Use the physical controls or the Ecovacs app to interrupt a run.

For Home Assistant, use an existing vacuum entity. Set `HA_URL` to the WebSocket URL ending in `/api/websocket`, `HA_TOKEN` to the hub token and `HA_VACUUM_ENTITY` to the entity ID. The vacuum adapter derives its REST URL from the same host. Prefer `wss://` for encrypted transport. Restart Jarvis and check the reported state from a paired phone. Remove the entity setting and restart to disable it.

The controller refreshes status every 15 seconds. Only a hub that reports battery level on its vacuum entity will show a percentage. An accepted command means the hub received it. Check observed state before sending another command if the outcome is uncertain. Start covers the whole home or resumes a paused job. Room selection, cleaning schedules and maps are unavailable.

- Paired controllers can read `GET /api/vacuum` and use `POST /api/commands`. Use the same request ID only for retries of the same action from the same controller. The Mac display receives no vacuum data.
- For example, a dock request has the body `{"operation":"vacuum.command","request_id":"unique-id","args":{"action":"dock"}}`. Allowed actions are `start`, `pause` and `dock`. Never include account details or entity IDs.
- Try “Vacuum status” first. “Start the vacuum”, “Pause the vacuum” and “Dock the vacuum” operate the actual device when configured, including in the dev profile.

### Live map and route history

The room map distinguishes the last accepted target from the location calculated from the latest robot coordinates. A docked robot with no position reading uses the reported dock coordinates. Switch between **3D** and **Flat map** without losing the room selection or playback position. Tap to select, drag to orbit and pinch to zoom.

With `--rooms`, the reader saves up to ten observed routes in `ecovacs-history.json` beside the status file when the robot transitions to idle or docked. History starts with locally observed runs. Paired controllers can read `GET /api/vacuum/history`. The UI filters routes by map revision. Select a saved date or press **Replay** for the latest trace. Playback follows measured points and segment breaks at an adjustable speed. Point spacing in time is approximate. **Back to live** restores the latest reading and enables room selection when the robot is available. To clear history, remove the local history file and reload the controller. The route and dock coordinates stay out of the agent tool response.

For a private 3D view, place a self-contained GLB named `ecovacs-<revision>.glb` beside the status file using the revision from `GET /api/vacuum/rooms`. Keep it outside the repository and web assets. Use metres with Y up, floor at Y=0 and map point (x,y) at (0.05x,0,0.05y). Optional glTF node extras `cutaway` hold a two-component outward wall normal in X/Z, and `roomNames` maps room IDs to display labels. Cleaning always uses the original ID and map revision. The model endpoint requires a paired controller and the matching revision. Jarvis falls back to the flat map when the revision changes or 3D rendering is unavailable.

### Save a US session on macOS

Run `uv run ops/scripts/ecovacs-discover.py --mac --remember` to store the renewable account token and user ID under **Jarvis Ecovacs** in macOS Keychain. No password or one-time code is saved. The session grants account access. Keep it private. To start with saved credentials only, use the following command.

```bash
uv run ops/scripts/ecovacs-discover.py --mac --saved-only --watch --map --rooms
```

If the session expires, rerun with `--remember` to renew it. To remove the local Keychain entry, stop the reader and use `uv run ops/scripts/ecovacs-discover.py --mac --forget`. This does not revoke a server-side token or stop processes that already loaded it.

### Ecovacs discovery

Run `uv run ops/scripts/ecovacs-discover.py` from the repository in a private terminal. Use the account country and enter the password and any emailed code only at the prompts. Stay in the same process while waiting for the code. Discovery alone stores a random client ID in `~/.config/jarvis/ecovacs-client-id` and prints device classes. It does not save passwords, codes or access tokens, register a vacuum in Jarvis, or send cleaning commands.

For the T90S OMNI class `sxbjy2`, run `uv run ops/scripts/ecovacs-discover.py --status` to check battery, charging, work state and related product classes directly through Ecovacs. This works independently of Home Assistant and requires exactly one matching vacuum for status queries. An unknown reading means no matching observation was decoded. A shared UI family alone does not establish command compatibility.

The script pins a [proposed upstream login change](https://github.com/DeebotUniverse/client.py/pull/2114) because the released client returned error 0003 when requesting verification. First use may compile Rust dependencies. Run `uv run ops/scripts/test_ecovacs.py` to check the mocked flow without signing in. A recognized class indicates an available device profile. Verify real capabilities before relying on that profile.

### Running Dev Profile Locally

Unset the Home Assistant variables for a device-free test.
```bash
JARVIS_PROFILE=dev \
JARVIS_DATA_DIR=/tmp/jarvis-dev \
JARVIS_SECURE_COOKIES=false \
cargo run -- serve --seed-sample
```

---

## 4. Clean Build & Installation

### Pre-Release Verification (Dev Only — Never Against Live DB)
```bash
cd /Users/spencer/Developer/jarvis
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --locked
cd /Users/spencer/Developer/jarvis/web && npm ci && npm run build && npm run test:e2e
```

### Clean Release Build
Always install frontend dependencies from the lockfile, build embedded web assets first, then compile the Rust release binary:
```bash
cd /Users/spencer/Developer/jarvis/web && npm ci && npm run build
cd /Users/spencer/Developer/jarvis && cargo build --release --locked
```

### Install Binary, Directories, Config Template, and LaunchAgents
```bash
cd /Users/spencer/Developer/jarvis
./ops/scripts/install.sh
```
*(Pass `--skip-build` if you already ran the clean release build above, or `--binary /path/to/jarvis` to install a prebuilt binary.)*

`install.sh` performs these steps safely:
1. Saves any existing `~/.local/bin/jarvis` to `~/.local/bin/jarvis.prev` and installs the new release binary atomically.
2. Creates `~/.local/share/jarvis`, `~/.config/jarvis`, and `~/Library/Logs/jarvis` with `0700` permissions.
3. Creates `~/.config/jarvis/env` with `0600` permissions from a clean template (never overwrites an existing config).
4. Renders and installs `com.jarvis.family-computer.plist` and `com.jarvis.backup.plist` into `~/Library/LaunchAgents/` with absolute paths and **zero** hardcoded secrets.

After first install, edit `~/.config/jarvis/env` with your live keys, Tailscale origin, and `JARVIS_BACKUP_DIR`, then start the LaunchAgents (Section 7).

---

## 5. Tailscale Serve, Household ACLs & Connectivity Checks

### Configure Tailscale Serve (Controller Port Only)
Expose **only** port `8787` over HTTPS to your tailnet. **Never** expose port `8788` (the local Mac display).
```bash
tailscale serve --bg http://127.0.0.1:8787
tailscale serve status
```
Copy the printed `https://<mac-hostname>.<tailnet>.ts.net` URL into `JARVIS_CONTROL_ORIGIN` inside `~/.config/jarvis/env` (keep `http://127.0.0.1:8787` comma-separated if you also want local Mac fallback control), then restart the Jarvis LaunchAgent.

### Restrict Tailnet Access to the Household (Tailscale ACLs)
In the Tailscale Admin Console (**Access Controls**), restrict TCP port `443` on the Jarvis Mac (`tag:jarvis-host` or the Mac's user/host) strictly to approved household users/devices:
```json
{
  "groups": {
    "group:household": ["alice@example.com", "bob@example.com"]
  },
  "acls": [
    {
      "action": "accept",
      "src": ["group:household"],
      "dst": ["tag:jarvis-host:443"]
    }
  ]
}
```
Do **not** enable Tailscale Funnel (public internet exposure).

### Tailscale macOS Pre-Login Note (CLI Daemon vs GUI App)
Per [Tailscale's macOS variants documentation](https://tailscale.com/docs/concepts/macos-variants):
- **macOS GUI apps (App Store or Standalone)** only connect **after** a macOS user signs into the graphical desktop.
- Only the **CLI daemon (`tailscaled`)** connects before graphical login.
- Because the household pilot runs Jarvis as a user LaunchAgent and requires an active graphical login for AirPlay anyway, **a Mac reboot requires signing into the Mac user account** before both Tailscale (GUI) and Jarvis come back online. Record which variant you run in [docs/airplay-check.md](airplay-check.md).

### Remote, Disconnection & Cloud-Outage Verification
1. **Cellular + Tailscale ON:** Turn off Wi-Fi on a paired phone, confirm Tailscale is connected, open `https://<mac>.<tailnet>.ts.net/control`, and add + check off a test item.
2. **Tailscale OFF (Denial Check):** Disconnect Tailscale on the phone and reload `https://<mac>.<tailnet>.ts.net/control`. Confirm the connection fails/is denied.
3. **Cloud Outage Fallback:** With Anthropic/ElevenLabs unreachable (or keys disabled in a test), confirm direct list buttons (add, check off, restore, dismiss) still work.
   - *Limitation:* If the household internet is down and the phone cannot reach the Tailscale coordination/DERP path, phones cannot reach the Tailscale URL until connectivity returns; direct list controls remain usable locally on the Mac at `http://127.0.0.1:8787/control` (if `http://127.0.0.1:8787` is included in `JARVIS_CONTROL_ORIGIN`).

---

## 6. Device Pairing & Revocation

Run all admin commands locally on the Mac. Always point `--db-path` at the live database (or source `~/.config/jarvis/env` first). Pairing codes are single-use, expire automatically (default 300s), and are rate-limited against brute force.

### Pair a Household Phone (Controller)
```bash
~/.local/bin/jarvis admin pair-code \
  --device-name "Sarah iPhone" \
  --ttl-seconds 300 \
  --db-path "$HOME/.local/share/jarvis/jarvis.sqlite"
```
On the phone, open `https://<mac>.<tailnet>.ts.net/control`, enter the one-time code, and confirm the grocery list loads.

### Pair the Local Mac Presentation Window (Display)
```bash
~/.local/bin/jarvis admin display-code \
  --device-name "Mac Presentation Window" \
  --ttl-seconds 300 \
  --db-path "$HOME/.local/share/jarvis/jarvis.sqlite"
```
On the Mac, open `http://127.0.0.1:8788/display` and enter the one-time code.

### List Paired & Revoked Devices
```bash
~/.local/bin/jarvis admin list-devices \
  --db-path "$HOME/.local/share/jarvis/jarvis.sqlite"
```

### Revoke a Lost, Replaced, or Untrusted Device
Copy the device `id` from `list-devices` and run:
```bash
~/.local/bin/jarvis admin revoke-device \
  --id <DEVICE_ID> \
  --db-path "$HOME/.local/share/jarvis/jarvis.sqlite"
```
The revoked device is immediately disconnected and rejected on all future API and WebSocket requests.

### Emergency: Invalidate All Sessions & Unused Pairing Codes
```bash
~/.local/bin/jarvis admin invalidate-sessions \
  --db-path "$HOME/.local/share/jarvis/jarvis.sqlite"
```

---

## 7. Keeping the Mac Awake & Managing LaunchAgents

### Power Management (`pmset`) — Awake With Display Off
Configure the plugged-in Mac (`-c`) so the system never sleeps while allowing the built-in monitor to turn off, and automatically powers back on after a power outage:
```bash
sudo pmset -c sleep 0 disksleep 0 displaysleep 10 womp 1 autorestart 1
pmset -g custom
```
- Verify that the Mac stays reachable over Tailscale 15+ minutes after the Mac display goes dark.
- Check **System Settings -> Lock Screen** against your [docs/airplay-check.md](airplay-check.md) Test 3a results so automatic screen locking does not interrupt an active kitchen TV session unexpectedly.

### LaunchAgent Commands (`com.jarvis.family-computer` & `com.jarvis.backup`)
```bash
# Start (load) services for the signed-in user
launchctl bootstrap "gui/$(id -u)" "$HOME/Library/LaunchAgents/com.jarvis.family-computer.plist"
launchctl bootstrap "gui/$(id -u)" "$HOME/Library/LaunchAgents/com.jarvis.backup.plist"

# Check service status & PID
launchctl print "gui/$(id -u)/com.jarvis.family-computer"
launchctl print "gui/$(id -u)/com.jarvis.backup"

# Restart Jarvis cleanly
launchctl kickstart -k "gui/$(id -u)/com.jarvis.family-computer"

# Stop Jarvis cleanly (e.g., before maintenance or rollback)
launchctl bootout "gui/$(id -u)" "$HOME/Library/LaunchAgents/com.jarvis.family-computer.plist"

# Health checks
curl -fsS http://127.0.0.1:8787/health && echo
curl -fsS http://127.0.0.1:8788/health && echo

# Tail service logs (no secrets or transcripts are logged)
tail -f "$HOME/Library/Logs/jarvis/stdout.log" "$HOME/Library/Logs/jarvis/stderr.log"
```

---

## 8. Backups, Upgrades, Isolated Restore Verification & Rollback

### Nightly Automated Online Backup
`com.jarvis.backup.plist` runs `ops/scripts/backup.sh` every night at **03:15 local time**. It uses SQLite's online backup API (`jarvis admin backup`) so backups are consistent even while Jarvis is serving requests, writes atomically with `0600` permissions into `JARVIS_BACKUP_DIR`, and prunes old nightly backups after `JARVIS_BACKUP_RETENTION_DAYS` (default 30 days; `pre-upgrade` snapshots are never auto-pruned).

Run a manual backup at any time:
```bash
/Users/spencer/Developer/jarvis/ops/scripts/backup.sh --tag manual
```

### Pre-Upgrade Procedure
1. Take a dedicated pre-upgrade snapshot to your off-Mac/synced backup folder:
   ```bash
   /Users/spencer/Developer/jarvis/ops/scripts/backup.sh --tag pre-upgrade
   ```
2. Build and install (`install.sh` automatically copies the previous binary to `~/.local/bin/jarvis.prev`):
   ```bash
   /Users/spencer/Developer/jarvis/ops/scripts/install.sh
   ```
3. Restart Jarvis and verify health:
   ```bash
   launchctl kickstart -k "gui/$(id -u)/com.jarvis.family-computer"
   curl -fsS http://127.0.0.1:8787/health && curl -fsS http://127.0.0.1:8788/health
   ```

### Isolated Restore Verification (Safe Drill — Does Not Touch Live DB)
Periodically verify a backup by restoring it into a temporary directory and inspecting the data:
```bash
VERIFY_DIR="$(mktemp -d /tmp/jarvis-restore-verify.XXXXXX)"
/Users/spencer/Developer/jarvis/ops/scripts/restore.sh \
  --isolated \
  --src "$JARVIS_BACKUP_DIR/<backup-file>.sqlite" \
  --db-path "$VERIFY_DIR/jarvis.sqlite"

# Inspect devices (all restored sessions must be invalidated)
~/.local/bin/jarvis admin list-devices --db-path "$VERIFY_DIR/jarvis.sqlite"

# Optionally launch an isolated dev/inspection server on alternate ports to compare groceries, receipts & reminders
~/.local/bin/jarvis serve \
  --profile dev \
  --db-path "$VERIFY_DIR/jarvis.sqlite" \
  --control-addr 127.0.0.1:18787 \
  --display-addr 127.0.0.1:18788
# Press Ctrl+C when finished comparing, then remove the temp directory:
rm -rf "$VERIFY_DIR"
```

### Rollback & Live Database Restore Procedure
If an upgrade misbehaves or the database is damaged:
1. **Stop writes:**
   ```bash
   launchctl bootout "gui/$(id -u)" "$HOME/Library/LaunchAgents/com.jarvis.family-computer.plist" || true
   ```
2. **Preserve the current live database** (always keep a copy before touching anything):
   ```bash
   cp "$HOME/.local/share/jarvis/jarvis.sqlite" "$HOME/.local/share/jarvis/jarvis.sqlite.before-rollback.$(date -u +%Y%m%dT%H%M%SZ)"
   ```
3. **Restore the prior binary** (if rolling back a release):
   ```bash
   mv "$HOME/.local/bin/jarvis.prev" "$HOME/.local/bin/jarvis"
   ```
4. **Restore a compatible backup snapshot ONLY if required** (for example, if the database was corrupted or an incompatible schema migration ran). `restore.sh` automatically stops the LaunchAgent, preserves the current DB as `.pre-restore.<timestamp>`, restores the backup, verifies `PRAGMA integrity_check`, and **invalidates all restored sessions and unused pairing codes**:
   ```bash
   /Users/spencer/Developer/jarvis/ops/scripts/restore.sh \
     --src "$JARVIS_BACKUP_DIR/<backup-file>.sqlite" \
     --no-restart
   ```
5. **Reconcile later edits** if any grocery or reminder changes occurred after the backup timestamp (compare with the preserved `.pre-restore.*` file before resuming).
6. **MANDATORY SECURITY STEP — Re-Pair Approved Devices Only:**
   - Because any database restore invalidates all restored device sessions and unused pairing codes (`jarvis admin restore --invalidate-sessions`), **any phone revoked after the backup snapshot stays permanently denied**.
   - Start Jarvis (`launchctl bootstrap "gui/$(id -u)" "$HOME/Library/LaunchAgents/com.jarvis.family-computer.plist"`).
   - Issue fresh pairing codes (`jarvis admin pair-code` and `jarvis admin display-code`) **only** for currently approved household phones and the Mac display window.
   - Verify that a previously revoked phone still receives `401 Unauthorized` / access denied.

---

## 9. Post-Reboot & Crash Recovery Checklist

Use this checklist after a Mac reboot, power outage, or service crash. Complete each phase in order and check off every box.

### Phase A — Mac Login & Service Recovery
- [ ] Sign into the Mac's graphical user account.
- [ ] Confirm **Tailscale** is running and connected (menu bar icon or `tailscale status` & `tailscale serve status`).
- [ ] Verify Jarvis LaunchAgent started automatically:
  ```bash
  curl -fsS http://127.0.0.1:8787/health && echo
  curl -fsS http://127.0.0.1:8788/health && echo
  ```
  *(If either fails, run `launchctl kickstart -k "gui/$(id -u)/com.jarvis.family-computer"` and check `~/Library/Logs/jarvis/stderr.log`.)*
- [ ] Open Jarvis on a paired phone (`https://<mac>.<tailnet>.ts.net/control`). Confirm:
  - [ ] Existing grocery items and due reminders are intact.
  - [ ] If a crash happened mid-request, any interrupted turn shows clearly without duplicating already-saved items.

### Phase B — Presentation Browser Recovery
- [ ] Open (or reload) the dedicated Mac browser window at `http://127.0.0.1:8788/display`.
- [ ] **Confirm the window is completely BLANK** — no previous grocery card or stale presentation reappears after restart.
- [ ] Confirm the phone shows **Set up AirPlay** (not `Mac window ready`) until you intentionally start a new session.
- [ ] *(Only if prompted for a code)* Generate a display code with `~/.local/bin/jarvis admin display-code --device-name "Mac Presentation Window" --db-path "$HOME/.local/share/jarvis/jarvis.sqlite"` and enter it.

### Phase C — AirPlay Recovery
- [ ] Open macOS **Control Center -> Screen Mirroring** -> pick the intended Apple TV -> share **ONLY** the presentation window.
- [ ] Click **Show Test Card** on `/display` and visually verify the Test Card on that TV (and confirm desktop/other windows remain hidden).
- [ ] Click **Confirm & Enable Session** on `/display`.
- [ ] On a phone, verify status changes to **Mac window ready**, show the grocery list, check off an item, and dismiss the card.

### Recovery Drill Log (U8 Verification)

| Drill Date | Scenario (Crash / Reboot) | Phase A Time (s) | Phase B Blank Confirmed? | Phase C AirPlay Time (s) | Stale Card Reappeared? | Revoked Device Still Denied? | Notes |
|---|---|---:|---|---:|---|---|---|
| | Kill during turn (`kill -9`) | | | N/A | | | |
| | Full Mac reboot + login | | | | | | |
| | Restore from backup + re-pair | | | | | | |

---

## 10. Live Phone Voice Trial Log (U5)

Record **10 live attempts** on an actual enrolled phone (including short requests like `"milk"`, full `"Add coffee to groceries and show the list"`, silence, and pressing **Stop** mid-turn).

**Targets (Starting Hypotheses):**
- **Accuracy:** >= 9 of 10 correct on first try.
- **Safety:** **0** duplicate writes (and canceled turns must never execute new actions or play late audio).
- **Latency:** Median release-to-first-audio **<= 3,000 ms (3.0 s)**.
- *If targets miss:* Inspect `timings_ms` (`stt_ms`, `agent_ms`, `tts_ms`, `total_ms`) from the turn response before changing transports.

| # | Date | Phone / Browser | Network (Wi-Fi / Cell) | Spoken Phrase / Test Case | Transcript Accurate? (Y/N) | First-Try Correct? (Y/N) | Duplicate Writes (Must be 0) | Release-to-Text (ms) | Release-to-First-Audio (ms) | Notes |
|---:|---|---|---|---|---|---|---:|---:|---:|---|
| 1 | | | | `"Milk"` (short) | | | | | | |
| 2 | | | | `"Add coffee to groceries and show the list"` | | | | | | |
| 3 | | | | `"Check off coffee"` | | | | | | |
| 4 | | | | `"Add eggs and sourdough bread"` | | | | | | |
| 5 | | | | `"Show that"` (in same session) | | | | | | |
| 6 | | | | `"Dismiss the display"` | | | | | | |
| 7 | | | | `"Remind us to take out trash tomorrow at 8am"` | | | | | | |
| 8 | | | | Silence / empty recording (must skip cleanly) | | | | | | |
| 9 | | | | Press **Stop** during transcription or playback | | | | | | |
| 10 | | | | Away from home over Cellular + Tailscale | | | | | | |

**Trial Summary:**
- First-try correct: `___ / 10`
- Duplicate writes: `___` *(must be 0)*
- Median Release-to-Text: `_____ ms`
- Median Release-to-First-Audio: `_____ ms` *(target <= 3,000 ms)*

---

## 11. Seven-Day Household Trial Log (U8)

Run seven ordinary days of household use. **Stop the rollout immediately** if any of these occur:
1. List edits duplicate silently.
2. A shared screen reveals unrelated Mac content, private conversation text, or notifications.
3. A revoked device retains access.

| Day | Date | Household Member(s) | Used Groceries / Reminders? | TV(s) Used (A / B / None) | Missed or Corrected Items | Unintended Display Starts (Must be 0) | Developer Help Needed? (Y/N + Detail) | Independent Use Without Coaching? (Y/N) | Notes / Next-Release Feedback |
|---:|---|---|---|---|---|---:|---|---|---|
| 1 | | | | | | | | | |
| 2 | | | | | | | | | |
| 3 | | | | | | | | | |
| 4 | | | | | | | | | |
| 5 | | | | | | | | | |
| 6 | | | | | | | | | |
| 7 | | | | | | | | | |

**Pilot Exit Sign-Off:**
- Home Assistant scene (U7) status: `[ ] Verified` / `[ ] Disabled (not configured)`
- Second household member completed independent use & recovery without developer help: `[ ] YES` / `[ ] NO`
- Any stop condition triggered: `[ ] NO` / `[ ] YES (describe above)`
