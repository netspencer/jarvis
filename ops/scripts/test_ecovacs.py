# /// script
# requires-python = ">=3.14,<3.15"
# dependencies = ["deebot-client @ https://github.com/DeebotUniverse/client.py/archive/35173e72d9582263c418e878b1796e8225b5d4c5.tar.gz", "keyring==25.6.0; sys_platform == 'darwin'"]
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
from unittest.mock import AsyncMock, Mock, patch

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

    def test_position_and_trace_use_same_units_and_rotation(self):
        tracking = script["Tracking"](script["RotationAngle"].DEG_90, "revision")
        tracking.notify(script["PositionsEvent"]([SimpleNamespace(
            type=script["PositionType"].DEEBOT, x=500, y=-1000
        )]))
        data = script["struct"].pack("<hhBhhB", 50, -100, 128, 55, -95, 0)
        with patch.dict(tracking.notify.__globals__, decompress_base64_data=lambda _: data):
            tracking.notify(script["MapTraceEvent"](start=0, total=2, data="test"))
        self.assertEqual(tracking.positions["robot"], [-20, 10])
        self.assertEqual(tracking.points, [[-20, 10, False], [-19, 11, True]])

    def test_history_is_private_newest_first_and_bounded(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "ecovacs-status.json"
            history = path.with_name("ecovacs-history.json")
            track = script["Tracking"](script["RotationAngle"].DEG_90, "abc")
            for i in range(12):
                track.points = [[0, 1, False], [i, 1, True]]
                script["save_route"](path, track)
                script["save_route"](path, track)
            rows = json.loads(history.read_text())
            self.assertEqual([r["points"][1][0] for r in rows], list(range(11, 1, -1)))
            self.assertEqual(history.stat().st_mode & 0o777, 0o600)
            track.points = [[i, 2, True] for i in range(35)]
            script["save_route"](path, track)
            track.points.append([35, 2, True])
            script["save_route"](path, track)
            rows = json.loads(history.read_text())
            self.assertEqual([len(row["points"]) for row in rows[:2]], [36, 2])

    def test_map_uses_area_keys_not_room_order(self):
        plan = SimpleNamespace(info="test", maps=[SimpleNamespace(id="floor")],
                               rooms=[SimpleNamespace(id=4, name="Kitchen"), SimpleNamespace(id=7, name="")])
        svg = '<svg viewBox="0 0 10 10"><g><path d="M1 1"/><path d="M6 6"/></g></svg>'
        layout = script["room_layout"]
        with patch.dict(layout.__globals__, decompress_base64_data=lambda _: b'[["2","7;0,0","4;0,0"]]'):
            result = layout(plan, svg)
            self.assertEqual([r["name"] for r in result["rooms"]], ["Room 7", "Kitchen"])
            self.assertEqual(result["rooms"][1]["id"], 4)
            plan.rooms[0].id = 9
            with self.assertRaises(ValueError):
                layout(plan, svg)

    async def test_clean_sends_one_free_clean_to_the_selected_id(self):
        layout = {"revision": "abc", "rooms": [{"id": 4, "name": "Kitchen"}]}
        selection = {"room_id": 4, "revision": "abc"}
        auth = SimpleNamespace(authenticate=AsyncMock(return_value=SimpleNamespace(user_id="user")),
                               post_authenticated=AsyncMock(return_value={
                                   "ret": "ok", "resp": {"body": {"code": 0, "msg": "ok"}}
                               }))
        ctl = script["RoomControl"](auth, {"class": "sxbjy2", "did": "private", "resource": "robot"}, layout)
        fetch = AsyncMock(return_value=(None, None))
        status = AsyncMock(return_value={"state": "docked"})
        with patch.dict(ctl.clean.__globals__, fetch_map=fetch, room_layout=lambda *_: layout, read_status=status):
            self.assertEqual(await ctl.clean(dict(selection, room_id=5)), "stale")
            self.assertEqual(await ctl.clean(dict(selection, revision="old")), "stale")
            fetch.assert_not_called()
            status.return_value={"state": "cleaning"}
            self.assertEqual(await ctl.clean(selection), "busy")
            auth.post_authenticated.assert_not_called()
            status.return_value={"state":"docked","station":"washing_mop"}
            self.assertEqual(await ctl.clean(selection), "busy")
            status.return_value={"state": "docked"}
            self.assertEqual(await ctl.clean(selection), "accepted")
            self.assertTrue(ctl.refresh.is_set())
            self.assertEqual(await ctl.clean(selection), "busy")
        auth.post_authenticated.assert_awaited_once()
        payload = auth.post_authenticated.await_args.args[1]
        self.assertEqual(payload["cmdName"], "clean_V2")
        self.assertEqual(payload["payload"]["body"]["data"], {
            "act": "start", "content": {"type": "freeClean", "value": "1,4"}
        })

    def test_publish_only_exports_readings_and_replaces_previous_snapshot(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "status.json"
            for level in (100, 0):
                script["publish"](path, dict(battery=level, state="docked", station="drying_mop", did="private"))
                snapshot = json.loads(path.read_text())
                self.assertGreater(snapshot.pop("observed_at"), 0)
                self.assertEqual(snapshot, dict(battery=level, state="docked", station="drying_mop"))
                self.assertEqual(path.stat().st_mode & 0o777, 0o600)

    async def test_keychain_reuses_account_token_without_password(self):
        login = script["login"]
        vault = Mock()
        vault.get_password.return_value = None
        auth = Mock(authenticate=AsyncMock(), account_credentials=script["AccountCredentials"](
            access_token="session", user_id="account"
        ))
        cached = Mock(authenticate=AsyncMock())
        prompt = Mock(side_effect=["user@example.com", "private-password"])
        with patch.dict(login.__globals__, mac_prompt=prompt, Authenticator=Mock(return_value=auth),
                        SessionAuth=Mock(return_value=cached)), redirect_stdout(io.StringIO()):
            await login(None, "US", True, vault)
            saved = vault.set_password.call_args.args[2]
            self.assertEqual(json.loads(saved), {"access_token":"session","user_id":"account"})
            vault.get_password.return_value = saved
            self.assertIs(await login(None, "US", True, vault, True), cached)
            self.assertEqual(prompt.call_count, 2)
            cached.authenticate.assert_awaited_once()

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
