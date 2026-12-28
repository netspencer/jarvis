# /// script
# requires-python = ">=3.14,<3.15"
# dependencies = ["deebot-client @ https://github.com/DeebotUniverse/client.py/archive/35173e72d9582263c418e878b1796e8225b5d4c5.tar.gz"]
# ///
"""Run with uv run ops/scripts/test_ecovacs.py."""
import io
import runpy
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

script = runpy.run_path(str(Path(__file__).with_name("ecovacs-discover.py")))


class DiscoveryTest(unittest.IsolatedAsyncioTestCase):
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
