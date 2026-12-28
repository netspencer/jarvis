# U1 AirPlay Hardware Verification Protocol (`airplay-check.md`)

This protocol verifies that a single dedicated Mac presentation window can be shared cleanly and privately to each of the household's two Apple TVs (**Receiver A** and **Receiver B**) one at a time via macOS Screen Mirroring (AirPlay), before expanding to daily household TV use.

> **Core Privacy & Control Rule (KTD2 / R5):**
> Jarvis controls only the local browser window at `http://127.0.0.1:8788/display`. A browser acknowledgement proves the card rendered in that Mac window, **not** that AirPlay is connected or which physical TV is showing it. Always confirm the visual Test Card on the intended TV before enabling a presentation session, and **keep the family display disabled if unrelated Mac desktop content could be exposed**.

---

## 1. Equipment Inventory

Fill this table before starting Test 1. Give Receiver A and Receiver B distinct, unmistakable names in Apple TV **Settings -> AirPlay and HomeKit -> Room / Name** (for example, `Living Room TV` and `Kitchen TV`).

| Item | Recorded Value | Notes |
|---|---|---|
| Verification Date & Tester | | |
| Mac Model & Chip | | e.g., Mac mini (M2) |
| macOS Version | | e.g., macOS 15.x |
| Presentation Browser | | Dedicated window for `http://127.0.0.1:8788/display` |
| Receiver A Name (Distinct) | | Physical room: |
| Receiver A Model & tvOS Version | | |
| Receiver B Name (Distinct) | | Physical room: |
| Receiver B Model & tvOS Version | | |
| Tailscale Version & macOS Variant | | GUI (App Store / Standalone) vs CLI daemon (`tailscaled`) |
| Phone 1 Model, OS & Browser | | Primary controller |
| Phone 2 Model, OS & Browser | | Second household member controller |

---

## 2. Preparation: Opening the Built-in `/display` Test Card

1. Ensure `jarvis serve` is running locally on the Mac (`curl -fsS http://127.0.0.1:8788/health` returns `{"status":"ok","role_surface":"display"}`).
   - *Note:* If running U1 before the Rust binary is built, open a standalone browser window displaying a harmless local test page with a large **"A"** / **"B"** and a live ticking clock, then re-verify with `http://127.0.0.1:8788/display` once U3 is built.
2. Open a **separate, dedicated browser window** (no other tabs, bookmarks bar hidden, private/unrelated windows kept out of this window) and navigate to:
   ```text
   http://127.0.0.1:8788/display
   ```
3. If prompted to pair the display window, generate a single-use display code in Terminal on the Mac:
   ```bash
   jarvis admin display-code --device-name "Mac Presentation Window" --db-path "$HOME/.local/share/jarvis/jarvis.sqlite"
   ```
   Enter the code on `/display`. Confirm the window sits **blank** by default.
4. Before starting AirPlay, open a second harmless dummy window on the Mac desktop (for example, Notes or Terminal with non-sensitive text) so you can confirm during the privacy check that **other Mac windows never appear on the TV**.

---

## 3. Test 1 — Receiver A Window-Only Sharing

### Steps
1. On the Mac `/display` window, activate the **Test Card** labeled **"A"** with the live updating clock.
2. Open macOS **Control Center** (top-right menu bar) -> **Screen Mirroring**.
3. Select **Receiver A** (by its distinct name).
4. Choose **share ONLY the presentation window** (do **not** choose full-screen desktop mirroring).
   - If window-only sharing is unavailable on this macOS version/receiver, stop Test 1 and complete [Section 6: Extended Display Fallback Check](#6-extended-display-fallback-check).
5. Look at Receiver A and record every detail below:
   - Did Apple TV show a one-time AirPlay passcode or on-screen confirmation prompt?
   - How many seconds did setup take from clicking Control Center to seeing "A" on Receiver A?
   - Does the clock on Test Card "A" update smoothly every second?
   - Where does Mac system audio route (TV vs Mac)? Confirm that phone spoken replies stay on the phone.
   - **Privacy Check:** Confirm Receiver B is completely unaffected, and confirm that the Mac desktop, menu bar, notifications, and your dummy Mac window are **not** visible on Receiver A.

### Test 1 Log

| Check | Result | Pass / Fail | Notes |
|---|---|---|---|
| Distinct Receiver A name shown in Control Center | | | |
| Window-only sharing option available & selected | | | |
| AirPlay passcode or prompt required? | | | Record type (none / first-time PIN / every time) |
| Setup time (Control Center click -> "A" visible) | s | | |
| Live clock ticking smoothly on Receiver A | | | |
| Audio destination (Mac vs TV) | | | Confirm phone TTS still plays on phone |
| Privacy: Receiver B untouched | | | |
| Privacy: Mac desktop, notifications & other windows hidden | | | |

---

## 4. Test 2 — Blank, Stop AirPlay, Switch to Receiver B ("B"), and Switch Back

### Steps
1. **Before** disconnecting AirPlay, click **Blank / End Session** on `/display` and confirm Receiver A goes blank.
2. Open macOS **Control Center -> Screen Mirroring** and **stop AirPlay** to Receiver A.
3. Observe Receiver A for 10 seconds: does a **frozen frame** remain, or does it return to the Apple TV home screen / prior app?
4. Start active video or music playback on **Receiver B** (e.g., an Apple TV app or screensaver) so you can observe what happens to existing playback.
5. On `/display`, select the **Test Card** labeled **"B"** with the live updating clock.
6. In **Control Center -> Screen Mirroring**, select **Receiver B** and share **ONLY** the presentation window.
7. Record setup time, prompts, audio destination, whether Receiver B's existing playback was interrupted (and whether it resumes afterward), and privacy checks (Receiver A and Mac desktop remain hidden).
8. Repeat the safe handoff back to Receiver A: **Blank `/display` -> Stop AirPlay on Receiver B -> Select Receiver A (window-only) -> Show Test Card "A"**.

### Test 2 Log

| Transition | Setup Time (s) | Passcode / Prompt | Audio Destination | Frozen Frame Left Behind? | Impact on Existing TV Playback | Privacy Check (Other TV & Desktop Hidden) | Pass / Fail |
|---|---:|---|---|---|---|---|---|
| Receiver A: Blank -> Stop AirPlay | | N/A | | Yes / No | | | |
| Switch to Receiver B ("B") | | | | N/A | | | |
| Receiver B: Blank -> Stop AirPlay | | N/A | | Yes / No | | | |
| Switch back to Receiver A ("A") | | | | N/A | | | |

**Key Observations:**
- Does stopping AirPlay while a card is still visible leave a frozen frame on either TV? *(Record Yes/No — reinforces why the household always blanks before stopping AirPlay.)*
- Does interrupting active TV playback require manual resume on the Apple TV remote?

---

## 5. Test 3 — Recovery After Mac Lock, TV Sleep, and Mac Restart

Run each disruption while Test Card "A" (or a live presentation session) is active on Receiver A. Record the **exact** steps needed to recover.

### Scenarios
- **3a. Mac Lock:** Lock the Mac (`Control + Command + Q`), wait 2 minutes, then unlock the Mac. Check whether AirPlay stayed connected, dropped, or froze the TV, and whether `/display` stayed blank or needed re-selection.
- **3b. Apple TV Sleep:** Put Receiver A to sleep via its remote, wait 1 minute, then wake Receiver A. Notice whether the Mac browser still thinks the window is open even though AirPlay disconnected.
- **3c. Mac Restart:** Restart the Mac (`Apple menu -> Restart`). Sign back into the macOS user account. Record the recovery of **(1) macOS login & Jarvis service**, **(2) browser presentation window** (confirm it opens **blank** with no stale card!), and **(3) AirPlay re-selection** separately.

### Test 3 Log

| Scenario | Observed TV State During/After Event | Observed Mac `/display` State | Exact Steps to Reopen / Reselect | Recovery Time (s) | Stale Card Reappeared? (Must be No) | Pass / Fail |
|---|---|---|---|---:|---|---|
| 3a. Mac Screen Lock (2 min) | | | | | | |
| 3b. Receiver A Sleep & Wake | | | | | | |
| 3c. Full Mac Restart -> Login | | | Login / Service:<br>Browser:<br>AirPlay: | | | |

---

## 6. Extended Display Fallback Check (Only If Window-Only Sharing Is Unavailable)

Complete this section **only** if macOS Control Center does not offer window-only sharing for your Apple TV receivers.

### Isolation Checklist
1. In **Control Center -> Screen Mirroring**, select Receiver A -> **Use As Separate Display** (never "Mirror Built-in Display").
2. Configure the extended display for strict privacy:
   - Set its wallpaper to solid black.
   - Disable desktop icons/widgets on that display and verify macOS **Focus / Do Not Disturb** suppresses notification banners while presenting.
   - Place **only** the `/display` browser window fullscreen on the extended display.
3. Verify on the TV that opening Messages, Terminal, or a notification on the Mac's primary display **never** leaks onto the TV.

### Extended Display Fallback Log

| Check | Result | Pass / Fail | Notes |
|---|---|---|---|
| "Use As Separate Display" available | | | |
| Wallpaper black & desktop icons/widgets hidden | | | |
| Notifications suppressed from TV display | | | |
| Opening new Mac apps never opens on TV display | | | |
| Switching to Receiver B maintains isolation | | | |

> **HARD STOP RULE (R5):**
> If neither window-only sharing nor a strictly isolated extended display guarantees that unrelated Mac windows, desktop content, and notifications stay off the TV, **KEEP THE FAMILY DISPLAY VIEW DISABLED**. Do not enable presentation sessions. Continue using Jarvis on phones only and move to the tvOS fallback below.

---

## 7. Exit Decision Gate & U3 Usability Trial Rubric

### U1 Exit Gate
All items below must be **PASS** to approve AirPlay for U3 and the household pilot:

- [ ] Both Receiver A and Receiver B have distinct names and a documented, repeatable manual AirPlay path.
- [ ] Window-only sharing (or verified strictly isolated extended display) hides all unrelated Mac desktop content and notifications on both TVs.
- [ ] Switching Receiver A -> blank -> stop AirPlay -> Receiver B -> back to Receiver A works reliably and frozen-frame behavior is documented.
- [ ] Recovery steps after Mac lock, TV sleep, and Mac restart are recorded and verified, with **no stale presentation reappearing** after restart.

### U3 Independent Household Member Usability Trial Rubric

Run this check once U3 is implemented. **Starting state:** Presentation session expired/blank, neither TV selected in AirPlay. A **second household member** completes every task using **only** on-screen instructions and the quick steps in [docs/runbook.md](runbook.md), with **zero verbal coaching from the developer**.

| Step | Task | Completed Independently? (Y/N) | Time (s) | Friction / Failed Step (if any) |
|---|---|---|---:|---|
| 1 | Open/locate Mac `/display` window and connect chosen TV via Control Center (window-only) | | | |
| 2 | Show and visually confirm Test Card on the chosen TV | | | |
| 3 | Enable presentation session on `/display` and confirm phone shows `Mac window ready` | | | |
| 4 | From phone, add an item and show groceries on the TV | | | |
| 5 | Check off the item from a phone and confirm live update on the TV | | | |
| 6 | Dismiss card from phone, end session on Mac, and stop AirPlay | | | |
| 7 | Switch manually to the second Apple TV, confirm Test Card, and show groceries there | | | |

**Tester Name:** _______________________  **Date:** _____________  **Overall Result:** `[ ] PASS` / `[ ] FAIL`

### Fallback Decision Rule
If daily manual AirPlay receiver selection prevents independent use by a second household member at U3 (any step requires developer rescue) **or** fails the privacy/isolation gate:
1. Keep the phone controller workflow active (groceries, voice, reminders continue working with the display unavailable).
2. Pause expanding AirPlay to additional rooms.
3. Evaluate an **independently paired foreground tvOS app** on each Apple TV, requiring a live client acknowledgement before treating either receiver as directly addressable.
