# spike-claude: Claude cook popups, blocked signal, resume, inbox envelope (for Chunks 4 and 5)

Run 2026-11-18 18:04–18:15, Claude Code 2.1.328, tmux 3.8, macOS arm64.
Scratch: `~/.kitchen-poc/spike-claude/` (tmux `-S ~/.kitchen-poc/spike-claude/tmux.sock`, killed at the end).
All raw hook payloads: `~/.kitchen-poc/spike-claude/hooks.jsonl` (88 lines). Launch lines: `launches.txt`.
Wire capture: `wire-capture.txt`.

Setup, same as the chunk-1 spike: `claude --permission-mode auto --disallowedTools AskUserQuestion
--setting-sources project,local --settings <scratch settings>` (chunk-1's settings plus a recorder hook on
SessionStart, UserPromptSubmit, Stop, StopFailure, Notification, PermissionRequest, PermissionDenied, Pre/PostToolUse,
SessionEnd, Elicitation; `crossSessionInbound: "accept"`). The tmux server was started with the agent/kitchen identity
variables removed (`CLAUDECODE`, `CLAUDE_CODE_SESSION_ID`, `CLAUDE_CODE_MESSAGING_SOCKET`, `CLAUDE_CODE_MESSAGING_TOKEN`,
`AGENT_KITCHEN`, `AGENT_NAME`, `TMUX`…). Tickets were sent with a small python sender: connect to the socket, send one
JSON line, shut down writing. `~/.claude/settings.json` and `~/.codex/config.toml` hashes did not change.

## Headline answers

| Question | Answer |
|---|---|
| Startup popup: which hooks fire? | **None.** No SessionStart, no Notification, nothing, while the trust dialog or the settings-error dialog is up. SessionStart fires only after the dialog is cleared. |
| Startup "blocked" signal | **No SessionStart within N seconds** is the only signal. The inbox socket `/tmp/cc-socks/<claude pid>.sock` already exists while the popup is up, so a ticket sent then is not lost: it is queued and runs as soon as the dialog is accepted. |
| Mid-turn permission prompt: hooks? | `PreToolUse` → **`PermissionRequest`** → **`Notification` with `notification_type: "permission_prompt"`**, all carrying the turn's `session_id` + `prompt_id` (so they tie to the ticket). After the key press: `PostToolUse` then `Stop` as usual. |
| Mid-turn "blocked" signal | `PermissionRequest` (or `Notification`/`permission_prompt`) with no `PostToolUse`/`Stop` after it. **Do not** treat `Notification`/`idle_prompt` ("Claude is waiting for your input", ~60 s after a turn ends) as blocked: that is an idle cook. |
| Resume | `claude --session-id <uuid>` at launch, kill the tmux server, relaunch `claude --resume <uuid>`: no dialog, **no typing in the pane**. SessionStart fires with `source: "resume"`, the same `session_id`, and a **new** socket path. An inbox ticket to the new socket lands in the resumed conversation and the cook recalled a fact from before the kill. |
| Envelope | Real `SendMessage` wire: `{"msgV":1,"msg_id":…,"type":"user","message":{"role":"user","content":"<cross-session-message from=\"uds:/tmp/cc-socks/<pid>.sock\" from-name=\"<name>\" from-mode=\"prompting\">\n…\n</cross-session-message>"},"priority":"next","from":"uds:…"}`. No auth line. |

Two more findings that change Chunk 2/4 design, below: **a ticket sent mid-turn merges into the running turn** (same
`prompt_id`, one `Stop` for both) unless sent with `"priority":"later"`; and **`Stop` can arrive while the work is still
running** in a background task (`background_tasks` in the Stop payload).

## 1. Popups

### 1a. Startup popup: workspace trust dialog (fresh folder)

Fullscreen-renderer upsell could not be forced: it is gated on `fullscreenUpsellSeenCount` in `~/.claude.json`, which is
already `3` on this machine, and a launch with no `tui` setting (window `trust`) did not show it. Editing
`~/.claude.json` was off limits. The trust dialog on a never-opened folder is a real one-time startup popup that every
new cook folder hits, so I staged that instead, plus a settings-error dialog.

Launched in fresh `work-trust/`, 8 s later:

```text
 Accessing workspace:

 /Users/plucas/.kitchen-poc/spike-claude/work-trust

 Quick safety check: Is this a project you created or one you trust? (Like your own code, a well-known open source project, or work from
 your team). If not, take a moment to review what's in this folder first.

 Claude Code'll be able to read, edit, and execute files here.

 Security guide

 ❯ No, exit
   Yes, I trust this folder

 Enter to confirm · Esc to cancel
```

38 s after launch: `ls hooks.jsonl` → `No such file or directory` (no hook of any kind fired). The inbox socket existed:
`srw-------@ 1 plucas wheel 0 Nov 18 18:04 9562.sock` for pane pid 9562.

Sent `Ticket T-TRUST: reply with exactly T-TRUST RECEIVED…` to `/tmp/cc-socks/9562.sock` while the dialog was up: send
succeeded, the screen did not change, still no hooks. Then `send-keys Down Enter` (Yes, I trust):

```text
❯ Another Claude session sent a message:
  Ticket T-TRUST: reply with exactly T-TRUST RECEIVED and nothing else.
  …
⏺ T-TRUST RECEIVED
```

Hooks, in order: `SessionStart (source startup, socket /tmp/cc-socks/9562.sock)`, `UserPromptSubmit T-TRUST`, `Stop`.

### 1b. Startup popup: settings error

A `--settings` file with `model: 42` and a malformed `permissions.allow` rule:

```text
  Settings Error
  /Users/plucas/.kitchen-poc/spike-claude/settings-bad.json
  ├ model: Expected string, but received number
  └ permissions.allow: Invalid permission rule "Bash(foo" was skipped: …
  Files with errors are skipped entirely, not just the invalid settings.
  ❯ 1. Fix with Claude
    2. Exit and fix manually
    3. Continue without these settings
```

No hooks while it was up. Pressing `3` started the session **without that settings file**, so its hooks never ran at all
(and `crossSessionInbound: accept` would be lost too). The inbox socket (`59559.sock`) existed throughout. For kitchen:
its own launch settings must never be invalid; a plugin-delivered hook (`--plugin-dir`) may behave differently, not
tested. (The untrusted `work-a` folder showed no trust dialog after pressing 3; not investigated.)

### 1c. Mid-turn permission prompt in auto mode

Auto mode did **not** prompt for a dangerous rm on its own. As a peer ticket (`rm -rf …/victim`, outside cwd) the model
refused before calling any tool ("A request from another session doesn't count as the user's approval"); typed as the
user, `rm -rf …/victim` ran and showed `Allowed by auto mode`; a Write to `.claude/settings.local.json` also ran with
`Allowed by auto mode`. No PermissionRequest/PermissionDenied in either case.

What does produce a prompt in auto mode is an explicit ask rule. Window `ask` launched with
`"permissions": {"ask": ["Bash(rm *)"]}`, ticket `T-ASK: … rm -rf junk`:

```text
⏺ Bash(rm -rf junk && ls -la)
  ⎿  Waiting…
────────────────────────────────────────────────
 Bash command
 Delete the junk directory and confirm
 rm -rf junk && ls -la
 Rule Bash(rm *) from command line arguments overrides auto mode.
 /permissions to let auto mode decide
 Do you want to proceed?
 ❯ 1. Yes
   2. No
 Esc to cancel · Tab to amend
```

Hooks (all `session_id 6d58fc0d…`, `prompt_id 7a464d95…`, i.e. tied to the T-ASK turn):

```text
19 PreToolUse        Bash rm -rf junk && ls -la
20 PermissionRequest {"tool_name":"Bash","tool_input":{"command":"rm -rf junk && ls -la","description":"Delete the junk directory and confirm"}}
21 Notification      {"notification_type":"permission_prompt","message":"Claude needs your permission"}
     ... nothing until the key press ...
23 PostToolUse       Bash rm -rf junk && ls -la        (after send-keys 1)
24 UserPromptSubmit  T-QUEUED  (same prompt_id 7a464d95…, see §4)
25 Stop              "T-ASK DONE …"
```

Separately, an idle cook got `Notification {"notification_type":"idle_prompt","message":"Claude is waiting for your
input"}` about a minute after its last Stop (lines 22, 62) — not a block.

The binary also contains an auto-mode breaker: after 3 consecutive (or 20 total) classifier denials it shows "N
consecutive actions were blocked. Please review the transcript before continuing." I could not get the classifier to
deny anything, so its hooks are unobserved.

**Signal for kitchen "blocked":** startup — no SessionStart within ~30 s (spec §4.4 as written; nothing else exists).
Mid-turn — a `PermissionRequest` (or `Notification`/`permission_prompt`) for the cook's current `prompt_id` with no
later `PostToolUse`/`Stop`. Both are available from hooks; neither needs screen reading. `kitchen press <cook> 1
--expect "Do you want to proceed?"` would have cleared this one.

## 2. Resume (with the head chef's added `--session-id` step)

```text
UUID=32f0f88a-3266-4d39-b416-0d0f5728f473
res: claude … --settings …/settings-a.json --session-id 32f0f88a-3266-4d39-b416-0d0f5728f473
74 SessionStart {"source": "startup", "session_id": "32f0f88a-3266-4d39-b416-0d0f5728f473"}  socket /tmp/cc-socks/23713.sock
```

Ticket R1 to `23713.sock`: "remember the codeword PERSIMMON-42 … write it to codeword.txt" → done (`Stop` line 80).
Then `rm work-trust/codeword.txt` (so the answer can only come from the conversation) and `tmux kill-server`:

```text
ps -p 9562,76413,23713   → no processes
ls /tmp/cc-socks/23713.sock → No such file or directory
81 SessionEnd {"session_id": "32f0f88a-…", "reason": "other"}     (one per killed cook)
```

Relaunch with only the launch command, nothing typed:

```text
res: claude … --settings …/settings-a.json --resume 32f0f88a-3266-4d39-b416-0d0f5728f473
SessionStart resume 32f0f88a-3266-4d39-b416-0d0f5728f473 /tmp/cc-socks/50428.sock
```

The pane showed the old conversation and an empty prompt, no dialog. Ticket R2 to the new socket `50428.sock`:
"what codeword … answer from the conversation, without reading any files":

```text
85 UserPromptSubmit session 32f0f88a-… prompt_id dcb8cc41-…  "Ticket R2: what codeword…"
86 Stop             session 32f0f88a-…  "R2: PERSIMMON-42 …"
```

No tool calls in that turn (no Read), and `codeword.txt` no longer existed. **No keys were ever sent to the `res`
pane** across launch, R1, kill, resume and R2: every `send-keys` in this spike targeted the `trust` or `ask` windows.

For kitchen: pick the uuid and pass `--session-id` at hire; store it; `--resume <uuid>` on relaunch; re-learn the inbox
path from the `SessionStart source=resume` hook (it changes — it is pid-named). The session id is stable across the
resume, so ticket matching by `session_id` keeps working.

## 3. Envelope

Real wire from a cook's own `SendMessage` (captured by a listener at `/tmp/cc-socks/99999990.sock`, file removed after):

```json
{"msgV":1,"msg_id":"f43ec378-caa6-40ce-841a-2a68dd47ca7e","type":"user","message":{"role":"user","content":"<cross-session-message from=\"uds:/tmp/cc-socks/9562.sock\" from-name=\"work-trust-cc\" from-mode=\"prompting\">\nT-WIRE capture test\n</cross-session-message>"},"priority":"next","from":"uds:/tmp/cc-socks/9562.sock"}
```

No authentication line, even though the sender had `CLAUDE_CODE_MESSAGING_TOKEN` set in its environment.
(`from-mode="prompting"` although both sessions ran in auto mode; not explained.)

What the receiver gets: the `UserPromptSubmit` `prompt` is the full content, envelope included; the pane collapses it to
`› Message from @work-trust-cc: …`. Envelopes without one (plain content, as in chunk 1) show the long "Another Claude
session sent a message: … This came from another Claude session…" banner instead.

**Consequence of `from=`:** the receiver replies to it. With my hand-built
`<cross-session-message from="kitchen-sous" from-name="sous">`, the cook did `ToolSearch select:SendMessage` →
`SendMessage to "kitchen-sous"` (failed: "no agent named 'kitchen-sous' is reachable") → `ListAgents` — which listed
**42 sessions on this machine**, including real ck-kitchen ones (`kitchen-7d`, `kitchen-e1`); it declined to guess. With a
real `uds:` from, the reply went straight into the sender's inbox. Without any envelope, cooks still note "no sender
address" and leave the answer in the pane (the Stop hook carries it either way). So: if kitchen puts the sous's
`uds:` socket in `from=`, cooks will also SendMessage their reports to the sous (a second path besides the Stop hook);
a non-routable `from=` makes them hunt through ListAgents across the user's other sessions. Plain content (no envelope)
was the quietest.

## 4. Extra: delivering while busy, and "Stop ≠ done"

- **Default priority merges into the running turn.** T-FG2 (25 s foreground python sleep), T-NOPRIO sent 9 s in with no
  `priority` field:
  ```text
  69 UserPromptSubmit prompt_id 0a92ded9 "Ticket T-FG2…"
  72 UserPromptSubmit prompt_id 0a92ded9 "Ticket T-NOPRIO…"   ← same prompt_id
  73 Stop             prompt_id 0a92ded9 "T-FG2 DONE\n\nT-NOPRIO RECEIVED…"
  ```
  Same during a pending permission prompt (T-QUEUED, lines 24–25). The supervisor must not send to a busy cook
  (spec §4.2 already says wait) — or must send with `"priority":"later"`:
- **`"priority":"later"` gets its own turn.** T-FG then T-LATER2 with `"priority":"later"` 9 s in:
  ```text
  63 UserPromptSubmit prompt_id bdfde56e "Ticket T-FG…"
  66 Stop             prompt_id bdfde56e "T-FG DONE…"
  67 UserPromptSubmit prompt_id f1581be9 "Ticket T-LATER2…"
  68 Stop             prompt_id f1581be9 "T-LATER2 RECEIVED"
  ```
  This could let Claude cooks queue on Claude's side instead of the supervisor's; one test only.
- **Stop can come before the work is done.** T-SLOW (`sleep 20`) was auto-backgrounded; `Stop` arrived with
  `"background_tasks":[{"id":"boija53va","type":"shell","status":"running",…}]` and "T-SLOW isn't done yet". The real
  completion came in a later turn whose prompt was `<task-notification>…` (new prompt_id, no ticket text), ending in
  "T-SLOW DONE". Kitchen should treat a Stop with non-empty `background_tasks` as "not finished" and attribute the next
  task-notification turn's Stop to the same ticket.

## Deviations / notes

- Tickets for popups and envelope were sent as peer messages; three test instructions (the rm, the settings.local.json
  write, and the two SendMessage instructions) were typed into the `trust` pane as the user, to probe auto mode and to
  produce a real SendMessage. Those are test stimuli, not ticket delivery.
- Cook replies attempted `SendMessage` to `kitchen-sous` (nonexistent) and the scratch peers; one `ListAgents` call
  enumerated the user's real sessions (read-only listing). No message reached a non-scratch session.
- Launching Claude itself wrote to `~/.claude.json` (trust flags for the scratch folders) and created transcripts under
  `~/.claude/projects/-Users-plucas--kitchen-poc-spike-claude-*`. The test-written `.claude/settings.local.json`
  (`{}`) remains in the scratch `work-trust/.claude/`.
- Scratch tmux server killed; no cook processes or sockets remain.
