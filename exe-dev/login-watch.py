"""Keeps Claude Code logged in on a Kitchen box by text, in the agent's Plow home chat: see README.md.
The owner pastes the login code into a Plow secret link, never a text; it is typed into `claude` only, never logged."""
import fcntl
import json
import os
import pty
import re
import select
import struct
import subprocess
import sys
import termios
import time
import urllib.error
import urllib.request
from pathlib import Path

CREDS = Path.home() / ".claude" / ".credentials.json"
PROFILE = "https://api.anthropic.com/api/oauth/profile"
EVERY = 15
ATTEMPTS = 5
CODE_WAIT = 24 * 3600
POLL = 5
NUDGE_AFTER = 10 * 60
# Each login sends these texts in this order; each link is a text of its own, so it shows as a preview.
LOGGED_OUT = ("To get started, I'll need you to connect your Claude subscription using the link below.", "{url}",
              "Then copy the code Claude gives you and enter it here:", "{secret_url}")
AGAIN = ("That code didn't work. Here's a fresh link:", "{url}", "Then copy the new code and enter it here:",
         "{secret_url}")
NUDGE = "Haven't gotten it yet. Text me when you've pasted it"
FRESH = ("That link expired. Enter the code here instead:", "{secret_url}")
GONE = object()  # a secret link that expired or was spent
ANSI = re.compile(rb"\x1b\][^\x07]*\x07|\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b[()][0-9A-Za-z]")
OSC_LINK = re.compile(rb"\x1b\]8;[^;]*;(https://[^\x07\x1b]+)(?:\x07|\x1b\\)")
LATCH_MARK = Path.home() / ".latch-offer"  # "offered" while waiting for a machine to connect, then "done"
LATCH_EVERY = 3 * 60
LATCH_WAIT = 24 * 3600
LATCH_OFFER = ("If you'd like me to use the browser on your Mac, you can connect it with Latch. I'll only take actions "
               "that align with what you've asked me to do, and you can always say no.\nSet it up anytime at plow.co/latch.")
LATCH_CONNECTED = "Connected to {host}. I can use it when you ask."


def log(msg):
    print(time.strftime("%H:%M:%S"), "login-watch:", msg, file=sys.stderr, flush=True)


class PlowFailed(OSError):
    """A failed `plow` command, with plow's error code when it printed one (such as repeat or outcome_unknown)."""
    def __init__(self, message, code=None):
        super().__init__(message)
        self.code = code


def plow(*args):
    """A `plow` command's JSON answer; any failure is an OSError, as a network error would be."""
    try:
        ran = subprocess.run(["plow", *args], capture_output=True, text=True, timeout=90)
    except subprocess.TimeoutExpired as e:
        raise PlowFailed(f"plow {args[0]} {args[1]} timed out", "outcome_unknown") from e
    if ran.returncode:
        try:  # plow reports a failure as one JSON line on stderr: {"error": {"code": ...}}
            code = json.loads(ran.stderr.strip().splitlines()[-1])["error"]["code"]
        except (ValueError, IndexError, KeyError, TypeError):
            code = None
        raise PlowFailed(f"plow {args[0]} {args[1]} failed: {ran.stdout.strip() or ran.stderr.strip()}", code)
    try:
        return json.loads(ran.stdout)
    except ValueError as e:
        raise OSError(f"plow {args[0]} {args[1]} answered no JSON") from e


def api(path, method="GET"):
    """(status, JSON answer or None) from Plow; the VM's proxy at PLOW_API_BASE adds the agent's credential.
    A 4xx or 5xx raises urllib.error.HTTPError, an OSError."""
    req = urllib.request.Request(os.environ["PLOW_API_BASE"].rstrip("/") + path, method=method,
                                 data=b"{}" if method == "POST" else None,
                                 headers={"Authorization": "Bearer proxied", "Accept": "application/json",
                                          "Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=30) as r:
        body = r.read()
        return r.status, json.loads(body) if body else None


def me():
    """Plow's identity of this agent."""
    return api("/v1/agents/me")[1]


def secret_link():
    """A fresh one-time link the owner pastes the code into: {"code", "url", ...}."""
    return api("/v1/connectors/secret/connect-code", "POST")[1]


def fetch_secret(code):
    """The owner's pasted secret, once; None until they paste it; GONE after."""
    try:
        status, body = api(f"/v1/connectors/secret/connect-code/{code}/fetch", "POST")
    except urllib.error.HTTPError as e:
        if e.code == 410:
            return GONE
        raise OSError(f"secret fetch failed: HTTP {e.code}") from None
    return body["secret"] if status == 200 else None


def is_home(chat, line):
    """Plow's home-chat rule: active, on this agent's own line, with only this agent and its owner in it."""
    people = chat.get("participants") or []
    agents = [p for p in people if p.get("type") == "agent"]
    members = [p for p in people if p.get("type") == "member"]
    return (chat.get("status") == "active" and len(agents) == 1 and agents[0].get("relationship") == "self"
            and (agents[0].get("line") or {}).get("uid") == line
            and len(members) == 1 and members[0].get("role") == "owner")


def home_chat():
    """The owner's 1:1 chat with this agent (never a stranger's or a group), once it exists; Plow lists oldest first."""
    while True:
        try:
            chat = find_home()
            if chat:
                return chat
            log("waiting for the owner to text the line")
        except (OSError, ValueError) as e:
            log(f"chat list failed ({e})")
        time.sleep(10)


def find_home():
    """The home chat now, or None."""
    ident = me()
    line = (ident.get("line") or {}).get("uid")
    return next((c["uid"] for c in ident.get("chats") or [] if is_home(c, line)), None)


def messages(chat):
    return [{"id": m["uid"],
             "from_owner": m.get("direction") == "inbound" and (m.get("sender") or {}).get("type") == "member"
             and (m.get("sender") or {}).get("role") == "owner",
             "outbound": m.get("direction") == "outbound", "body": m.get("body") or "", "status": m.get("status")}
            for m in plow("chat", "read", chat).get("messages") or []]


def text(chat, body):
    """Sends `body`. It counts as sent when Plow holds it as a repeat of the agent's last message, or when a send
    whose outcome is unknown shows up, not failed, as the agent's newest message; otherwise a failure raises."""
    try:
        plow("chat", "send", chat, body)
    except PlowFailed as e:
        mine = next((m for m in messages(chat) if m["outbound"]), None) if e.code == "outcome_unknown" else None
        if e.code != "repeat" and not (mine and mine["body"] == body and mine["status"] != "failed"):
            raise
        log(f"plow chat send: {e.code}, already sent")


def latch_hosts():
    """The owner's machines `latch status` lists, or None if latch can't say."""
    try:
        ran = subprocess.run(["latch", "status"], capture_output=True, text=True, timeout=60)
        return None if ran.returncode else json.loads(ran.stdout).get("hosts") or []
    except (OSError, ValueError, AttributeError, subprocess.SubprocessError):
        return None


def offer_latch(chat):
    """Once ever: offer latch to an owner with no machine connected yet."""
    if LATCH_MARK.exists():
        return
    hosts = latch_hosts()
    try:
        if hosts is None:
            return
        online = any(h.get("online") for h in hosts)
        if not online:
            text(chat, LATCH_OFFER)
        LATCH_MARK.write_text("done" if online else "offered")
    except OSError as e:
        log(f"latch offer failed ({e})")


def follow_latch():
    """For LATCH_WAIT after the offer: texts once when one of the owner's machines answers latch (a host that
    answered has its plugins listed). Never waits for the home chat, so login checks go on."""
    try:
        if not LATCH_MARK.exists() or LATCH_MARK.read_text() != "offered":
            return
        if time.time() - LATCH_MARK.stat().st_mtime > LATCH_WAIT:
            LATCH_MARK.write_text("done")
            return
        host = next((h.get("name") or "your machine" for h in latch_hosts() or []
                     if h.get("online") and h.get("plugins") is not None), None)
        chat = host and find_home()
        if chat:
            text(chat, LATCH_CONNECTED.format(host=host))
            LATCH_MARK.write_text("done")
    except (OSError, ValueError) as e:
        log(f"latch check failed ({e})")


def read_until(fd, done, seconds):
    """Collect pty output until done(output) or the time runs out."""
    buf, end = b"", time.time() + seconds
    while time.time() < end:
        if select.select([fd], [], [], 1)[0]:
            try:
                chunk = os.read(fd, 4096)
            except OSError:
                break
            if not chunk:
                break
            buf += chunk
            if done(buf):
                break
    return buf


def flat(buf):
    return ANSI.sub(b"", buf).replace(b" ", b"").lower()


def link_of(buf):
    m = OSC_LINK.search(buf)  # the terminal hyperlink carries the whole URL, never wrapped
    if m:
        return m.group(1).decode()
    m = re.search(r"https://claude\.(?:com|ai)/\S*oauth\S+", ANSI.sub(b"", buf).decode(errors="replace"))
    return m.group(0) if m else None


def start():
    """A fresh `claude auth login` in a wide pty: (pid, fd, its authorize link). The caller stop()s it."""
    pid, fd = pty.fork()
    if pid == 0:
        os.environ["TERM"] = "xterm"
        os.execvp("claude", ["claude", "auth", "login"])
    try:
        fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 50, 500, 0, 0))
        url = link_of(read_until(fd, lambda b: link_of(b) and b"pastecode" in flat(b), 60))
        if url:
            return pid, fd, url
        raise RuntimeError("claude printed no login link")
    except BaseException:
        stop(pid, fd)
        raise


def stop(pid, fd):
    """End a login's claude, reap it and close its pty."""
    try:
        os.kill(pid, 9)
    except ProcessLookupError:
        pass
    os.waitpid(pid, 0)
    os.close(fd)


def wait_for_code(chat, link, opening=()):
    """Texts `opening`, then returns the code the owner pastes into a secret link, polled every POLL seconds.
    After NUDGE_AFTER with nothing, one nudge, then no polling until the owner texts again. A link Plow calls
    expired or spent is replaced and texted; texts that fail to send are sent again, from the first unsent one,
    before anything else."""
    end = time.time() + CODE_WAIT
    minted, nudged, seen = time.time(), False, None  # seen: the chat at the nudge, until the owner texts
    pending = list(opening)  # texts not sent yet, in order

    def flush():
        while pending:
            text(chat, pending[0])
            pending.pop(0)

    pause = 0  # the opening texts go out at once
    while time.time() < end:
        time.sleep(pause)
        pause = POLL
        try:
            flush()
            if seen is not None:
                if not [m for m in messages(chat) if m["from_owner"] and m["id"] not in seen]:
                    continue
                seen = None  # the owner texted: poll again, with no second nudge for this link
            got = fetch_secret(link["code"])
            if got is GONE:
                link, minted, nudged = secret_link(), time.time(), False
                pending[:] = [body.format(secret_url=link["url"]) for body in FRESH]
                flush()
                log("secret link expired: texted a fresh one")
            elif got is not None:
                return got.strip()
            elif not nudged and time.time() - minted >= NUDGE_AFTER:
                nudged, seen, pending[:] = True, {m["id"] for m in messages(chat)}, [NUDGE]
                flush()
                log("no code yet: nudged the owner")
        except OSError as e:
            log(f"waiting for the code failed ({e})")
    return None


def relogin(chat):
    for attempt in range(ATTEMPTS):
        pid, fd, url = start()
        try:
            link = secret_link()
            opening = [body.format(url=url, secret_url=link["url"]) for body in (AGAIN if attempt else LOGGED_OUT)]
            code = wait_for_code(chat, link, opening)
            if not code:
                return False
            # The code, then Enter on its own: in one write the Enter lands inside the pasted text.
            os.write(fd, code.encode())
            time.sleep(1)
            os.write(fd, b"\r")
            screen = flat(read_until(fd, lambda b: any(w in flat(b) for w in (b"loginsuccessful", b"error")), 90))
        finally:
            stop(pid, fd)
        if b"loginsuccessful" in screen:
            text(chat, "We're connected! I'm ready whenever you are.")
            offer_latch(chat)
            return True
        log("that code did not log in")
    text(chat, "I couldn't log in after a few tries. Text me anything and I'll send a new link.")
    return False


def logged_in():
    try:
        out = subprocess.run(["claude", "auth", "status"], capture_output=True, text=True, timeout=60).stdout
        return json.loads(out).get("loggedIn") is not False
    except (OSError, ValueError, AttributeError, subprocess.SubprocessError):
        return True  # cannot tell: never text a link on a guess


def refused():
    """True only on Anthropic's 401 to the saved token: an expired token or no network proves nothing."""
    try:
        oauth = json.loads(CREDS.read_text())["claudeAiOauth"]
        if oauth.get("expiresAt", 0) <= time.time() * 1000:
            return False
        req = urllib.request.Request(PROFILE, headers={"Authorization": "Bearer " + oauth["accessToken"],
                                                       "anthropic-beta": "oauth-2025-04-20"})
        urllib.request.urlopen(req, timeout=20).close()
        return False
    except urllib.error.HTTPError as e:
        return e.code == 401
    except (OSError, ValueError, KeyError, TypeError):
        return False


def problem():
    if not logged_in():
        return "Claude is logged out"
    if refused():
        return "Anthropic refused Claude's login"
    return None


def main():
    latch_due = 0
    while True:
        why = problem()
        if why:
            log(f"{why}: texting the owner a login link")
            try:
                log("logged in" if relogin(home_chat()) else "not logged in yet; checking again")
            except (OSError, RuntimeError) as e:
                log(f"login by text failed ({e}); checking again")
        if time.time() >= latch_due:
            follow_latch()
            latch_due = time.time() + LATCH_EVERY
        time.sleep(EVERY)


if __name__ == "__main__":
    main()
