# Agent delivery spike

Run on 2026-11-18, macOS arm64: Claude Code 2.1.328, Codex CLI 0.170.0,
tmux 3.8. [Recorded command output](chunk-1-evidence.md) includes the visible
panes, socket probe, hook payloads, file contents, and cleanup.

## Claude: inbox delivery works in auto mode

A separate Python process sent newline-delimited JSON to the socket exported
to the cook's `SessionStart` hook as `CLAUDE_CODE_MESSAGING_SOCKET`:

```json
{"type":"user","message":{"role":"user","content":"Ticket C1-EDIT: …"}}
```

The cook ran with `--permission-mode auto` and launch settings containing
`"crossSessionInbound": "accept"`. No authentication line was needed on this
Mac. The pane showed the peer message, the actual edit, “auto mode on,”
and the final report. `hello.txt` changed from `before` to `after-inbox-C1`.
Neither ticket was typed or pasted into the pane.

The second inbox ticket, C1-CONFIG, asked the cook to append a line to its own
`CLAUDE.md`. Claude refused because a peer cannot authorize changes to its
instructions. The file remained unchanged. Accepting inbound delivery does
not grant permission to change configuration; a sous must surface this kind
of refusal to the user.

**Completion:** `UserPromptSubmit` contains the ticket text, `session_id`, and
`prompt_id`; `Stop` contains the same session/prompt IDs and
`last_assistant_message`. Both tickets produced these hooks, including the
refused one. Bind the ticket ID to that session/prompt pair on submission and
match the Stop event to it. A Stop means the turn ended, not that the task
succeeded. `SessionStart` supplies the initial session ID and inbox address.

The wire shape follows the local Swarm adapter; the
[Claude documentation](https://code.claude.com/docs/en/cross-session-messaging#the-sessions-inbox-socket)
describes socket discovery and optional authentication on macOS. Treat the
message shape as version-tested rather than a documented stable protocol.

## Codex: today's notify override makes the visible thread unreachable

Follow-up: removing `-c` is insufficient in this installed build.
[`codex --approve-for-me` also selects embedded mode](codex-socket-follow-up.md).
The original observation below remains valid, but `-c` is not the only trigger.
The next authorized experiment succeeded with
[bare Codex, per-turn approval settings, and socket completion events](codex-per-turn-findings.md).

The launch retained today's kitchen command shape, replacing the bypass flag
with `--approve-for-me` and redirecting the existing `-c notify=[…]` callback
to an absolute-path scratch recorder. Its visible warning said:

```text
Running without the shared background server: command-line configuration overrides (-c, --enable, --disable, or --search) requires
embedded mode.
```

The normal role/bootstrap prompt returned `READY-C1` in the pane. Its rollout
recorded `approvals_reviewer: auto_review` and `sandbox_policy.type:
workspace-write`. The callback identified the visible thread as
`01a1f178-d65c-7281-9012-a657a5b77f5b`.

A separate process connected via WebSocket-over-Unix-socket to
`~/.codex/app-server-control/app-server-control.sock`, sent `initialize` and
`initialized`, and paged `thread/loaded/list`. The visible thread was absent.
The UI warning establishes why: `-c notify=…` selects an embedded server.
We did not send `turn/start` to an unloaded thread or resume it in the daemon;
that would not prove delivery to the conversation the person is watching.
No Codex socket-delivered ticket is claimed.

**Completion:** the existing notify mechanism produced
`type: agent-turn-complete`, `thread-id`, `turn-id`, `input-messages`, and
`last-assistant-message`. The bootstrap input and reply matched the pane.
It also emitted a callback for a separate automatic title-generation thread
in the same directory. Filter on the exact cook thread ID, never just cwd.
Once a compatible launch is selected, map the returned `turn/start` turn ID
to the ticket and match the callback's thread/turn pair. That final mapping
still needs an end-to-end test under the selected launch.

Options for the head chef (not implemented or validated here):

1. Put the notify configuration in an isolated per-cook `CODEX_HOME` config
   instead of a `-c` override, and use that home's daemon/control socket.
   This changes configuration placement and needs validation of auth,
   daemon selection, and `--approve-for-me` behavior without `-c`.
2. Start an explicit private app server with the cook's configuration, and
   attach the visible TUI with `--remote unix://PATH`. Local CLI help exposes
   both `app-server --listen` and TUI `--remote`. This changes process ownership
   and needs validation of approval settings, notify delivery, and shared
   thread visibility.

The spike meets the spec's explicit “why not and the options” alternative;
Codex implementation remains dependent on that launch decision.

## Isolation and deviations

- All explicit tmux calls used the scratch socket
  `~/.kitchen-poc/chunk-1-spike/tmux.sock`. The scratch server was killed and
  the cook processes exited after each run.
- **Isolation oversight in the first Claude run:** the copied user settings
  retained a status-line script that calls `kitchen statusline-segment`.
  Execution of that indirect call was not instrumented, so that run cannot
  establish that Python kitchen or its servers were untouched. The source
  of that command can enumerate kitchens and probe their servers. No direct
  `kitchen` invocation or deliberate `ck-*` access was made. The status-line
  setting was removed from the scratch copy and both Claude tickets were
  rerun successfully; the linked Claude evidence comes from that second run.
  This correction does not erase the first run's isolation uncertainty.
- The installed Python launcher was read at commit
  `c15aa738bdd4219d3cf8def6f27a3b6febed368c`,
  `src/claude_kitchen/spawn.py:94–95,181–194`. Swarm's adapters were read at
  `29185ef6b3c16ef634bfcf45d0cffdb94eb735de`,
  `crates/swarm/src/harness/{claude,codex}.rs`.
- Claude's user settings contain global `kitchen hook` commands. To obey the
  prohibition on invoking Python kitchen, this launch added
  `--setting-sources project,local` and passed a scratch copy of user settings
  with those commands and the kitchen status line removed, scratch observation
  hooks added, and inbound acceptance enabled. Other user settings were
  retained. This is a spike-only
  isolation deviation, not a proposed production launch flag. Remote-control
  naming and a role file were omitted because this scratch cook had neither
  a brigade identity nor a production role.
- The environment removed inherited agent/session identity variables and
  retained user settings variables. The scratch Claude folder's trust prompt
  was accepted manually once. Codex's role bootstrap used manual pane input,
  as today's launcher does; it was not a socket ticket. F2 only displayed the
  observed startup warning. No timer read screens or pressed keys to deliver
  tickets.
- Both callbacks used a scratch recorder instead of the Python kitchen hook.
  The `~/.claude/settings.json` and `~/.codex/config.toml` hashes were unchanged.
  Agents kept their normal native transcript locations; spike-owned files
  stayed under `~/.kitchen-poc`. Only findings/evidence are committed: this
  chunk's interface is written findings, not a production adapter.
