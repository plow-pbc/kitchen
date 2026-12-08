"""Keeps Claude Code logged in on a Kitchen box by text, in the agent's Plow home chat: see README.md.
Codes are typed into `claude` only: never logged."""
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
LOGGED_OUT = ("A subscription is needed to run Claude code.  Click here to connect your your Claude: {url}  "
              "Then text me the code it shows.")
AGAIN = "That code didn't work. Here's a fresh link; approve and text me the new code: {url}"
ANSI = re.compile(rb"\x1b\][^\x07]*\x07|\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b[()][0-9A-Za-z]")
CODE = re.compile(r"[A-Za-z0-9_-]{20,}#[A-Za-z0-9_-]{20,}")
OSC_LINK = re.compile(rb"\x1b\]8;[^;]*;(https://[^\x07\x1b]+)(?:\x07|\x1b\\)")


def log(msg):
    print(time.strftime("%H:%M:%S"), "login-watch:", msg, file=sys.stderr, flush=True)


class OutcomeUnknown(OSError):
    """plow could not tell whether a send reached Plow: the message may have gone."""


def error_code(stderr):
    """The `error.code` of plow's JSON error, if it printed one."""
    try:
        return json.loads(stderr)["error"]["code"]
    except (ValueError, KeyError, TypeError):
        return None


def plow(*args):
    """A `plow` command's JSON answer; any failure is an OSError, as a network error would be."""
    try:
        ran = subprocess.run(["plow", *args], capture_output=True, text=True, timeout=90)
    except subprocess.TimeoutExpired as e:
        raise OSError(f"plow {args[0]} {args[1]} timed out") from e
    if ran.returncode == 5 and error_code(ran.stderr) == "outcome_unknown":
        raise OutcomeUnknown(f"plow {args[0]} {args[1]}: outcome unknown")
    if ran.returncode:
        raise OSError(f"plow {args[0]} {args[1]} failed: {ran.stdout.strip() or ran.stderr.strip()}")
    try:
        return json.loads(ran.stdout)
    except ValueError as e:
        raise OSError(f"plow {args[0]} {args[1]} answered no JSON") from e


def me():
    """Plow's identity of this agent; the VM's proxy at PLOW_API_BASE adds its credential."""
    req = urllib.request.Request(os.environ["PLOW_API_BASE"].rstrip("/") + "/v1/agents/me",
                                 headers={"Authorization": "Bearer proxied", "Accept": "application/json"})
    with urllib.request.urlopen(req, timeout=30) as r:
        return json.loads(r.read())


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
            ident = me()
            line = (ident.get("line") or {}).get("uid")
            for c in ident.get("chats") or []:
                if is_home(c, line):
                    return c["uid"]
            log("waiting for the owner to text the agent's line")
        except (OSError, ValueError) as e:
            log(f"agent lookup failed ({e})")
        time.sleep(10)


def messages(chat):
    return [{"id": m["uid"],
             "from_owner": m.get("direction") == "inbound" and (m.get("sender") or {}).get("type") == "member"
             and (m.get("sender") or {}).get("role") == "owner",
             "body": m.get("body") or "", "at": m.get("created_at") or ""}
            for m in plow("chat", "read", chat, "--limit", "5").get("messages") or []]


def text(chat, body):
    plow("chat", "send", chat, body)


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
    """The owner's newest code-shaped text (CODE#STATE) after the link; a "hi" is not a code."""
    end = time.time() + CODE_WAIT
    while time.time() < end:
        time.sleep(3)
        try:
            new = [m for m in messages(chat) if m["from_owner"] and m["id"] not in seen]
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
            try:
                text(chat, (AGAIN if attempt else LOGGED_OUT).format(url=url))
                log(f"link texted (attempt {attempt + 1})")
            except OutcomeUnknown:
                log(f"link may have been texted (attempt {attempt + 1}); waiting for a code")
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
    while True:
        why = problem()
        if why:
            log(f"{why}: texting the owner a login link")
            try:
                log("logged in" if relogin(home_chat()) else "not logged in yet; checking again")
            except (OSError, RuntimeError) as e:
                log(f"login by text failed ({e}); checking again")
        time.sleep(EVERY)


if __name__ == "__main__":
    main()
