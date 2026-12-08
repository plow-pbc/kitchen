"""python3 exe-dev/test_login_watch.py: the login watcher texts a link only on a real logout, and only to the owner."""
import importlib.util
import json
import os
import tempfile
import time
import unittest
import urllib.error
from pathlib import Path
from unittest import mock

spec = importlib.util.spec_from_file_location("login_watch", Path(__file__).with_name("login-watch.py"))
w = importlib.util.module_from_spec(spec)
spec.loader.exec_module(w)


class LoginWatch(unittest.TestCase):
    def setUp(self):
        self.td = tempfile.TemporaryDirectory()
        self.addCleanup(self.td.cleanup)
        w.CREDS = Path(self.td.name) / ".credentials.json"

    def status(self, out):
        return mock.patch.object(w.subprocess, "run", return_value=mock.Mock(stdout=out))

    def anthropic(self, code):
        return mock.patch.object(w.urllib.request, "urlopen",
                                 side_effect=urllib.error.HTTPError(w.PROFILE, code, "x", {}, None))

    def creds(self, expires_in_s):
        w.CREDS.write_text(json.dumps({"claudeAiOauth": {"accessToken": "a",
                                                         "expiresAt": (time.time() + expires_in_s) * 1000}}))

    def test_only_a_real_logout_is_a_problem(self):
        with self.status('{"loggedIn": false}'):
            self.assertEqual("Claude is logged out", w.problem())
        self.creds(3600)
        with self.status('{"loggedIn": true}'), self.anthropic(401):
            self.assertEqual("Anthropic refused Claude's login", w.problem())
        with self.status('{"loggedIn": true}'), self.anthropic(500):
            self.assertIsNone(w.problem())  # Anthropic down is not a logout
        self.creds(-60)
        with self.status('{"loggedIn": true}'), self.anthropic(401):
            self.assertIsNone(w.problem())  # an expired access token is refreshed on next use
        with self.status("not json"):
            self.assertIsNone(w.problem())  # cannot tell: no link on a guess

    def test_the_link_goes_only_to_the_owners_one_to_one_chat(self):
        me = {"handle": "+12025550100", "is_me": True}
        chats = {"chats": [
            {"id": "stranger", "is_group": False, "handles": [me, {"handle": "+12025550199", "is_me": False}]},
            {"id": "group", "is_group": True, "handles": [me, {"handle": "+12025550123", "is_me": False}]},
            {"id": "owner", "is_group": False, "handles": [me, {"handle": "+12025550123", "is_me": False}]}]}
        with mock.patch.dict(os.environ, OWNER_PHONE="+12025550123"), mock.patch.object(w, "linq", return_value=chats):
            self.assertEqual("owner", w.owner_chat())

    def test_the_code_is_the_owners_newest_code_shaped_text_after_the_link(self):
        code = "a" * 30 + "#" + "s" * 30
        msgs = [{"id": "m1", "inbound": True, "body": "b" * 30 + "#" + "s" * 30, "at": "1"},  # before the link
                {"id": "m2", "inbound": False, "body": "link", "at": "2"},
                {"id": "m3", "inbound": True, "body": "hi", "at": "3"}]                     # not a code
        later = msgs + [{"id": "m4", "inbound": True, "body": "here: " + code, "at": "4"}]
        with mock.patch.object(w, "messages", side_effect=[msgs, later]), mock.patch.object(w.time, "sleep"):
            self.assertEqual(code, w.wait_for_code("chat", {"m1", "m2"}))

    def test_every_login_attempt_ends_its_claude_even_when_linq_fails(self):
        with mock.patch.object(w, "start", return_value=(123, 45, "url")), mock.patch.object(w, "stop") as stop, \
                mock.patch.object(w, "messages", return_value=[]), mock.patch.object(w, "text", side_effect=OSError):
            with self.assertRaises(OSError):
                w.relogin("chat")
        stop.assert_called_once_with(123, 45)

    def test_the_link_comes_whole_from_the_terminal_hyperlink(self):
        url = "https://claude.com/cai/oauth/authorize?code=true&client_id=x&state=abc"
        out = (b"Browser didn't open? Use the url below:\r\n\x1b]8;;" + url.encode() + b"\x07" + url[:40].encode()
               + b"\r\n" + url[40:].encode() + b"\x1b]8;;\x07\r\nPaste code here if prompted >")
        self.assertEqual(url, w.link_of(out))


if __name__ == "__main__":
    unittest.main()
