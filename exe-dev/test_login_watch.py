"""python3 exe-dev/test_login_watch.py: the login watcher texts a link only on a real logout, and only to the owner."""
import importlib.util
import json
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
        w.LATCH_MARK = Path(self.td.name) / ".latch-offer"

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

    def test_the_link_goes_only_to_the_owners_one_to_one_chat_on_the_agents_line(self):
        me = {"type": "agent", "relationship": "self", "line": {"uid": "ln_1"}}
        owner = {"type": "member", "role": "owner"}
        ident = {"line": {"uid": "ln_1"}, "chats": [
            {"uid": "stranger", "status": "active", "participants": [me, {"type": "member", "role": "member"}]},
            {"uid": "group", "status": "active", "participants": [me, owner, {"type": "member", "role": "member"}]},
            {"uid": "peer", "status": "active", "participants": [me, owner, {"type": "agent", "relationship": "peer"}]},
            {"uid": "mailbox", "status": "active",
             "participants": [{"type": "agent", "relationship": "self", "line": {"uid": "ln_2"}}, owner]},
            {"uid": "ended", "status": "ended", "participants": [me, owner]},
            {"uid": "home", "status": "active", "participants": [me, owner]}]}
        with mock.patch.object(w, "me", return_value=ident):
            self.assertEqual("home", w.home_chat())

    def test_messages_count_only_the_owners_texts_as_theirs(self):
        page = {"messages": [
            {"uid": "m2", "direction": "outbound", "body": "link", "sender": {"type": "agent"}, "created_at": "2"},
            {"uid": "m1", "direction": "inbound", "body": "hi", "sender": {"type": "member", "role": "owner"},
             "created_at": "1"}]}
        ran = mock.Mock(returncode=0, stdout=json.dumps(page))
        with mock.patch.object(w.subprocess, "run", return_value=ran) as run:
            self.assertEqual([False, True], [m["from_owner"] for m in w.messages("cht_1")])
        self.assertEqual(["plow", "chat", "read", "cht_1"], run.call_args.args[0])

    def test_a_failed_plow_command_is_an_os_error(self):
        with mock.patch.object(w.subprocess, "run", return_value=mock.Mock(returncode=1, stdout='{"error":"x"}')):
            with self.assertRaises(OSError):
                w.text("cht_1", "hello")

    def test_a_send_plow_held_as_a_repeat_or_recorded_counts_as_sent(self):
        def failing(code):
            return mock.Mock(returncode=1, stdout="", stderr=json.dumps({"error": {"code": code, "message": "m"}}))

        def page(body):
            return mock.Mock(returncode=0, stdout=json.dumps({"messages": [
                {"uid": "m2", "direction": "outbound", "body": body, "created_at": "2026-12-10T18:00:02Z"},
                {"uid": "m1", "direction": "outbound", "body": "older", "created_at": "2026-12-10T18:00:01Z"}]}))

        for case, answers, sent in (("repeat", [failing("repeat")], True),
                                    ("recorded", [failing("outcome_unknown"), page("hello")], True),
                                    ("not recorded", [failing("outcome_unknown"), page("other")], False),
                                    ("failed", [failing("failed")], False)):
            with self.subTest(case=case), \
                    mock.patch.object(w.subprocess, "run", side_effect=answers):
                if sent:
                    w.text("cht_1", "hello")
                else:
                    self.assertRaises(OSError, w.text, "cht_1", "hello")

    def answer(self, status, body=b""):
        r = mock.MagicMock(status=status)
        r.__enter__.return_value.status = status
        r.__enter__.return_value.read.return_value = body
        return r

    def test_a_secret_fetch_is_none_until_pasted_then_the_secret_then_gone(self):
        gone = urllib.error.HTTPError("u", 410, "Gone", {}, None)
        answers = [self.answer(202), self.answer(200, b'{"secret": "s3cret"}'), gone]
        with mock.patch.dict(w.os.environ, {"PLOW_API_BASE": "http://plow/"}), \
                mock.patch.object(w.urllib.request, "urlopen", side_effect=answers) as urlopen:
            self.assertIsNone(w.fetch_secret("abc"))
            self.assertEqual("s3cret", w.fetch_secret("abc"))
            self.assertIs(w.GONE, w.fetch_secret("abc"))
        req = urlopen.call_args.args[0]
        self.assertEqual(("POST", "http://plow/v1/connectors/secret/connect-code/abc/fetch", "Bearer proxied"),
                         (req.get_method(), req.full_url, req.get_header("Authorization")))

    def waiting(self, fetches, chats=(), links=(), opening=(), fail_send_at=None):
        """wait_for_code on a fake clock: each sleep moves it on. The send numbered `fail_send_at` (from 1) fails
        once. Returns (code, fetched link codes, texts attempted)."""
        clock = [0.0]
        texts, fetched = [], []
        fetches, chats = iter(fetches), iter(chats)

        def fetch(code):
            fetched.append(code)
            return next(fetches)

        def send(chat, body):
            texts.append(body)
            if len(texts) == fail_send_at:
                raise OSError("plow chat send failed")

        with mock.patch.object(w.time, "time", side_effect=lambda: clock[0]), \
                mock.patch.object(w.time, "sleep", side_effect=lambda s: clock.__setitem__(0, clock[0] + s)), \
                mock.patch.object(w, "fetch_secret", side_effect=fetch), \
                mock.patch.object(w, "secret_link", side_effect=list(links)), \
                mock.patch.object(w, "messages", side_effect=lambda chat: next(chats)), \
                mock.patch.object(w, "text", side_effect=send):
            code = w.wait_for_code("chat", {"code": "c1", "url": "https://plow/connect/secret/c1"}, opening)
        return code, fetched, texts

    def test_the_code_is_the_pasted_secret_polled_until_it_arrives(self):
        code, fetched, texts = self.waiting([None, None, " a#b\n"])
        self.assertEqual(("a#b", ["c1"] * 3, []), (code, fetched, texts))

    def test_an_expired_or_spent_link_is_replaced_and_texted(self):
        fresh = {"code": "c2", "url": "https://plow/connect/secret/c2"}
        sentence, url = "That link expired. Enter the code here instead:", fresh["url"]
        for fail_at, expected in ((None, [sentence, url]), (1, [sentence, sentence, url]), (2, [sentence, url, url])):
            with self.subTest(fail_at=fail_at):
                code, fetched, texts = self.waiting([w.GONE, "a#b"], links=[fresh], fail_send_at=fail_at)
                self.assertEqual(("a#b", ["c1", "c2"], expected), (code, fetched, texts))

    def test_after_ten_minutes_one_nudge_then_no_polling_until_the_owner_texts(self):
        polls = w.NUDGE_AFTER // w.POLL + 1  # the first poll is at once
        before = [{"id": "m1", "from_owner": True}]
        after = before + [{"id": "m2", "from_owner": False}]  # the nudge itself
        texted = after + [{"id": "m3", "from_owner": True}]
        code, fetched, texts = self.waiting([None] * polls + ["a#b"], chats=[before, after, after, texted])
        self.assertEqual(("a#b", polls + 1), (code, len(fetched)))  # none while waiting for the owner's text
        self.assertEqual([w.NUDGE], texts)

    def test_every_login_attempt_ends_its_claude_even_when_plow_fails(self):
        with mock.patch.object(w, "start", return_value=(123, 45, "url")), mock.patch.object(w, "stop") as stop, \
                mock.patch.object(w, "secret_link", side_effect=OSError):
            with self.assertRaises(OSError):
                w.relogin("chat")
        stop.assert_called_once_with(123, 45)

    def test_each_link_is_a_text_of_its_own_after_its_sentence(self):
        sent = []
        links = [{"code": "c1", "url": "s1"}, {"code": "c2", "url": "s2"}]
        screens = iter([b"Error: bad code", b"Login successful"])

        def send(chat, body):
            sent.append(body)
            if len(sent) == 2:  # the Claude link: the rest follow from it, once it goes out
                raise OSError("plow chat send failed")

        with mock.patch.object(w, "start", return_value=(123, 45, "https://claude.ai/oauth")) as start, \
                mock.patch.object(w, "stop"), mock.patch.object(w.os, "write"), mock.patch.object(w.time, "sleep"), \
                mock.patch.object(w, "secret_link", side_effect=links), \
                mock.patch.object(w, "fetch_secret", return_value="code"), mock.patch.object(w, "offer_latch"), \
                mock.patch.object(w, "read_until", side_effect=lambda *a: next(screens)), \
                mock.patch.object(w, "text", side_effect=send):
            self.assertTrue(w.relogin("chat"))
        self.assertEqual(2, start.call_count)  # one Claude per code tried: the failed send kept its Claude and links
        self.assertEqual([
            "To get started, I'll need you to connect your Claude subscription using the link below.",
            "https://claude.ai/oauth",
            "https://claude.ai/oauth",
            "Then copy the code Claude gives you and enter it here:",
            "s1",
            "That code didn't work. Here's a fresh link:",
            "https://claude.ai/oauth",
            "Then copy the new code and enter it here:",
            "s2",
            "We're connected! I'm ready whenever you are."], sent)

    def test_the_link_comes_whole_from_the_terminal_hyperlink(self):
        url = "https://claude.com/cai/oauth/authorize?code=true&client_id=x&state=abc"
        out = (b"Browser didn't open? Use the url below:\r\n\x1b]8;;" + url.encode() + b"\x07" + url[:40].encode()
               + b"\r\n" + url[40:].encode() + b"\x1b]8;;\x07\r\nPaste code here if prompted >")
        self.assertEqual(url, w.link_of(out))

    def latch(self, *answers):
        """A fake `latch status` giving each answer in turn: hosts to list, or an exit code; plus the texts sent."""
        answers, sent = list(answers), []

        def run(args, **kw):
            self.assertEqual(["latch", "status"], args)
            a = answers.pop(0)
            if isinstance(a, int):
                return mock.Mock(returncode=a, stdout='{"error":"unreachable"}')
            return mock.Mock(returncode=0, stdout=json.dumps({"hosts": a}))
        return (mock.patch.object(w.subprocess, "run", side_effect=run),
                mock.patch.object(w, "text", side_effect=lambda chat, body: sent.append((chat, body))),
                mock.patch.object(w, "find_home", return_value="home"), sent)

    def test_an_owner_with_a_machine_connected_gets_no_latch_text(self):
        run, text, home, sent = self.latch([{"name": "old", "online": False}, {"name": "mac", "online": True}])
        with run, text, home:
            w.offer_latch("home")
            w.follow_latch()
        self.assertEqual([], sent)

    def test_the_latch_offer_is_sent_once_ever(self):
        run, text, home, sent = self.latch([{"name": "mac", "online": False}])
        with run, text, home:
            w.offer_latch("home")
            w.offer_latch("home")  # a later login, or a restart
        self.assertEqual([("home", "If you'd like me to use the browser on your Mac, you can connect it with Latch. "
                          "I'll only take actions that align with what you've asked me to do, and you can always say "
                          "no.\nSet it up anytime at plow.co/latch.")], sent)

    def test_a_machine_that_connects_after_the_offer_is_confirmed_once(self):
        reachable = {"name": "studio", "online": True, "plugins": [], "plugins_reason": None}
        unreachable = {"name": "studio", "online": True, "plugins": None, "plugins_reason": "host_unreachable"}
        run, text, home, sent = self.latch(None, [], [unreachable], [reachable])
        with run, text, home:
            w.offer_latch("home")
            w.follow_latch()
            w.follow_latch()  # online by Plow's word, but it didn't answer
            w.follow_latch()
            w.follow_latch()  # done: latch isn't asked again
        self.assertEqual([("home", w.LATCH_OFFER), ("home", "Connected to studio. I can use it when you ask.")], sent)

    def test_no_latch_text_when_latch_fails(self):
        run, text, home, sent = self.latch(3, [])
        with run, text, home:
            w.offer_latch("home")
            w.offer_latch("home")
        self.assertEqual([("home", w.LATCH_OFFER)], sent)  # failures sent nothing and left the offer for later
        run, text, home, sent = self.latch(4)
        with run, text, home:
            w.follow_latch()
        self.assertEqual([], sent)
        with mock.patch.object(w.subprocess, "run", side_effect=w.subprocess.TimeoutExpired("latch", 60)):
            self.assertIsNone(w.latch_hosts())

    def test_the_confirmation_waits_for_no_chat_and_nothing_runs_before_an_offer(self):
        with mock.patch.object(w.subprocess, "run") as run, mock.patch.object(w, "log") as log:
            w.follow_latch()  # no offer yet
        run.assert_not_called()
        log.assert_not_called()
        w.LATCH_MARK.write_text("offered")
        run, text, home, sent = self.latch([{"name": "mac", "online": True, "plugins": []}])
        with run, text, mock.patch.object(w, "me", return_value={"chats": []}):
            w.follow_latch()  # the home chat isn't found: try again later, without waiting for it
        self.assertEqual(([], "offered"), (sent, w.LATCH_MARK.read_text()))


if __name__ == "__main__":
    unittest.main()
