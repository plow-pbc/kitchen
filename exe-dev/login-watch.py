#!/usr/bin/env python3
"""Keep Claude Code logged in on a Kitchen box, by text on the owner's iMessage line (Linq).

Every 15 s, two checks that use no model, so no tokens: `claude auth status` says it is logged in, and
Anthropic's profile call accepts the saved access token (a 401 there = the login was cancelled on
Anthropic's side). When either says no (so also at first boot), it runs `claude auth login` in a pty, texts
the owner its link, reads the code the owner texts back, and types it in.

The owner's chat is the 1:1 chat with OWNER_PHONE on the Linq line the Linq CLI is logged into
(~/.linq/config.json). It exists once the owner has texted that line. `login-watch.py --chat` prints its id.
Codes are typed into `claude` only: never logged.
"""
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
LINQ_API = "https://api.linqapp.com/api/partner/v3"
EVERY = 15
ATTEMPTS = 5
CODE_WAIT = 24 * 3600
LOGGED_OUT = ("A subscription is needed to run Claude code.  Click here to connect your your Claude: {url}  "
              "Then text me the code it shows.")
AGAIN = "That code didn't work. Here's a fresh link; approve and text me the new code: {url}"
ANSI = re.compile(rb"\x1b\][^\x07]*\x07|\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b[()][0-9A-Za-z]")
CODE = re.compile(r"[A-Za-z0-9_-]{20,}#[A-Za-z0-9_-]{20,}")
OSC_LINK = re.compile(rb"\x1b\]8;[^;]*;(https://[^\x07\x1b]+)(?:\x07|\x1b\\)")


def log(msg):
    print(time.strftime("%H:%M:%S"), "login-watch:", msg, file=sys.stderr, flush=True)


def linq(method, path, body=None):
    cfg = json.loads((Path.home() / ".linq" / "config.json").read_text())
    req = urllib.request.Request(LINQ_API + path, method=method,
                                 data=json.dumps(body).encode() if body is not None else None,
                                 headers={"Authorization": "Bearer " + cfg["profiles"][cfg.get("profile") or "default"]["token"],
                                          "Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=30) as r:
        return json.loads(r.read() or b"{}")


def owner_chat():
    """The 1:1 chat with OWNER_PHONE; waits until the owner has texted the line. A stranger's chat on the same
    line never gets a login link."""
    owner = os.environ["OWNER_PHONE"]
    while True:
        try:
            for c in linq("GET", "/chats").get("chats") or []:
                if not c.get("is_group") and any(h.get("handle") == owner and not h.get("is_me")
                                                 for h in c.get("handles") or []):
                    return c["id"]
            log(f"waiting for the owner ({owner}) to text the line")
        except OSError as e:
            log(f"chat list failed ({e})")
        time.sleep(10)


def messages(chat):
    return [{"id": m["id"], "inbound": not m.get("is_from_me"),
             "body": " ".join(p.get("value") or "" for p in m.get("parts") or [] if p.get("type") == "text"),
             "at": m.get("sent_at") or m.get("created_at") or ""}
            for m in linq("GET", f"/chats/{chat}/messages").get("messages") or []]


def text(chat, body):
    linq("POST", f"/chats/{chat}/messages",
         {"message": {"parts": [{"type": "text", "value": body}], "idempotency_key": os.urandom(16).hex()}})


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


def wait_for_code(chat, seen):
    """The owner's newest text after the link that holds a Claude code (Claude shows it as CODE#STATE). Any other
    text, like a "hi", is not a code."""
    end = time.time() + CODE_WAIT
    while time.time() < end:
        time.sleep(5)
        try:
            new = [m for m in messages(chat) if m["inbound"] and m["id"] not in seen]
        except OSError as e:
            log(f"chat read failed ({e})")
            continue
        for m in sorted(new, key=lambda m: m["at"], reverse=True):
            found = CODE.search(m["body"])
            if found:
                return found.group(0)
    return None


def relogin(chat):
    for attempt in range(ATTEMPTS):
        pid, fd, url = start()
        try:
            seen = {m["id"] for m in messages(chat)}
            text(chat, (AGAIN if attempt else LOGGED_OUT).format(url=url))
            log(f"link texted (attempt {attempt + 1})")
            code = wait_for_code(chat, seen)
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
            text(chat, "Logged in. I'm ready.")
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
    """True only when Anthropic answers 401 to the saved access token. An expired token or no network proves
    nothing: Claude Code refreshes the token on its next call."""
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
    if sys.argv[1:] == ["--chat"]:
        print(owner_chat())
        return
    log(f"watching Claude's login every {EVERY} s")
    while True:
        why = problem()
        if why:
            log(f"{why}: texting the owner a login link")
            try:
                log("logged in" if relogin(owner_chat()) else "not logged in yet; checking again")
            except (OSError, RuntimeError) as e:
                log(f"login by text failed ({e}); checking again")
        time.sleep(EVERY)


if __name__ == "__main__":
    main()
