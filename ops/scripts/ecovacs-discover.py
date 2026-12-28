# /// script
# requires-python = ">=3.14,<3.15"
# dependencies = ["deebot-client==18.9.0"]
# ///
"""Run with uv run ops/scripts/ecovacs-discover.py. Lists classes only, no robot commands."""

import argparse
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
        if stage == "email request":
            return prefix + ". If a code arrived, run again with --existing-code."
    if isinstance(exc, aiohttp.ClientResponseError):
        prefix += f", HTTP {exc.status}"
    return prefix + "."


async def discover(existing_code=False):
    country = input("Account country code (e.g. US): ").strip().upper()
    if not re.fullmatch("[A-Z]{2}", country):
        raise SystemExit("Enter a two-letter country code.")
    async with aiohttp.ClientSession(timeout=aiohttp.ClientTimeout(total=30)) as session:
        config = create_rest_config(session=session, device_id=client_id(), alpha_2_country=country)
        email = input("Ecovacs email: ").strip()
        auth = Authenticator(config, email, md5(getpass("Ecovacs password: ")))
        stage = "login"
        try:
            if not existing_code:
                try:
                    await auth.authenticate()
                except DeviceVerificationRequiredError:
                    stage = "email request"
                    if input("Request an Ecovacs verification email? [y/N] ").lower() != "y":
                        raise SystemExit("Verification cancelled.")
                    await auth.request_device_verification_code()
                    existing_code = True
            if existing_code:
                stage = "email verification"
                await auth.verify_device(getpass("Email code: "))
            stage = "device listing"
            devices = await ApiClient(auth).get_devices()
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


if __name__ == "__main__":
    if not sys.stdin.isatty():
        raise SystemExit("Use an interactive terminal.")
    warnings.simplefilter("error", GetPassWarning)
    logging.disable(logging.CRITICAL)  # Library warnings can include entire device records.
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--existing-code", action="store_true",
                        help="Use a code already sent for this client without requesting another")
    try:
        asyncio.run(discover(parser.parse_args().existing_code))
    except Exception as exc:
        sys.exit(f"Discovery failed ({type(exc).__name__}). Check account region and sign-in.")
