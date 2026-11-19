# Codex socket-only follow-up

2026-11-18 · Codex CLI 0.170.0 · macOS arm64 · branch `chunk-1-spike`.

Later result: the separately authorized
[bare launch with per-turn settings succeeded](codex-per-turn-findings.md).
The launch-specific blocker recorded here remains reproducible evidence.

**Blocked:** the exact requested launch, `codex --approve-for-me`, runs in
embedded mode on this machine even with no `-c`. Its visible thread is not
loaded in the shared daemon. Consequently, neither the role nor the ticket
was sent, and socket-based turn completion was not exercised. Starting or
resuming a different daemon thread would not satisfy visible-thread delivery.

The process argv confirms there were no other flags. F2 exposed the same
generic configuration-override warning as the original spike. `/status`
confirmed “Workspace (Approve for me)” and supplied the visible session ID.
A separate WebSocket client initialized on the shared control socket and
paged `thread/loaded/list`: that exact ID was absent.

To isolate the flag, one additional **diagnostic-only** process ran bare
`codex` in a second empty scratch directory. Its thread appeared in the same
daemon immediately. No prompt, role, ticket, or file-edit request was sent to
that process. This comparison supports `--approve-for-me` as an additional
embedded-mode trigger in this build; it does not establish the internal code
path that expands the flag. The warning's list of flags is incomplete for
this observed case.

Both processes used the same inherited configuration and the same scratch
tmux server. No global settings were edited, no notify override or observer
hook was installed, and no `kitchen` command or `ck-*` server was used. The
only pane input was F2, Escape, and `/status`; none delivered agent work.
The scratch server was killed and both process exits were verified.

The deviation from the requested experiment was the bare-Codex diagnostic.
The requested role/ticket round trip remains blocked by the launch behavior.
A possible next experiment would launch bare Codex and set approval review
through the thread protocol, but that is a different mechanism and was not
attempted here. The prior idea of merely moving notify into a per-cook config
does not resolve the newly observed `--approve-for-me` trigger by itself.

## Recorded evidence

The following output was collected from this run. Account details from
`/status` are excluded; only the listed diagnostic fields are retained.

### Actual launch arguments
```sh
ps -p 98742,99606 -o pid,ppid,command
```
```text
  PID  PPID COMMAND
98742 98741 codex --approve-for-me
99606 98741 codex
```

### Visible startup warning (excerpt)
```sh
tmux -S ~/.kitchen-poc/codex-socket-spike/tmux.sock capture-pane -pt spike:codex
```
```text
  Running without the shared background server: command-line configuration overrides (-c, --enable, --disable, or --search) requires
  embedded mode.
```

### Visible session identity (selected /status fields)
```sh
tmux -S ~/.kitchen-poc/codex-socket-spike/tmux.sock capture-pane -pt spike:codex
```
```text
  Model:               GPT-6.2-Sol (reasoning low, summaries auto)
  Directory:           ~/.kitchen-poc/codex-socket-spike/work
  Permissions:         Workspace (Approve for me)
  Session:             01a1f17e-0243-7583-b5cd-ea713412cdd9
```

### Shared socket membership
```sh
uv run --with websockets python ~/.kitchen-poc/codex-socket-spike/discover.py
```
```jsonl
{"id": 1, "result": {"userAgent": "codex-tui/0.170.0 (Mac OS 27.2.1; arm64) rex/0.1.0-preview.21 (kitchen-socket-spike; 0)", "codexHome": "/Users/plucas/.codex", "platformFamily": "unix", "platformOs": "macos"}}
{"loaded_count": 2, "approve_for_me_thread_loaded": false, "scratch_threads": [{"id": "01a1f17e-d15b-7011-aa32-664717ab84b2", "cwd": "/Users/plucas/.kitchen-poc/codex-socket-spike/control", "status": {"type": "idle"}, "path": "/Users/plucas/.codex/sessions/2026/11/18/rollout-2026-11-18T17-49-42-01a1f17e-d15b-7011-aa32-664717ab84b2.jsonl"}]}
```

### Read-only socket probe source
```sh
cat ~/.kitchen-poc/codex-socket-spike/discover.py
```
```python
import asyncio,json
from pathlib import Path
from websockets.asyncio.client import unix_connect
async def main():
 root=Path(__file__).parent
 async with unix_connect(str(Path.home()/".codex/app-server-control/app-server-control.sock")) as ws:
  async def rpc(i,m,p):
   await ws.send(json.dumps({"id":i,"method":m,"params":p}))
   while True:
    d=json.loads(await ws.recv())
    if d.get("id")==i:return d
  print(json.dumps(await rpc(1,"initialize",{"clientInfo":{"name":"kitchen-socket-spike","version":"0"}})))
  await ws.send(json.dumps({"method":"initialized","params":{}}))
  cursor=None;ids=[]
  while True:
   d=await rpc(2,"thread/loaded/list",{"cursor":cursor});ids+=d["result"]["data"];cursor=d["result"].get("nextCursor")
   if not cursor:break
  found=[]
  for tid in ids:
   d=await rpc(3,"thread/read",{"threadId":tid,"includeTurns":False})
   t=d.get("result",{}).get("thread",{})
   if t.get("cwd") in [str(root/"work"),str(root/"control")]:
    found.append({k:t.get(k) for k in ["id","cwd","status","path"]})
  print(json.dumps({"loaded_count":len(ids),"approve_for_me_thread_loaded":"01a1f17e-0243-7583-b5cd-ea713412cdd9" in ids,"scratch_threads":found}))
  (root/"discovery.json").write_text(json.dumps(found,indent=2))
asyncio.run(main())
```

### Cleanup
```sh
tmux -S ~/.kitchen-poc/codex-socket-spike/tmux.sock kill-server
tmux -S ~/.kitchen-poc/codex-socket-spike/tmux.sock list-sessions
# Compare config SHA-256 with the pre-launch snapshot; then check process exit.
```
```text
kill-server exit=0
list-sessions exit=1
no server running on /Users/plucas/.kitchen-poc/codex-socket-spike/tmux.sock
Global Codex config SHA-256 unchanged: True
$ ps -p 98742,99606 -o pid,command
  PID COMMAND
exit=1
```
