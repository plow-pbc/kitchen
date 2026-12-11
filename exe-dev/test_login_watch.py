"""python3 exe-dev/test_login_watch.py: the login watcher asks for a sign-in only on a real logout, and reports each
step to the owner's setup page on Plow."""
import http.server
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import threading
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
            self.assertIsNone(w.problem())  # cannot tell: no sign-in on a guess

    def answer(self, status, body=b""):
        r = mock.MagicMock(status=status)
        r.__enter__.return_value.status = status
        r.__enter__.return_value.read.return_value = body
        return r

    def test_a_secret_fetch_is_none_until_pasted_then_the_secret_then_gone(self):
        gone = urllib.error.HTTPError("u", 410, "Gone", {}, None)
        answers = [self.answer(202), self.answer(200, b'{"secret": "s3cret"}'), gone]
        with mock.patch.dict(os.environ, {"PLOW_API_BASE": "http://plow/"}), \
                mock.patch.object(w.urllib.request, "urlopen", side_effect=answers) as urlopen:
            self.assertIsNone(w.fetch_secret("abc"))
            self.assertEqual("s3cret", w.fetch_secret("abc"))
            self.assertIs(w.GONE, w.fetch_secret("abc"))
        req = urlopen.call_args.args[0]
        self.assertEqual(("POST", "http://plow/v1/connectors/secret/connect-code/abc/fetch", "Bearer proxied"),
                         (req.get_method(), req.full_url, req.get_header("Authorization")))

    def test_every_login_attempt_ends_its_claude_even_when_plow_fails(self):
        with mock.patch.object(w, "report"), mock.patch.object(w, "start", return_value=(123, 45, "url")), \
                mock.patch.object(w, "stop") as stop, mock.patch.object(w, "offer", side_effect=OSError):
            with self.assertRaises(OSError):
                w.relogin()
        stop.assert_called_once_with(123, 45)

    def plow(self, **answers):
        """A fake Plow at PLOW_API_BASE. `answers` maps "METHOD /path" to the statuses it gives in turn (then 204);
        `fetches` lists the fetch answers: None (not pasted yet), a secret, or 410.
        Returns the requests it got, as (method, path, body)."""
        calls, codes = [], iter(f"c{n}" for n in range(1, 100))
        fetches = answers.pop("fetches", [])

        class Plow(http.server.BaseHTTPRequestHandler):
            def log_message(self, *a):
                pass

            def answer(self, status, body=None, headers=()):
                data = json.dumps(body).encode() if body is not None else b""
                self.send_response(status)
                for h in headers:
                    self.send_header(*h)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            def do_any(self):
                body = json.loads(self.rfile.read(int(self.headers["Content-Length"] or 0)) or b"null")
                calls.append((self.command, self.path, body))
                key = f"{self.command} {self.path}"
                if key in answers and answers[key]:
                    status = answers[key].pop(0)
                    return self.answer(status, headers=[("Retry-After", "600")] if status == 429 else ())
                if self.path == "/v1/connectors/secret/connect-code":
                    code = next(codes)
                    return self.answer(200, {"code": code, "url": f"https://plow/connect/secret/{code}"})
                if self.path.endswith("/fetch"):
                    got = fetches.pop(0) if fetches else None
                    return self.answer(410) if got == 410 else self.answer(202) if got is None else \
                        self.answer(200, {"secret": got})
                return self.answer(204)

            do_PUT = do_POST = do_any

        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Plow)
        threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        env = mock.patch.dict(os.environ, {"PLOW_API_BASE": f"http://127.0.0.1:{server.server_port}/"})
        env.start()
        self.addCleanup(env.stop)
        return calls

    def signing_in(self, screens, urls=None):
        """Patches everything but Plow for relogin(): each `claude auth login` gives the next of `urls`, and each
        typed code the next of `screens`. Returns (the patches, what was logged, what was typed into claude)."""
        urls = iter(urls or (f"https://claude.ai/oauth/{n}" for n in range(1, 100)))
        screens, logged, typed = iter(screens), [], []
        return ([mock.patch.object(w, "start", side_effect=lambda: (123, 45, next(urls))),
                 mock.patch.object(w, "stop"), mock.patch.object(w.time, "sleep"),
                 mock.patch.object(w.os, "write", side_effect=lambda fd, b: typed.append(b)),
                 mock.patch.object(w, "read_until", side_effect=lambda *a: next(screens)),
                 mock.patch.object(w, "log", side_effect=logged.append)], logged, typed)

    def run_with(self, patches, fn, *args):
        for p in patches:
            p.start()
            self.addCleanup(p.stop)
        return fn(*args)

    @staticmethod
    def setup(calls):
        """The setup reports Plow got: (state, login_url, secret_code), with "notify" where the owner was texted."""
        return [(b["claude"]["state"], b["claude"]["login_url"], b["claude"]["secret_code"]) if m == "PUT" else "notify"
                for m, path, b in calls if "/v1/agents/me/setup" in path]

    def test_each_sign_in_step_is_reported_to_the_setup_page_and_the_owner_is_texted_its_link_once(self):
        calls = self.plow(fetches=[None, None, " a#b\n"])
        patches, logged, typed = self.signing_in([b"Login successful"])
        self.assertTrue(self.run_with(patches, w.relogin))
        self.assertEqual([("signed_out", None, None), ("awaiting_code", "https://claude.ai/oauth/1", "c1"), "notify",
                          ("checking", None, None), ("connected", None, None)], self.setup(calls))
        self.assertEqual([b"a#b", b"\r"], typed)
        self.assertIn(("POST", "/v1/agents/me/setup/notify", None), calls)
        self.assertFalse([line for line in logged if "a#b" in line or "c1" in line or "oauth" in line])

    def test_a_bad_code_reports_a_fresh_login_and_secret_link(self):
        calls = self.plow(fetches=["bad", "good"])
        patches, _, _ = self.signing_in([b"Error: bad code", b"Login successful"])
        self.assertTrue(self.run_with(patches, w.relogin))
        self.assertEqual([("signed_out", None, None), ("awaiting_code", "https://claude.ai/oauth/1", "c1"), "notify",
                          ("checking", None, None), ("awaiting_code", "https://claude.ai/oauth/2", "c2"),
                          ("checking", None, None), ("connected", None, None)], self.setup(calls))

    def test_a_gone_secret_link_is_replaced_for_the_same_claude_login(self):
        url = "https://claude.ai/oauth/1"
        first, fresh = ("awaiting_code", url, "c1"), ("awaiting_code", url, "c2")
        for case, answers, fetches, after_first in (
                ("expired while waiting", {}, [None, 410, "a#b"], ["notify", fresh]),
                ("gone when reported", {"PUT /v1/agents/me/setup": [204, 410]}, ["a#b"], [fresh, "notify"])):
            with self.subTest(case=case):
                calls = self.plow(**answers, fetches=fetches)
                patches, _, _ = self.signing_in([b"Login successful"])
                self.assertTrue(self.run_with(patches, w.relogin))
                self.assertEqual([("signed_out", None, None), first, *after_first, ("checking", None, None),
                                  ("connected", None, None)], self.setup(calls))

    def test_a_503_is_tried_again_until_plow_takes_the_report(self):
        calls = self.plow(**{"PUT /v1/agents/me/setup": [503, 503]})
        with mock.patch.object(w.time, "sleep") as sleep, mock.patch.object(w, "log"):
            self.assertIsNone(w.report("signed_out"))
        self.assertEqual([("signed_out", None, None)] * 3, self.setup(calls))
        self.assertEqual([mock.call(w.POLL)] * 2, sleep.call_args_list)

    def test_a_report_that_never_reached_plow_is_sent_again(self):
        answers = [urllib.error.URLError("connection reset"), (204, None)]
        with mock.patch.object(w, "api", side_effect=answers) as api, mock.patch.object(w.time, "sleep"), \
                mock.patch.object(w, "log"):
            self.assertIsNone(w.report("connected"))
        self.assertEqual(2, api.call_count)

    def test_any_other_refusal_stops_the_watcher_with_a_nonzero_exit_logging_only_the_status(self):
        bin_dir = Path(self.td.name) / "bin"
        bin_dir.mkdir()
        (bin_dir / "claude").write_text('#!/bin/sh\necho \'{"loggedIn": false}\'\n')
        (bin_dir / "claude").chmod(0o755)
        for status in (401, 403, 404, 410, 422, 500):
            with self.subTest(status=status):
                self.plow(**{"PUT /v1/agents/me/setup": [status]})
                env = {**os.environ, "PATH": f"{bin_dir}:{os.environ['PATH']}", "HOME": self.td.name}
                ran = subprocess.run([sys.executable, str(Path(__file__).with_name("login-watch.py"))], env=env,
                                     capture_output=True, text=True, timeout=30)
                self.assertEqual(1, ran.returncode)
                self.assertIn(f"stopped: Plow refused PUT /v1/agents/me/setup (signed_out): HTTP {status}", ran.stderr)

    def test_five_bad_codes_report_failed_and_the_next_check_starts_over_signed_out(self):
        calls = self.plow(fetches=[f"bad{n}" for n in range(w.ATTEMPTS * 2)])
        patches, _, _ = self.signing_in([b"Error: bad code"] * w.ATTEMPTS * 2)
        checks = iter([None])  # main's first pause leads to a second sign-in; its second pause ends the test

        def sleep(s):
            if s == w.EVERY and next(checks, "done") == "done":
                raise KeyboardInterrupt
        patches[2] = mock.patch.object(w.time, "sleep", side_effect=sleep)
        patches.append(mock.patch.object(w, "problem", return_value="Claude is logged out"))
        with self.assertRaises(KeyboardInterrupt):
            self.run_with(patches, w.main)
        states = [r[0] for r in self.setup(calls) if r != "notify"]
        one = ["signed_out"] + ["awaiting_code", "checking"] * w.ATTEMPTS + ["failed"]
        self.assertEqual(one + one, states)

    def test_the_notice_counts_as_sent_on_204_or_429_is_asked_again_on_502_and_is_refused_otherwise(self):
        for statuses, sent in (([204], True), ([429], True), ([502, 502, 204], True), ([404], False), ([409], False),
                               ([503], False)):
            with self.subTest(statuses=statuses):
                calls = self.plow(**{"POST /v1/agents/me/setup/notify": list(statuses)})
                with mock.patch.object(w.time, "sleep"), mock.patch.object(w, "log"):
                    if sent:
                        w.notify()
                    else:
                        self.assertRaises(w.PlowRefused, w.notify)
                self.assertEqual(len(statuses), len(calls))


    def test_the_link_comes_whole_from_the_terminal_hyperlink(self):
        url = "https://claude.com/cai/oauth/authorize?code=true&client_id=x&state=abc"
        out = (b"Browser didn't open? Use the url below:\r\n\x1b]8;;" + url.encode() + b"\x07" + url[:40].encode()
               + b"\r\n" + url[40:].encode() + b"\x1b]8;;\x07\r\nPaste code here if prompted >")
        self.assertEqual(url, w.link_of(out))

if __name__ == "__main__":
    unittest.main()
