# /// script
# requires-python = ">=3.14,<3.15"
# dependencies = ["deebot-client @ https://github.com/DeebotUniverse/client.py/archive/35173e72d9582263c418e878b1796e8225b5d4c5.tar.gz"]
# ///
"""Run with uv run ops/scripts/test_ecovacs.py."""
import io
import json
import tempfile
import runpy
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock, patch

script = runpy.run_path(str(Path(__file__).with_name("ecovacs-discover.py")))


class DiscoveryTest(unittest.IsolatedAsyncioTestCase):
    async def test_status_uses_only_reads_for_the_matching_class(self):
        payloads = {
            "getBattery": {"value": 0},
            "getChargeState": {"isCharging": 1},
            "getWorkState": {"robotState": {"state": "idle"}, "stationState": {"state": "drying"}},
        }
        calls = []

        async def respond(path, payload, **kwargs):
            calls.append((payload["cmdName"], payload["toId"]))
            body = {"code": 0, "msg": "ok", "data": payloads[payload["cmdName"]]}
            return {"ret": "ok", "resp": {"header": {"fwVer": "1.8.2"}, "body": body}}

        auth = SimpleNamespace(authenticate=AsyncMock(return_value=SimpleNamespace(user_id="user")),
                               post_authenticated=respond)
        robot = {"class": "sxbjy2", "did": "private", "resource": "robot"}
        with redirect_stdout(io.StringIO()) as output:
            await script["read_status"](auth, [{"class": "other"}, robot])
        self.assertEqual(calls, [(name, "private") for name in payloads])
        self.assertEqual(output.getvalue(), "Battery 0% | Robot docked | Station drying_mop\n")

    async def test_ambiguous_or_missing_vacuum_sends_nothing(self):
        auth = AsyncMock()
        with redirect_stdout(io.StringIO()):
            for count in [0, 2]:
                await script["read_status"](auth, [{"class": "sxbjy2"}] * count)
        auth.authenticate.assert_not_called()

    async def test_catalog_prints_only_class_codes(self):
        client = AsyncMock()
        client.get_product_iot_map.return_value = {
            "sxbjy2": {"UILogicId": "family"},
            "twunby": {"UILogicId": "family", "name": "private"},
            "other1": {"UILogicId": "another"},
        }
        with redirect_stdout(io.StringIO()) as output:
            await script["compare_profiles"](client)
        self.assertEqual(output.getvalue(), "Related UI classes twunby\n")

    def test_publish_only_exports_readings_and_replaces_previous_snapshot(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "status.json"
            for level in (100, 0):
                script["publish"](path, dict(battery=level, state="docked", station="drying_mop", did="private"))
                snapshot = json.loads(path.read_text())
                self.assertGreater(snapshot.pop("observed_at"), 0)
                self.assertEqual(snapshot, dict(battery=level, state="docked", station="drying_mop"))
                self.assertEqual(path.stat().st_mode & 0o777, 0o600)

    def test_error_redaction(self):
        exc = script["AuthenticationError"](
            "failure code 4321 (mail limit secret@example.com) for call https://private"
        )
        message = script["explain_error"]("email request", exc)
        self.assertIn("4321", message)
        self.assertIn("Rate limited", message)
        self.assertNotIn("secret", message)
        self.assertNotIn("private", message)

    async def test_login2_verifies_and_lists_without_leaking_identifiers(self):
        discover = script["discover"]
        devices = SimpleNamespace(mqtt=[], xmpp=[], not_supported=[{"class": "abc123", "did": "private"}])
        with (
            patch.dict(discover.__globals__, client_id=lambda: "0"*32, getpass=lambda _: "test"),
            patch("builtins.input", side_effect=["us", "test@example.com", "y"]),
            patch.object(script["Authenticator"], "authenticate", side_effect=script["DeviceVerificationRequiredError"]) as login,
            patch.object(script["Authenticator"], "request_device_verification_code") as send,
            patch.object(script["Authenticator"], "verify_device") as verify,
            patch.object(script["ApiClient"], "get_devices", return_value=devices),
            redirect_stdout(io.StringIO()) as output,
        ):
            await discover()
        login.assert_awaited_once()
        send.assert_awaited_once()
        verify.assert_awaited_once_with("test")
        self.assertEqual(output.getvalue(), "Device class abc123 (unrecognized)\n")


if __name__ == "__main__":
    unittest.main()
