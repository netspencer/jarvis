# /// script
# requires-python = ">=3.14,<3.15"
# dependencies = ["deebot-client @ https://github.com/DeebotUniverse/client.py/archive/35173e72d9582263c418e878b1796e8225b5d4c5.tar.gz"]
# ///
"""Run with uv run ops/scripts/ecovacs-discover.py. Use --status for read-only T90S checks."""

import argparse
import asyncio
import json
import logging
import tempfile
import time
import re
import secrets
import sys
import warnings
from getpass import GetPassWarning, getpass
from pathlib import Path

import aiohttp
from deebot_client.api_client import ApiClient
from deebot_client.authentication import Authenticator, create_rest_config
from deebot_client.commands.json.battery import GetBattery
from deebot_client.commands.json.charge_state import GetChargeState
from deebot_client.commands.json.work_state import GetWorkState
from deebot_client.events import AvailabilityEvent, BatteryEvent, StateEvent
from deebot_client.events.station import StationEvent
from deebot_client.exceptions import (
    AuthenticationError, DeviceVerificationRequiredError,
    InvalidAuthenticationError, InvalidVerificationCodeError,
)
from deebot_client.util import md5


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

    def notify(self, event):
        if isinstance(event, BatteryEvent) and type(event.value) is int and 0 <= event.value <= 100:
            self.battery = event.value
        elif isinstance(event, StateEvent):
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
    snapshot["observed_at"] = int(time.time())
    with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as file:
        temp = Path(file.name)
        json.dump(snapshot, file)
    try:
        temp.replace(path)
    finally:
        temp.unlink(missing_ok=True)


async def watch_status(auth, devices, path):
    print("Reading vacuum status every 30 seconds. Press Ctrl-C to stop.", flush=True)
    while True:
        try:
            async with asyncio.timeout(25):
                status = await read_status(auth, devices, quiet=True)
        except TimeoutError:
            print("Status timed out. Waiting for the next refresh.", flush=True)
        else:
            if status is None:
                raise SystemExit("Cannot select one T90S OMNI.")
            publish(path, status)
        await asyncio.sleep(30)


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


async def discover(status=False, watch=None):
    country = input("Account country code (e.g. US): ").strip().upper()
    if not re.fullmatch("[A-Z]{2}", country):
        raise SystemExit("Enter a two-letter country code.")
    async with aiohttp.ClientSession(timeout=aiohttp.ClientTimeout(total=30)) as session:
        config = create_rest_config(session=session, device_id=client_id(), alpha_2_country=country)
        email = input("Ecovacs email: ").strip()
        password = getpass("Ecovacs password: ")
        auth = Authenticator(config, email, md5(password), use_login2=True, password=password)
        stage = "login"
        try:
            try:
                await auth.authenticate()
            except DeviceVerificationRequiredError:
                # The email challenge belongs to this login session.
                stage = "email request"
                if input("Request an Ecovacs verification email? [y/N] ").lower() != "y":
                    raise SystemExit("Verification cancelled.")
                await auth.request_device_verification_code()
                stage = "email verification"
                await auth.verify_device(getpass("Email code: "))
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
        if watch:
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
    args = parser.parse_args()
    if not sys.stdin.isatty():
        raise SystemExit("Use an interactive terminal.")
    warnings.simplefilter("error", GetPassWarning)
    logging.disable(logging.CRITICAL)  # Library warnings can include entire device records.
    target = Path.home() / ".config/jarvis/ecovacs-status.json" if args.watch else None
    try:
        asyncio.run(discover(args.status, target))
    except KeyboardInterrupt:
        print("Stopped.")
    except Exception as exc:
        sys.exit(f"Discovery failed ({type(exc).__name__}). Check account region and sign-in.")
