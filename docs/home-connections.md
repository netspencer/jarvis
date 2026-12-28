# Private home connections

Open **Home connections** in the [paired controller](http://127.0.0.1:8797/#connections) on the home Mac. Each link belongs to the browser that requested it. Running a second browser or pairing a shared screen does not grant access to these feeds.

## Agenda

1. Check that the calendars you want are visible and up to date in Calendar on the home Mac. [Google's setup guide](https://support.google.com/calendar/answer/99358) covers accounts and additional shared calendars. Google stays in charge of sync.
2. Open **Jarvis Calendar** in `blood/bin` after the normal build. To rebuild just the app, run `./apple/calendar.sh` with Xcode and Blood 0.0.25 installed. The new bundle identifier requires fresh calendar permission. The script signs locally by default. A stable signing identity can be supplied in `JARVIS_SIGN_IDENTITY`. Rebuilding an ad hoc app may require granting access again.
3. Click **Choose calendars**. EventKit requires [Full Access](https://developer.apple.com/documentation/eventkit/ekeventstore/requestfullaccesstoevents(completion:)) to read events. The app lists calendar names on the Mac. Select just the calendars you intend to share. Jarvis never saves or edits an event.
4. In the controller click **Connect calendars**, copy the five-minute code and paste it into the Mac app. Click **Share selection with paired browser**. Keep the app running.

The app queries the selected calendars every two minutes, covering two local calendar days from midnight in the Mac's time zone. It sends up to 100 events, including all-day events and recurring occurrences. It uses EventKit calendar and item identifiers and the original occurrence date. These identifiers can change if an account is re-added. The timestamp means Jarvis received an update from the Mac. An offline Mac can still have outdated calendar records.

For Skylight, check the calendars already syncing before changing settings. See [Google two-way sync](https://skylight.zendesk.com/hc/en-us/articles/19197773155995-Skylight-Calendar-Two-Way-Sync-with-Google-Calendar). Test a temporary Google event on the wall and an event created on the wall with the synced calendar explicitly selected. Verify both in Google and Jarvis. Jarvis reads the shared calendar once. It does not import wall-only events, chores or lists.

## Apple Home

[HomeKit on the Mac requires Mac Catalyst](https://developer.apple.com/forums/thread/822517). Open `apple/JarvisHome.xcodeproj` in Xcode, select the JarvisHome target, choose a signing team with HomeKit capability and set a unique bundle identifier. Run on **My Mac (Mac Catalyst)**. Keep team identifiers and provisioning settings local.

Use **Choose a home** to grant access and select one existing home. Pair **Connect Apple Home** with **Jarvis Home** as above. Keep the existing home hub and accessory pairings in place. This adapter only inspects lock mechanisms and doorbells. It uses the current bolt reading and never infers door position. The app listens for supported doorbell input notifications during its session. A missed notification or a sleeping Mac can leave a gap. It has no camera, microphone or unlock operations.

Compare the reported bolt position with the Home app. Press the bell and check the time of the last ring. Disconnect the companion and verify readings disappear. After sleep, check both readings and events again. The app refreshes about every 15 seconds. Use Apple Home for time-sensitive alerts.

## Other devices

- **Nanit** opens [the vendor viewer](https://my.nanit.com/) in a separate tab on request. [Access depends on account and plan](https://support.nanit.com/en_us/access-your-nanit-camera-stream-via-web-app-SJUJXhCKxg). No session, media or nursery telemetry enters Jarvis.
- **Mitsubishi** has setup guidance only. Identify the controller and wireless interface by model before choosing a [compatible app](https://www.mitsubishicomfort.com/products/c-series/comfort-app). No HVAC requests are sent.

## Boundaries and failure modes

The [Blood Apple package](../blood/apple) declares framework selectors with `@objc`, creates native completion handlers with `@objc_block` and registers delegate callbacks with `@c_fn`. AppKit hosts Calendar and UIKit hosts Home on Apple Silicon. The [Catalyst build](../apple/home.sh) stages the UIKit entry point separately so macOS tests never link UIKit. Xcode bundles and signs the app. The application code is Blood throughout, with no Swift, Objective-C or C wrapper source. The rest of Jarvis still uses its existing native libraries and browser host.

The separate bundles keep Apple's permission prompts and app identities away from the headless service. Each app uses Blood HTTP to publish to the Mac's loopback controller on port 8797. Publisher keys live in memory and redirects are disabled. Use a code only with the matching app on your own Mac. A person with a valid code can publish false readings for that feed.

**Stop sharing** in the app or **Disconnect** in the browser revokes the link. On force quit, restart or permission loss, disconnect any remaining link before pairing again. Links expire after 24 hours without a successful update. Signing out revokes both links. Household backups include link digests and timestamps. Restore invalidates them. Observation payloads live in a bounded in-process cache. They expire from view after 45 seconds for Home and ten minutes for Calendar, or earlier on eviction or server restart. The dashboard removes stale readings on its next poll. The shared display, snapshot and agent API have no private feed route.

## Verification without account access

Build the controller with `./blood/build.sh`. Check AppKit button dispatch with a synthetic selection and build Catalyst without granting entitlements.

```sh
"blood/bin/Jarvis Calendar.app/Contents/MacOS/Calendar" smoke
xcodebuild -project apple/JarvisHome.xcodeproj -scheme JarvisHome \
  -destination 'platform=macOS,variant=Mac Catalyst,arch=arm64' CODE_SIGNING_ALLOWED=NO \
  -derivedDataPath .local/BloodHome build
test -x ".local/BloodHome/Build/Products/Debug-maccatalyst/Jarvis Home.app/Contents/MacOS/Jarvis Home"
npm --prefix web run test:e2e
```

The publisher fixture uses the temporary household on port 19891. No Apple account, home, or real calendar is involved.
