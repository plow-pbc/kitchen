# Bare Codex with per-turn approval settings

2026-11-18 · Codex CLI 0.170.0 · macOS arm64.

**Succeeded:** bare `codex` stayed on the shared daemon. A separate socket
client sent the standing role and then ticket C2-EDIT through `turn/start`
into the thread visible in tmux. The cook replied `READY-SOCKET`, edited
`hello.txt` from `before` to `after-codex-socket`, read it back, and reported
`C2-EDIT DONE`. Both turns completed through socket events, without consuming
notify callbacks. [Recorded output](codex-per-turn-evidence.md).

## Delivery and settings

The installed CLI's generated `TurnStartParams` schema accepts these fields.
Both requests included them, matching the earlier `--approve-for-me` run:

```json
{
  "approvalPolicy": "on-request",
  "approvalsReviewer": "auto_review",
  "sandboxPolicy": {
    "type": "workspaceWrite",
    "networkAccess": false,
    "excludeTmpdirEnvVar": false,
    "excludeSlashTmp": false,
    "writableRoots": []
  }
}
```

The server accepted both requests. The live `thread/resume` response and both
persisted turn contexts confirmed the approval policy, automatic reviewer,
and workspace-write sandbox. These overrides are sticky for subsequent turns
according to the schema; the experiment supplied them explicitly on each turn.
The file edit required no escalation, so this proves the effective settings,
not an actual automatic approval decision.

The connection used WebSocket over
`~/.codex/app-server-control/app-server-control.sock`, with `initialize`
(`capabilities.experimentalApi: true`) followed by `initialized`. It paged
`thread/loaded/list` and used metadata-only `thread/read` to select the unique
loaded thread whose cwd was this run's scratch directory. No thread was
created or resumed from another session's history.

## Subscription and completion

The initial attempt to subscribe with `thread/resume` before any turn failed
with `-32600: no rollout found for thread id …`, even though the TUI thread
was loaded. It had not persisted a rollout yet. No role or task had been sent
at that point.

The successful sequence was:

1. Send the role using `turn/start` on that already-loaded thread.
2. Immediately call `thread/resume` with the same `threadId` and
   `excludeTurns: true`. This joins the live thread and subscribes the socket;
   it succeeded after the first turn was started.
3. Receive `turn/started`, `item/completed`, thread active/idle status changes,
   and `turn/completed` for the role. Wait for completion before dispatching.
4. Send C2-EDIT through `turn/start` on the same subscribed connection and
   receive its events and completion.

Each `turn/start` response supplies `turn.id`. Bind that to the ticket and
the cook's `threadId`; finish only on matching `turn/completed` with the
expected status. Both observed completions had `status: completed` and
`error: null`. Their `turn.items` summaries included the final assistant
message; `item/completed` also carried that message. Thread idle alone is
not a ticket-completion identifier.

The initial role's subscription necessarily followed `turn/start` in this
run. Both its start and completion events arrived, but this single run does
not rule out a very short first turn finishing before subscription. A future
adapter must account for that bootstrap race using the saved turn state;
this spike did not test reconnects, recovery, interrupted turns, or replay.

## Scope and cleanup

The exact process argv was `codex`, with no launch flags. All explicit tmux
calls used `~/.kitchen-poc/codex-turn-spike/tmux.sock`. Neither role nor ticket
used pane input, and no keys were sent. Screens were captured after socket
completion to verify the user-visible conversation. No `kitchen` command or
`ck-*` server was used.

No hook was installed, no notify configuration was changed, and no callback
was used as evidence of completion. The user's existing notify setting
remained in place; this experiment does not claim the agent suppressed it.
The global Codex config hash was unchanged. The scratch server was killed
and the TUI process exited; the user's shared daemon was left running.

The requested per-turn mechanism was used. The only failed step was the
pre-turn subscription, retained in the evidence. This result resolves the
delivery blocker under the newly authorized launch; the earlier findings
about `-c` and `--approve-for-me` launch flags still apply.
