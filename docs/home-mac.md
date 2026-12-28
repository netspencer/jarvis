# A home Mac with Rex

Run one copy of the Jarvis binary in several roles. The macOS [launchd](https://developer.apple.com/library/archive/documentation/MacOSX/Conceptual/BPSystemStartup/Chapters/CreatingLaunchdJobs.html) jobs isolate a blocked device request from the browser, scheduler and integrations. They start at account login and restart on exit with throttling. The optional observer restarts on crashes but stays down after a failed login to avoid repeated Keychain prompts. A signed-in account and an awake Mac are required. FileVault restart, sleep and logout can interrupt service. No VM is needed.

## Install on the chosen Mac

1. Build with `./blood/build.sh` on a compatible Apple Silicon Mac. The resulting `blood/bin/jarvis` includes both browser clients and database migrations and depends only on macOS system libraries. The build links local OpenSSL, liblzma and zstd archives. Review third-party licenses and signing before distributing a binary. A local build is not a notarized release.
2. Inspect safely with `./blood/home-mac.sh stage "$PWD/.local/staged-home"` using a new directory. Stage creates a fresh database and validates property lists without registering jobs. The default installation uses a **new** database in `~/Library/Application Support/Jarvis`. To migrate, use the [offline backup and restore procedure](blood-port.md) before first launch. Keep private models, credentials and client configuration on that Mac. Set an absolute `JARVIS_ECOVACS_DIR` before installation for a configured observer. Re-enroll on that Mac if necessary. Avoid operating multiple observers.
3. Run `./blood/home-mac.sh install` as that account. It refuses conflicting preview or existing jobs. It installs the executable under Application Support and per-user launch agents for serve, display, scheduler, agent and optionally watch. The installer does not copy secrets or configure optional cloud providers. To stop and remove these jobs use `./blood/home-mac.sh uninstall`. It preserves the data and executable. Uninstall before replacing an installation.
4. For administrative commands on that Mac, use the installed binary with `JARVIS_DB="$HOME/Library/Application Support/Jarvis/house.sqlite"` exported. Issue a controller pairing code or a [scoped local agent grant](house-protocol.md) in a private terminal. Treat Rex session history as shared with anyone using that account. Redirect secrets to protected files instead of printing them in a shared session.

## Connect from the operator's Mac

Set up the home Mac in Rex. On a reachable LAN, a saved SSH host works, for example `rex hosts add home-mac ssh://user@studio.local`. For off-LAN use, Rex's built-in Tailscale option still uses a tailnet. Rex doesn't make a private LAN address routable on its own. See [Mac settings](https://www.superlogical.com/rex/docs/reference/mac-settings) and [Rex CLI](https://www.superlogical.com/rex/docs/reference/cli).

Run `./blood/rex.sh home-mac` with the exact configured label. Keep the process open. It uses foreground Rex forwarding with explicit loopback binds. Ctrl-C stops the forwards while the home jobs continue. Use `web` or `agent` as the second argument to limit the forwarded ports.

| Local address | Remote loopback | Access |
| --- | --- | --- |
| http://localhost:18797/ | 127.0.0.1:8797 | Controller, separately paired |
| http://127.0.0.1:18799/mcp | 127.0.0.1:8799 | Local agent grant, HTTP tools on the same port |

Keep the hostname spelling shown. The listener accepts only its own host or an explicitly configured `JARVIS_REX_PORT` and checks browser origins. The preview does not opt in. The display and public connector have no Rex alias. Only run local clients on trusted machines. Test a disposable local tunnel on a running Rex server with `./blood/check-rex.sh`.

## Native Mac client

Build on the client Mac with `./blood/build.sh`. The native Blood window uses the local agent protocol over loopback. It never needs the home database, a Keychain session for the robot or an OAuth secret. The optional `blood/bin/Jarvis.app` is an ad hoc signed Finder bundle around the same binary. Its default connection is the forwarded agent at 127.0.0.1:18799. Store a named grant from the home Mac in a private file at `~/Library/Application Support/Jarvis/desktop.token` on the client with mode 0600. Use a trusted transfer channel. Start the Rex forward before opening the app.

For the local machine, `bin/jarvis desktop` defaults to 127.0.0.1:8799. To supply your own private file or select a forwarded port, use the following from the blood directory.

```sh
JARVIS_AGENT_FILE="$PWD/../.local/reader.token" JARVIS_DESKTOP_PORT=18799 bin/jarvis desktop
```

Use Refresh or Command-R to fetch a new snapshot. The app shows vacuum and station status, room names, groceries and reminders. Editing a list needs an edit grant. Cleaning a room needs control, verified status and room selection followed by confirmation. The server rechecks the current map and robot before dispatch. The native window is a first client with manual refresh and synchronous requests. Use the web controller for live 3D tracking, replay and voice.

## Shared access

Use the per-account Rex server on macOS. [Shared Server](https://www.superlogical.com/rex/docs/linux/shared-server) and [Login Server](https://www.superlogical.com/rex/docs/linux/login-server) are documented for Linux and FreeBSD. If you add a gateway, use the former only for operators who intentionally share the same OS privileges and history. The latter maps callers to separate accounts. Neither replaces Jarvis pairing, OAuth or per-agent grants. Do not give a household integration a shell to reach its tools. Keep the database and device credentials off a shared gateway.
