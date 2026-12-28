# /// script
# requires-python = ">=3.14,<3.15"
# dependencies = ["deebot-client @ https://github.com/DeebotUniverse/client.py/archive/35173e72d9582263c418e878b1796e8225b5d4c5.tar.gz", "keyring==25.6.0; sys_platform == 'darwin'"]
# ///
"""Run with uv run ops/scripts/ecovacs-discover.py. Use --status for read-only T90S checks."""

import argparse
import asyncio
import hashlib
import json
import os
import xml.etree.ElementTree as ET
import logging
import tempfile
import time
import re
import secrets
import struct
import subprocess
import sys
from types import SimpleNamespace
import warnings
from getpass import GetPassWarning, getpass
from pathlib import Path

import aiohttp
from deebot_client.api_client import ApiClient
from deebot_client.authentication import Authenticator, create_rest_config
from deebot_client.commands.json.battery import GetBattery
from deebot_client.commands.json.charge_state import GetChargeState
from deebot_client.commands.json.work_state import GetWorkState
from deebot_client.commands.json.map import GetCachedMapInfo, GetMapInfoV2, GetMapSetV2
from deebot_client.events import AvailabilityEvent, BatteryEvent, StateEvent, RoomsEvent
from deebot_client.events.map import CachedMapInfoEvent, MapInfoEvent
from deebot_client.rs.map import MapData, PositionType, RotationAngle
from deebot_client.events.map import PositionsEvent, MapTraceEvent
from deebot_client.commands.json.pos import GetPos
from deebot_client.commands.json.map import GetMapTrace
from deebot_client.rs.util import decompress_base64_data
from deebot_client.commands.json.clean import CleanAreaV2
from deebot_client.models import CleanMode, AccountCredentials
from deebot_client.events.station import StationEvent
from deebot_client.exceptions import (
    AuthenticationError, DeviceVerificationRequiredError,
    InvalidAuthenticationError, InvalidVerificationCodeError,
)
from deebot_client.util import md5


def mac_prompt(label, *, hidden=False):
    # Prompt locally. Neither the parent process nor logs receive the answer.
    script = ('display dialog "' + label + '" with title "Jarvis • Ecovacs US" '
              'default answer ""' + (' with hidden answer' if hidden else '')
              + '\nreturn text returned of result')
    result = subprocess.run(["/usr/bin/osascript", "-e", script],
                            capture_output=True, text=True, check=False)
    if result.returncode:
        raise SystemExit("Mac prompt cancelled or unavailable.")
    return result.stdout.removesuffix("\n")


def client_id():
    # Reuse a random client identifier for Ecovacs device verification.
    path = Path.home() / ".config/jarvis/ecovacs-client-id"
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    if not path.exists():
        with path.open("x") as file:
            file.write(secrets.token_hex(16))
    return path.read_text().strip()


def explain_error(stage, exc):
    # Upstream exceptions can include the full URL, client ID and account data.
    prefix = f"Discovery failed during {stage} ({type(exc).__name__})"
    if isinstance(exc, InvalidVerificationCodeError):
        return prefix + ". The email code was rejected or expired."
    if isinstance(exc, InvalidAuthenticationError):
        return prefix + ". Check your account country and sign-in."
    if isinstance(exc, AuthenticationError):
        match = re.match(r"failure code ([0-9]{1,8}) ", str(exc))
        if match:
            prefix += f", Ecovacs error {match[1]}"
        message = str(exc).lower()
        if "limit" in message or "too frequent" in message or "too many" in message:
            return prefix + ". Rate limited. Wait before requesting another code."
        if "latest version" in message:
            return prefix + ". Ecovacs requested a newer client."
    if isinstance(exc, aiohttp.ClientResponseError):
        prefix += f", HTTP {exc.status}"
    return prefix + "."


T90S = "sxbjy2"


class Readings:
    """Collect only typed observations, without registering another model's capabilities."""

    def __init__(self):
        self.battery = None
        self.robot = None
        self.station = None
        self.offline = False
        self.last_state = None

    def get_last_event(self, event_type):
        return self.last_state if event_type is StateEvent else None

    def notify(self, event):
        if isinstance(event, BatteryEvent) and type(event.value) is int and 0 <= event.value <= 100:
            self.battery = event.value
        elif isinstance(event, StateEvent):
            self.last_state = event
            self.robot = event.state.name.lower()
        elif isinstance(event, StationEvent):
            self.station = event.state.name.lower()
        elif isinstance(event, AvailabilityEvent) and not event.available:
            self.offline = True


async def read_status(auth, devices, *, quiet=False):
    matches = [device for device in devices if device.get("class") == T90S]
    if len(matches) != 1:
        print(f"Expected one {T90S} vacuum, found {len(matches)}. Skipping status.")
        return
    readings = Readings()
    for query in (GetBattery(), GetChargeState(), GetWorkState()):
        result = await query.execute(auth, matches[0], readings)
        if readings.offline:
            print("Vacuum reported offline.")
            break
        if not result.device_reached and not quiet:
            print(f"{query.NAME} returned no usable reading.")
    battery = f"{readings.battery}%" if readings.battery is not None else "unknown"
    if not quiet:
        print(f"Battery {battery} | Robot {readings.robot or 'unknown'} | Station {readings.station or 'unknown'}")
    return {
        "state": "unavailable" if readings.offline else readings.robot or "unknown",
        "battery": None if readings.offline else readings.battery,
        "station": None if readings.offline else readings.station,
    }


def publish(path, status):
    # Restrict output to observations. Never serialize an account or device object.
    snapshot = {key: status[key] for key in ("battery", "state", "station")}
    if "tracking" in status:
        snapshot["tracking"] = status["tracking"]
    snapshot["observed_at"] = int(time.time())
    write_private(path, snapshot)


def write_private(path, snapshot):
    with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as file:
        temp = Path(file.name)
        json.dump(snapshot, file)
    try:
        temp.replace(path)
    finally:
        temp.unlink(missing_ok=True)


def save_route(path, tracking):
    if len(tracking.points) < 2:
        return
    history = path.with_name("ecovacs-history.json")
    routes = json.loads(history.read_text()) if history.exists() else []
    if routes and routes[0]["revision"] == tracking.revision:
        previous = routes[0]["points"]
        if previous == tracking.points:
            return
        # A mid-job dock for mop washing can split one continuous trace.
        if len(previous) >= 20 and tracking.points[:len(previous)] == previous:
            routes.pop(0)
    route = {"revision": tracking.revision, "saved_at": int(time.time()), "points": tracking.points}
    write_private(history, [route, *routes[:9]])


class Tracking:
    def __init__(self, angle, revision):
        self.angle = angle
        self.revision = revision
        self.points = []
        self.positions = {}
        self.active = False

    def xy(self, x, y, units):
        if self.angle == RotationAngle.DEG_90:
            x, y = y, -x
        elif self.angle == RotationAngle.DEG_180:
            x, y = -x, -y
        elif self.angle == RotationAngle.DEG_270:
            x, y = -y, x
        return [x / units, -y / units]

    def notify(self, event):
        if isinstance(event, PositionsEvent):
            for pos in event.positions:
                key = "robot" if pos.type == PositionType.DEEBOT else "dock"
                self.positions[key] = self.xy(pos.x, pos.y, 50)
        elif isinstance(event, MapTraceEvent):
            if event.start == 0:
                self.points.clear()
            if event.start != len(self.points) or event.total > 20000:
                return
            data = decompress_base64_data(event.data)
            for x, y, flags in struct.iter_unpack("<hhB", data):
                self.points.append([*self.xy(x, y, 5), not bool(flags & 128)])

    async def update(self, auth, device, state):
        self.positions = {}
        active = state in ("cleaning", "paused", "returning")
        if active and not self.active:
            self.points.clear()
        finished = self.active and state in ("idle", "docked")
        if active or finished:
            self.active = active
        await GetPos().execute(auth, device, self)
        if active or finished or not self.points:
            await GetMapTrace(len(self.points)).execute(auth, device, self)
        return {"revision": self.revision, **self.positions, "points": self.points}


async def watch_status(auth, devices, path, tracking=None, control=None):
    print("Reading vacuum status. Press Ctrl-C to stop.", flush=True)
    while True:
        try:
            async with asyncio.timeout(25):
                status = await read_status(auth, devices, quiet=True)
        except TimeoutError:
            print("Status timed out. Waiting for the next refresh.", flush=True)
        else:
            if status is None:
                raise SystemExit("Cannot select one T90S OMNI.")
            if tracking:
                was_active = tracking.active
                try:
                    async with asyncio.timeout(15):
                        status["tracking"] = await tracking.update(auth, devices[0], status["state"])
                except Exception as exc:
                    print("Position update failed", type(exc).__name__, flush=True)
                if was_active and not tracking.active:
                    try:
                        save_route(path, tracking)
                    except (OSError, ValueError, KeyError):
                        print("Could not save route history.", flush=True)
            publish(path, status)
        if control is None:
            await asyncio.sleep(30)
            continue
        delay = 2 if tracking.active else 5 if time.monotonic() < control.pending_until else 30
        try:
            await asyncio.wait_for(control.refresh.wait(), delay)
            control.refresh.clear()
        except TimeoutError:
            pass


class FloorPlan:
    # Explicitly select the read operations instead of following another model's profile.
    capabilities = SimpleNamespace(map=None)

    def __init__(self):
        self.maps = []
        self.info = None
        self.rooms = []

    def notify(self, event):
        if isinstance(event, CachedMapInfoEvent):
            self.maps = [m for m in event.maps if m.using]
        elif isinstance(event, MapInfoEvent) and event.map_id == self.maps[0].id:
            self.info = event.info
        elif isinstance(event, RoomsEvent) and event.map_id == self.maps[0].id:
            self.rooms = event.rooms


def room_layout(plan, svg):
    # Room layer entries start with the real area ID. SVG color indices repeat.
    layers = json.loads(decompress_base64_data(plan.info))
    layer, = [row for row in layers if row and row[0] == "2"]
    entries = [entry for entry in layer[1:] if entry]
    ids = [int(entry.split(";", 1)[0]) for entry in entries]
    names = {room.id: (room.name or "").strip() for room in plan.rooms}
    root = ET.fromstring(svg)
    paths = list(root[0])
    if (not ids or len(set(ids)) != len(ids) or len(ids) != len(plan.rooms)
            or set(ids) != set(names) or len(paths) != len(ids)):
        raise ValueError("Room identities do not match geometry")
    rooms = [{"id": key, "name": names[key] or f"Room {key}", "path": path.attrib["d"]}
             for key, path in zip(ids, paths, strict=True)]
    revision = hashlib.sha256(json.dumps([plan.maps[0].id, rooms]).encode()).hexdigest()
    return {"revision": revision, "rooms": rooms, "viewBox": root.attrib["viewBox"]}


async def fetch_map(auth, device):
    plan = FloorPlan()
    await GetCachedMapInfo().execute(auth, device, plan)
    if len(plan.maps) != 1:
        print("No unique active map available.", flush=True)
        return
    active = plan.maps[0]
    await GetMapInfoV2(active.id).execute(auth, device, plan)
    await GetMapSetV2(active.id).execute(auth, device, plan)
    if plan.info:
        data = MapData()
        data.map_info.set(plan.info)
        svg = data.generate_svg([], [], active.angle)
        if svg:
            return plan, svg
    return None


async def read_map(auth, device, target):
    result = await fetch_map(auth, device)
    if not result:
        print("Map outline unavailable.", flush=True)
        return
    plan, svg = result
    with tempfile.NamedTemporaryFile(mode="w", dir=target.parent, delete=False) as file:
        file.write(svg)
    Path(file.name).replace(target)
    print("Room count", len(plan.rooms), "Unnamed IDs", [r.id for r in plan.rooms if not (r.name or "").strip()], flush=True)
    try:
        return room_layout(plan, svg), plan.maps[0].angle
    except (KeyError, ValueError, TypeError):
        print("Could not match area IDs. Room controls disabled.", flush=True)
        layers = json.loads(decompress_base64_data(plan.info))
        print("Area keys", [entry.split(";")[0][:20] for row in layers if row[0]=="2" for entry in row[1:] if entry], flush=True)
        print("Room IDs", [r.id for r in plan.rooms], flush=True)
        return None


class RoomControl:
    def __init__(self, auth, device, layout):
        self.auth, self.device, self.layout = auth, device, layout
        self.pending_until = 0
        self.refresh = asyncio.Event()
        self.busy = False

    async def clean(self, request):
        room_id = request.get("room_id")
        if self.busy or time.monotonic() < self.pending_until:
            return "busy"
        if (type(room_id) is not int or room_id < 0 or
                request.get("revision") != self.layout["revision"] or
                room_id not in {room["id"] for room in self.layout["rooms"]}):
            return "stale"
        self.busy = True
        try:
            fresh = await fetch_map(self.auth, self.device)
            if not fresh:
                return "stale"
            self.layout = room_layout(*fresh)
            if self.layout["revision"] != request["revision"]:
                return "stale"
            state = await read_status(self.auth, [self.device], quiet=True)
            if not state or state["state"] not in ("docked", "idle") or state.get("station") == "washing_mop":
                return "busy"
            self.pending_until = time.monotonic() + 60
            command = CleanAreaV2(CleanMode.FREE_CLEAN, [room_id], cleanings=1)
            # Never fall back to automatic/whole-house cleaning or retry a lost reply.
            result = await command.execute(self.auth, self.device, Readings())
            return "accepted" if result.device_reached else "uncertain"
        finally:
            self.busy = False
            if self.pending_until > time.monotonic():
                self.refresh.set()

    async def handle(self, reader, writer):
        try:
            async with asyncio.timeout(35):
                request = json.loads(await reader.readline())
                if request == {"op": "rooms"}:
                    response = self.layout
                elif request.get("op") == "clean":
                    response = {"result": await self.clean(request)}
                else:
                    response = {"result": "invalid"}
                writer.write(json.dumps(response).encode() + b"\n")
                await writer.drain()
        except Exception as exc:
            print("Room request failed", type(exc).__name__, flush=True)
        finally:
            writer.close()


async def serve_rooms(auth, device, layout, path, angle):
    folder = path.parent
    if folder.stat().st_uid != os.getuid() or folder.stat().st_mode & 0o077:
        raise SystemExit("Room control needs a private Jarvis configuration directory.")
    socket_path = folder / "ecovacs-rooms.sock"
    control = RoomControl(auth, device, layout)
    server = await asyncio.start_unix_server(control.handle, path=socket_path, limit=2048)
    socket_path.chmod(0o600)
    print("Room bridge ready.", flush=True)
    async with server:
        await watch_status(auth, [device], path, Tracking(angle, layout["revision"]), control)


async def compare_profiles(client):
    # This is a catalog similarity hint only. Never alias hardware based on it.
    try:
        catalog = await client.get_product_iot_map()
        family = catalog.get(T90S, {}).get("UILogicId")
        if not family:
            print("No UI family listed for this class.")
            return
        related = sorted(
            key for key, product in catalog.items()
            if isinstance(product, dict) and product.get("UILogicId") == family
            and key != T90S and re.fullmatch("[a-z0-9]{6}", key)
        )
        print("Related UI classes", ", ".join(related[:20]) or "none")
    except Exception as exc:
        print(explain_error("catalog lookup", exc))


KEYCHAIN_SERVICE = "Jarvis Ecovacs"


class SessionAuth(Authenticator):
    async def _login(self):
        # The pinned library normally falls back to password login. This instance
        # only has a renewable account token, so never submit empty credentials.
        if not self.account_credentials:
            raise AuthenticationError("Missing saved account")
        return await self._auth_client.login_with_account(self.account_credentials)


async def login(config, country, mac, vault=None, saved_only=False):
    if vault is not None:
        saved = vault.get_password(KEYCHAIN_SERVICE, country)
        if saved:
            account = AccountCredentials(**json.loads(saved))
            auth = SessionAuth(config, "", "", account_credentials=account)
            try:
                await auth.authenticate()
                print("Connected using macOS Keychain.", flush=True)
                return auth
            except AuthenticationError:
                if saved_only:
                    raise
                print("Saved session expired. Sign in to renew it.", flush=True)
        if saved_only:
            raise SystemExit("No saved Ecovacs session.")
    email = (mac_prompt("Ecovacs account email") if mac else input("Ecovacs email: ")).strip()
    password = mac_prompt("Ecovacs password", hidden=True) if mac else getpass("Ecovacs password: ")
    auth = Authenticator(config, email, md5(password), use_login2=True, password=password)
    try:
        await auth.authenticate()
    except DeviceVerificationRequiredError:
        if not mac and input("Request an Ecovacs verification email? [y/N] ").lower() != "y":
            raise SystemExit("Verification cancelled.")
        try:
            await auth.request_device_verification_code()
        except Exception as exc:
            raise SystemExit(explain_error("email request", exc)) from None
        await auth.verify_device(mac_prompt("Ecovacs email code", hidden=True) if mac else getpass("Email code: "))
    if vault is not None:
        account = auth.account_credentials
        if not account:
            raise SystemExit("No renewable session returned.")
        vault.set_password(KEYCHAIN_SERVICE, country, json.dumps({
            "user_id": account.user_id, "access_token": account.access_token,
        }))
        print("Saved Ecovacs session in macOS Keychain.", flush=True)
    return auth


async def discover(status=False, watch=None, mac=False, floor_plan=False, rooms=False, vault=None, saved_only=False):
    country = "US" if mac else input("Account country code (e.g. US): ").strip().upper()
    if not re.fullmatch("[A-Z]{2}", country):
        raise SystemExit("Enter a two-letter country code.")
    async with aiohttp.ClientSession(timeout=aiohttp.ClientTimeout(total=30)) as session:
        config = create_rest_config(session=session, device_id=client_id(), alpha_2_country=country)
        stage = "login"
        try:
            auth = await login(config, country, mac, vault, saved_only)
            stage = "device listing"
            client = ApiClient(auth)
            devices = await client.get_devices()
        except Exception as exc:
            raise SystemExit(explain_error(stage, exc)) from None
        rows = [(d.api, "recognized") for d in devices.mqtt]
        rows.extend((d, "legacy") for d in devices.xmpp)
        rows.extend((d, "unrecognized") for d in devices.not_supported)
        if not rows:
            print("No devices returned for this account.")
        for device, support in rows:
            model = device.get("class", "")
            if not re.fullmatch(r"[a-zA-Z0-9_-]{1,32}", model):
                model = "unknown"
            print(f"Device class {model} ({support})")
        layout = None
        if floor_plan or rooms:
            matches = [d for d, _ in rows if d.get("class") == T90S]
            if len(matches) == 1:
                try:
                    async with asyncio.timeout(40):
                        layout = await read_map(auth, matches[0], Path.home() / ".config/jarvis/ecovacs-map.svg")
                except Exception as exc:
                    print(explain_error("map read", exc), flush=True)
        if watch and rooms and layout:
            await serve_rooms(auth, matches[0], layout[0], watch, layout[1])
        elif watch:
            await watch_status(auth, [device for device, _ in rows], watch)
        elif status:
            await read_status(auth, [device for device, _ in rows])
            await compare_profiles(client)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--watch", action="store_true", help="Publish read-only status for Jarvis until stopped")
    mode.add_argument("--status", action="store_true",
                        help="Read battery, charge and work state for one sxbjy2 vacuum")
    parser.add_argument("--mac", action="store_true", help="Use local macOS dialogs for a US login and request a verification code if needed")
    parser.add_argument("--map", action="store_true", help="Read the active map and render a private local SVG")
    parser.add_argument("--rooms", action="store_true", help="Enable local room selection and one-pass cleaning with --watch")
    keychain = parser.add_mutually_exclusive_group()
    keychain.add_argument("--remember", action="store_true", help="Save and reuse a renewable session in macOS Keychain")
    keychain.add_argument("--saved-only", action="store_true", help="Use Keychain without a login prompt")
    keychain.add_argument("--forget", action="store_true", help="Delete the saved US session from Keychain")
    args = parser.parse_args()
    vault = None
    if args.remember or args.saved_only or args.forget:
        if sys.platform != "darwin" or not args.mac:
            parser.error("Use --mac on macOS for Keychain support")
        from keyring.backends.macOS import Keyring
        vault = Keyring()
        if args.forget:
            if vault.get_password(KEYCHAIN_SERVICE, "US"):
                vault.delete_password(KEYCHAIN_SERVICE, "US")
            sys.exit(0)
    if args.rooms and not args.watch:
        parser.error("--rooms requires --watch")
    if not args.mac and not sys.stdin.isatty():
        raise SystemExit("Use an interactive terminal.")
    warnings.simplefilter("error", GetPassWarning)
    logging.disable(logging.CRITICAL)  # Library warnings can include entire device records.
    target = Path.home() / ".config/jarvis/ecovacs-status.json" if args.watch else None
    try:
        asyncio.run(discover(args.status, target, args.mac, args.map, args.rooms, vault, args.saved_only))
    except KeyboardInterrupt:
        print("Stopped.")
    except Exception as exc:
        sys.exit(f"Discovery failed ({type(exc).__name__}). Check account region and sign-in.")
