# Chunk 4: popups and stuck agents

Implemented §4.4 on `chunk-4-popups`, based on `135e40c`. Validated with Claude
Code 2.1.328 and Codex 0.170.0 on macOS. Testing used the scratch kitchen
`~/.kitchen-poc/k4`, a separate Codex home there, and disposable working folders.

## Behavior

- Claude checks in through `SessionStart`. Codex checks in when its visible UI
  marks the bootstrapped thread read (`thread/readState/changed`, `firstUnread:null`).
  Role completion alone no longer releases queued Codex tickets. A socket reconnect
  does not bypass a pending startup check-in.
- After roughly 30 seconds without check-in, the supervisor sends one blocked
  report with the visible screen. It says the agent *may* be at a popup; it does not
  infer a popup type by parsing screen text.
- Claude `PermissionRequest` and `Notification(permission_prompt)` coalesce for
  the current prompt. `PostToolUse` or turn completion clears the block. Idle
  notifications and stale prompt IDs are ignored. Codex server requests use the
  same alert path; the matching `serverRequest/resolved` or turn completion clears
  the block. These alerts do not complete or discard a ticket.
- A brief settling delay allows the dialog to render and suppresses signals
  already followed by progress. The screen is captured once for the alert, saved
  in its report and sent to the sous. Unsupported screen capture is explicit.
- The sous decides whether to press a key or ask the head chef. `press --expect`
  checks only the visible pane; scrollback cannot satisfy it. Single letters and
  digits are now accepted alongside the existing named keys. Pressing a key does
  not itself mark the agent ready.

There is no generic silent-hang detector. Without a native blocked signal, busy
time alone is not classified as stuck. No timer sends keys or reads a screen to
deliver tickets. Full conversation resume remains outside this chunk.

## Startup check-in investigation

The Codex role completes before its UI exists, so it cannot establish UI readiness.
A separate native probe launched `codex resume ID` with `TERM=dumb`, leaving its
startup confirmation visible. No thread check-in event arrived during the eight
second blocked observation window. After accepting the confirmation, the socket
emitted `thread/readState/changed` with `firstUnread:null`.
[Popup](chunk-4/probe-popup.txt), [native events](chunk-4/probe-events.json),
[cleared UI](chunk-4/probe-cleared.txt). The integrated run below then held a real
ticket through the same popup for over 30 seconds and released it on that event.

## Done-when evidence

| Check | Result | Evidence |
| --- | --- | --- |
| Claude startup popup noticed | A real folder-trust dialog remained open, no SessionStart arrived, and the supervisor saved and forwarded its screen. Ticket `55d92693` stayed queued. | [Popup](chunk-4/claude-popup.json), [blocked state and reports](chunk-4/startup-blocked.json) |
| Codex startup popup noticed | The native `TERM=dumb` confirmation remained open. The cook was not ready and ticket `d3385d45` stayed queued despite completed role bootstrap. The sous received its screen. | [Popup](chunk-4/codex-popup.json), [blocked state and reports](chunk-4/startup-blocked.json) |
| Guarded presses clear both | Claude: Down and Enter with the visible trust text. Codex: y and Enter with `Continue anyway?`. Native check-in followed, both tickets completed, and both cooks became ready and idle. | [Successful press responses](chunk-4/startup-presses.json), [cleared state](chunk-4/startup-cleared.json), [Claude pane](chunk-4/claude-cleared.json), [Codex pane](chunk-4/codex-cleared.json) |
| Stale expected text refused | After clearing each dialog, another Enter using its old expected text returned `ERR_KITCHEN STALE_SCREEN`. | [Claude refusal](chunk-4/claude-stale.json), [Codex refusal](chunk-4/codex-stale.json) |
| Sous receives screens | The real Claude sous described the trust, terminal and permission prompts from the reports, then acknowledged them. It was instructed to leave key presses to the test driver. | [Sous pane](chunk-4/sous-pane.txt), [final acknowledged reports](chunk-4/final-status.json) |

Claude initially skipped trust dialogs under `~/.kitchen-poc` and `/private/tmp`:
both ancestors were already trusted. Those first two harmless startup tickets
completed and remain in the record. A new `~/.k4-trust-*` directory produced the
real trust dialog. No global trust settings were edited to force it. A scratch
launcher added `--setting-sources project,local` for that Claude test, matching the
hook spike. Another scratch launcher set `TERM=dumb` for Codex resume. Production
launch flags were not changed for either staging mechanism.

## Mid-turn evidence

Claude's scratch project had a valid `permissions.ask` rule for `Bash(printf *)`.
Ticket `2ba183bf` requested a harmless printf. The supervisor captured the actual
permission dialog while the ticket remained active and busy. A guarded Enter
allowed it; the cook printed `PERMISSION-CLAUDE`, completed its ticket, and cleared
the block. [Blocked state and screen](chunk-4/claude-permission-blocked.json),
[completed state](chunk-4/claude-permission-completed.json).

For Codex's human-prompt path, the test observer sent a manual turn with reviewer
`user`; production role/ticket turns still use `auto_review`. The native server
request produced a screen-bearing blocked report. `kitchen press codex Escape`
with the visible question cancelled it. Native resolution/completion cleared the
block and busy state; the requested scratch file was absent. This was an untracked
manual turn, not a claim of tracked-ticket approval testing.
[Request](chunk-4/codex-permission-request.json),
[blocked state and screen](chunk-4/codex-permission-blocked.json),
[native resolution events](chunk-4/codex-permission-events.jsonl),
[cleared state](chunk-4/codex-permission-cleared.json).

## Automated checks

`just test` passed fmt, clippy with warnings denied, 21 unit tests and 24 integration
tests (45 total). Two live-host unit tests are intentionally excluded from the
normal suite. [Output](chunk-4/checks.txt).

The existing press guard had a real defect: its “screen” included 100 lines of
scrollback. A disposable-host regression put an old popup outside the visible pane
and failed on the old implementation. It passed after restricting non-full capture
to the visible pane. [Red](chunk-4/red-screen.txt), [green](chunk-4/green-screen.txt).
Other tests cover alert coalescing, one snapshot per block, stale-key refusal,
idle/stale hook filtering, progress clearing and preservation of the active ticket.
Existing Codex socket tests now emit the UI read-state check-in before delivery.
`cargo build` passed; `rg -il tmux src` returned only `src/host.rs`.

## Cleanup

Closed the scratch kitchen and probe server, stopped only the scratch Codex daemon
and its updater, removed the temporary authentication copy and external temporary
workspaces. Recorded PIDs exited and scratch sockets were removed. Global Claude
settings and Codex config hashes are unchanged; the user's shared Codex socket
remains present. Native Claude startup did record trust/transcript state for the
test workspace, as in the earlier spike. [Checks](chunk-4/cleanup.json).
