# /// script
# requires-python = ">=3.14,<3.15"
# dependencies = ["deebot-client==18.9.0"]
# ///
"""Run with uv run ops/scripts/ecovacs-discover.py. Lists classes only, no robot commands."""

import asyncio
import logging
import re
import secrets
import sys
import warnings
from getpass import GetPassWarning, getpass
from pathlib import Path

import aiohttp
from deebot_client.api_client import ApiClient
from deebot_client.authentication import Authenticator, create_rest_config
from deebot_client.exceptions import DeviceVerificationRequiredError
from deebot_client.util import md5


def client_id():
    # Reuse a random client identifier for Ecovacs device verification.
    path = Path.home() / ".config/jarvis/ecovacs-client-id"
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    if not path.exists():
        with path.open("x") as file:
            file.write(secrets.token_hex(16))
    return path.read_text().strip()


async def discover():
    country = input("Account country code (e.g. US): ").strip().upper()
    if not re.fullmatch("[A-Z]{2}", country):
        raise SystemExit("Enter a two-letter country code.")
    async with aiohttp.ClientSession(timeout=aiohttp.ClientTimeout(total=30)) as session:
        config = create_rest_config(session=session, device_id=client_id(), alpha_2_country=country)
        email = input("Ecovacs email: ").strip()
        auth = Authenticator(config, email, md5(getpass("Ecovacs password: ")))
        try:
            await auth.authenticate()
        except DeviceVerificationRequiredError:
            if input("Request an Ecovacs verification email? [y/N] ").lower() != "y":
                raise SystemExit("Verification cancelled.")
            await auth.request_device_verification_code()
            await auth.verify_device(getpass("Email code: "))
        devices = await ApiClient(auth).get_devices()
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


if __name__ == "__main__":
    if not sys.stdin.isatty():
        raise SystemExit("Use an interactive terminal.")
    warnings.simplefilter("error", GetPassWarning)
    logging.disable(logging.CRITICAL)  # Library warnings can include entire device records.
    try:
        asyncio.run(discover())
    except Exception as exc:
        sys.exit(f"Discovery failed ({type(exc).__name__}). Check account region and sign-in.")
