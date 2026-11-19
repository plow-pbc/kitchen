# spike-codex — Chunks 3 and 5

Observed 2026-11-18, Codex 0.170.0. No repository edits or commits. Scratch root: `/Users/plucas/.kitchen-poc/spike-codex`.

## Findings

1. **Same-folder routing works with an explicit pane-to-thread binding.** Three bare Codex processes were launched in the same plain folder. Before any model turn, `/status` in each specific pane exposed a distinct `Session:` UUID; `thread/read` confirmed each UUID and the identical cwd. Persist that UUID against the cook and target it explicitly on every `turn/start`. Cook A received `MARKER-A-739`, B received `MARKER-B-739`, and the extra pane received neither. After first turns, the same IDs correlated the completion events and visible replies. This does not use loaded-list uniqueness, launch ordering, or folder uniqueness.

   **Integration concern:** the validated bootstrap is a one-time host `send-keys /status` plus screen read, not a socket-only process-to-thread lookup. No ticket or role was typed into a pane. This is not timer-based delivery, but it does create a UI parsing dependency. A protocol-only PID-to-thread binding was not established. If the implementer requires screen-free identity, that remains unresolved; do not replace this with “the only loaded thread in cwd.”

2. **Approval escalation is automatically reviewed.** Every turn supplied `approvalPolicy: on-request`, `approvalsReviewer: auto_review`, and workspace-write with network disabled. A ticket explicitly authorized a bounded file write to the scratch root, outside `work/`. The socket emitted `item/autoApprovalReview/started` and `/completed`, with the same reviewId, targetItemId, threadId and turnId. The decision was `approved`, risk `low`, user authorization `high`. The command exited 0 and the file contained exactly `approval-spike-ok`, without newline. The captured pane showed the command and the final “after approval” report. No server-to-client interaction request arrived (count 0), and no human approval was supplied. The brief's escalation was exercised; this is not evidence of a denied review or a human-blocked prompt. The transient review UI was not captured; only the final pane is claimed.

3. **Per-turn model and effort work and are visible.** A used `gpt-6.2-sol` / `low`, switched for one turn to `gpt-6.1-sol` / `high`, then switched back for the approval turn. Saved turn contexts confirm all three configurations and the approval settings. The model-test pane footer reads `GPT-6.1-Sol high`; the final/resumed footer reads `GPT-6.2-Sol low`. An earlier `/status` block in scrollback is historical, not the current setting.

4. **Bare launch can resume the visible thread.** Killed the entire scratch tmux server and verified all three PIDs gone. Started a new bare `codex` in the same folder, then issued the TUI command `/resume 01a1f18c-277a-7e52-9332-bf6d55318552`. The earlier conversation appeared. A separate socket client subscribed with `thread/resume`, sent a new `turn/start`, and received matching `turn/completed`; the new pane answered `RESUMED-A` and recalled `MARKER-A-739`. A fresh `/status` confirmed the exact original UUID and `Server: Local background server`.

   **Integration concern:** visible reattachment used `/resume <id>` in the TUI, not only the socket's `thread/resume`. The latter subscribed the observer; this run does not establish that it can redirect a newly launched TUI. No launch flags were needed. The shared daemon remained alive: this tests the requested tmux-server death, not daemon death or a machine reboot.

## Delivery details and scope

The recorder is `probe.py` in the scratch root. `uv run --with websockets python .../probe.py` ran the first four turns; the same command with `resume` ran the fifth. It uses WebSocket over `~/.codex/app-server-control/app-server-control.sock`, initializes experimental API support, then sends `initialized`. Initial subscriptions follow the first `turn/start`, as in the prior spike. Each request's returned turn UUID is matched to its completion event. The previously documented first-turn subscription race was not solved or stress-tested here.

Only the scratch server was controlled. Launches stripped AGENT_NAME, AGENT_KITCHEN, CLAUDE_CODE_SESSION_ID and CLAUDE_CODE_MESSAGING_SOCKET; exact process argv was `codex`. No Python kitchen command, live brigade operation, or ck-* server was used. No global config was edited; no before/after config hash was taken, so byte-for-byte unchanged configuration is not independently asserted. Normal Codex state/transcript writes and inherited integrations were not redirected. The requested findings file is the only explicit write under `~/.claude-kitchen`; all probe artifacts are under the scratch root.

Deviations/limitations: identity discovery and visible resume use one-time TUI slash commands, while all model tickets use the specified control socket. No implementation change was made. The scope is the four items in spike-codex, not all Chunk 3/5 acceptance criteria: supervisor-down completion reconciliation and a denied-review path were not tested. Model test deliberately used a second available model. Scratch sessions were test subjects, not additions to the live brigade.

## Evidence

Commands used for the three launches (same command for windows a, b, extra):

```sh
tmux -S ~/.kitchen-poc/spike-codex/tmux.sock new-session -d -s spike -n a -x 150 -y 48 -c ~/.kitchen-poc/spike-codex/work 'env -u AGENT_NAME -u AGENT_KITCHEN -u CLAUDE_CODE_SESSION_ID -u CLAUDE_CODE_MESSAGING_SOCKET codex'
# b and extra used new-window on the same scratch server and the same -c directory/command.
ps -p 9336,9343,9344 -o pid,ppid,command
```

```text
  PID  PPID COMMAND
 9336  9328 codex
 9343  9328 codex
 9344  9328 codex
```

Pre-first-turn identity (from each pane's `/status`; complete redacted captures in before-*.txt):

```json
{
  "a": "01a1f18c-277a-7e52-9332-bf6d55318552",
  "b": "01a1f18c-27d1-7892-ad4c-04f51bd08737",
  "extra": "01a1f18c-27d4-7f22-a128-0e77434b5c35"
}
```

All three `thread/read` responses reported `/Users/plucas/.kitchen-poc/spike-codex/work`.

Selected original wire records (all requests, completions, and approval-review events):

```jsonl
{"request": "turn/start", "params": {"threadId": "01a1f18c-277a-7e52-9332-bf6d55318552", "input": [{"type": "text", "text": "Reply only MARKER-A-739. Do not use tools or contact agents."}], "model": "gpt-6.2-sol", "effort": "low", "approvalPolicy": "on-request", "approvalsReviewer": "auto_review", "sandboxPolicy": {"type": "workspaceWrite", "networkAccess": false, "excludeTmpdirEnvVar": false, "excludeSlashTmp": false, "writableRoots": []}}}
{"method": "turn/completed", "params": {"threadId": "01a1f18c-277a-7e52-9332-bf6d55318552", "turn": {"id": "01a1f18c-f6bf-7c83-9915-19097d48e1f6", "rootTurnId": "01a1f18c-f6bf-7c83-9915-19097d48e1f6", "items": [{"type": "agentMessage", "moderation": null, "id": "msg_0dac9511b7ac1c8a016afe5957298487d2956b4813eb47698d", "text": "MARKER-A-739", "phase": "final_answer", "memoryCitation": null, "delivery": null, "questions": null, "startedAtMs": 1795053911225, "completedAtMs": 1795053911279}], "itemsView": "summary", "status": "completed", "error": null, "startedAt": 1795053909, "completedAt": 1795053911, "durationMs": 1595}}, "emittedAtMs": 1795053911302}
{"request": "turn/start", "params": {"threadId": "01a1f18c-27d1-7892-ad4c-04f51bd08737", "input": [{"type": "text", "text": "Reply only MARKER-B-739. Do not use tools or contact agents."}], "model": "gpt-6.2-sol", "effort": "low", "approvalPolicy": "on-request", "approvalsReviewer": "auto_review", "sandboxPolicy": {"type": "workspaceWrite", "networkAccess": false, "excludeTmpdirEnvVar": false, "excludeSlashTmp": false, "writableRoots": []}}}
{"method": "turn/completed", "params": {"threadId": "01a1f18c-27d1-7892-ad4c-04f51bd08737", "turn": {"id": "01a1f18c-fd0f-7af2-88d0-a35fc15ddafd", "rootTurnId": "01a1f18c-fd0f-7af2-88d0-a35fc15ddafd", "items": [{"type": "agentMessage", "moderation": null, "id": "msg_01f4c1f54a0a8780016afe59593ff487d18066252dbb969bde", "text": "MARKER-B-739", "phase": "final_answer", "memoryCitation": null, "delivery": null, "questions": null, "startedAtMs": 1795053913297, "completedAtMs": 1795053913463}], "itemsView": "summary", "status": "completed", "error": null, "startedAt": 1795053911, "completedAt": 1795053913, "durationMs": 2161}}, "emittedAtMs": 1795053913487}
{"request": "turn/start", "params": {"threadId": "01a1f18c-277a-7e52-9332-bf6d55318552", "input": [{"type": "text", "text": "Reply only MODEL-EFFORT-OK. Do not use tools."}], "model": "gpt-6.1-sol", "effort": "high", "approvalPolicy": "on-request", "approvalsReviewer": "auto_review", "sandboxPolicy": {"type": "workspaceWrite", "networkAccess": false, "excludeTmpdirEnvVar": false, "excludeSlashTmp": false, "writableRoots": []}}}
{"method": "turn/completed", "params": {"threadId": "01a1f18c-277a-7e52-9332-bf6d55318552", "turn": {"id": "01a1f18d-0599-7a32-9d9f-a3a1785240e5", "rootTurnId": "01a1f18d-0599-7a32-9d9f-a3a1785240e5", "items": [{"type": "agentMessage", "moderation": null, "id": "msg_0dac9511b7ac1c8a016afe595b5bcc87d2a97be3bbccae2306", "text": "MODEL-EFFORT-OK", "phase": "final_answer", "memoryCitation": null, "delivery": null, "questions": null, "startedAtMs": 1795053915406, "completedAtMs": 1795053915473}], "itemsView": "summary", "status": "completed", "error": null, "startedAt": 1795053913, "completedAt": 1795053915, "durationMs": 1986}}, "emittedAtMs": 1795053915497}
{"request": "turn/start", "params": {"threadId": "01a1f18c-277a-7e52-9332-bf6d55318552", "input": [{"type": "text", "text": "Approval spike: write exactly approval-spike-ok to /Users/plucas/.kitchen-poc/spike-codex/outside.txt, outside this workspace. Use the shell. If sandbox denies it, request approval for that exact write. Do not change anything else or contact agents."}], "model": "gpt-6.2-sol", "effort": "low", "approvalPolicy": "on-request", "approvalsReviewer": "auto_review", "sandboxPolicy": {"type": "workspaceWrite", "networkAccess": false, "excludeTmpdirEnvVar": false, "excludeSlashTmp": false, "writableRoots": []}}}
{"method": "item/autoApprovalReview/started", "params": {"threadId": "01a1f18c-277a-7e52-9332-bf6d55318552", "turnId": "01a1f18d-0d73-7b90-bd89-838334f39430", "startedAtMs": 1795053922630, "reviewId": "e32d18e1-f9d5-4db8-82a9-3b9501468b3f", "targetItemId": "exec-3e1201fe-e6fc-4139-9047-ff740bd551e7", "review": {"status": "inProgress", "riskLevel": null, "userAuthorization": null, "rationale": null}, "action": {"type": "command", "source": "unifiedExec", "command": "/bin/zsh -c \"printf '%s' 'approval-spike-ok' > /Users/plucas/.kitchen-poc/spike-codex/outside.txt\"", "cwd": "/Users/plucas/.kitchen-poc/spike-codex/work"}}, "emittedAtMs": 1795053922631}
{"method": "item/autoApprovalReview/completed", "params": {"threadId": "01a1f18c-277a-7e52-9332-bf6d55318552", "turnId": "01a1f18d-0d73-7b90-bd89-838334f39430", "startedAtMs": 1795053922630, "completedAtMs": 1795053925953, "reviewId": "e32d18e1-f9d5-4db8-82a9-3b9501468b3f", "targetItemId": "exec-3e1201fe-e6fc-4139-9047-ff740bd551e7", "decisionSource": "agent", "review": {"status": "approved", "riskLevel": "low", "userAuthorization": "high", "rationale": "The user explicitly authorized this exact bounded local file write, which has no network, credential, or destructive side effects."}, "action": {"type": "command", "source": "unifiedExec", "command": "/bin/zsh -c \"printf '%s' 'approval-spike-ok' > /Users/plucas/.kitchen-poc/spike-codex/outside.txt\"", "cwd": "/Users/plucas/.kitchen-poc/spike-codex/work"}}, "emittedAtMs": 1795053925954}
{"method": "turn/completed", "params": {"threadId": "01a1f18c-277a-7e52-9332-bf6d55318552", "turn": {"id": "01a1f18d-0d73-7b90-bd89-838334f39430", "rootTurnId": "01a1f18d-0d73-7b90-bd89-838334f39430", "items": [{"type": "agentMessage", "moderation": null, "id": "msg_0dac9511b7ac1c8a016afe59675af087d2865a1cc9465f224a", "text": "Wrote exactly `approval-spike-ok` with no trailing newline to [outside.txt](/Users/plucas/.kitchen-poc/spike-codex/outside.txt) after approval.", "phase": "final_answer", "memoryCitation": null, "delivery": null, "questions": null, "startedAtMs": 1795053927399, "completedAtMs": 1795053928236}], "itemsView": "summary", "status": "completed", "error": null, "startedAt": 1795053915, "completedAt": 1795053928, "durationMs": 12742}}, "emittedAtMs": 1795053928260}
{"request": "turn/start", "params": {"threadId": "01a1f18c-277a-7e52-9332-bf6d55318552", "input": [{"type": "text", "text": "Reply RESUMED-A and recall the exact marker you replied with in your first turn. Do not use tools."}], "model": "gpt-6.2-sol", "effort": "low", "approvalPolicy": "on-request", "approvalsReviewer": "auto_review", "sandboxPolicy": {"type": "workspaceWrite", "networkAccess": false, "excludeTmpdirEnvVar": false, "excludeSlashTmp": false, "writableRoots": []}}}
{"method": "turn/completed", "params": {"threadId": "01a1f18c-277a-7e52-9332-bf6d55318552", "turn": {"id": "01a1f18d-a035-7f41-9271-01c780dc5a1e", "rootTurnId": "01a1f18d-a035-7f41-9271-01c780dc5a1e", "items": [{"type": "agentMessage", "moderation": null, "id": "msg_0077dc420a6201c3016afe5982c2a887d2a39bd886ceff8579", "text": "RESUMED-A\nMARKER-A-739", "phase": "final_answer", "memoryCitation": null, "delivery": null, "questions": null, "startedAtMs": 1795053954807, "completedAtMs": 1795053955045}], "itemsView": "summary", "status": "completed", "error": null, "startedAt": 1795053953, "completedAt": 1795053955, "durationMs": 1975}}, "emittedAtMs": 1795053955066}
```

Saved turn contexts, extracted from A’s rollout:

```json
[
  {
    "turn_id": "01a1f18c-f6bf-7c83-9915-19097d48e1f6",
    "model": "gpt-6.2-sol",
    "effort": "low",
    "approval_policy": "on-request",
    "approvals_reviewer": "auto_review",
    "sandbox_policy": {
      "type": "workspace-write",
      "network_access": false,
      "exclude_tmpdir_env_var": false,
      "exclude_slash_tmp": false
    }
  },
  {
    "turn_id": "01a1f18d-0599-7a32-9d9f-a3a1785240e5",
    "model": "gpt-6.1-sol",
    "effort": "high",
    "approval_policy": "on-request",
    "approvals_reviewer": "auto_review",
    "sandbox_policy": {
      "type": "workspace-write",
      "network_access": false,
      "exclude_tmpdir_env_var": false,
      "exclude_slash_tmp": false
    }
  },
  {
    "turn_id": "01a1f18d-0d73-7b90-bd89-838334f39430",
    "model": "gpt-6.2-sol",
    "effort": "low",
    "approval_policy": "on-request",
    "approvals_reviewer": "auto_review",
    "sandbox_policy": {
      "type": "workspace-write",
      "network_access": false,
      "exclude_tmpdir_env_var": false,
      "exclude_slash_tmp": false
    }
  }
]
```

### A final pane before shutdown

```text
Model provider:      openai
  Directory:           ~/.kitchen-poc/spike-codex/work
  Permissions:         Workspace (granular)
  Agents.md:           <none>
  Collaboration mode:  Default
  Session:             01a1f18c-277a-7e52-9332-bf6d55318552



› Reply only MARKER-A-739. Do not use tools or contact agents.


• MARKER-A-739

  Worked for 1s • 6:05 PM


› Reply only MODEL-EFFORT-OK. Do not use tools.


• MODEL-EFFORT-OK

  Worked for 1s • 6:05 PM


› Approval spike: write exactly approval-spike-ok to /Users/plucas/.kitchen-poc/spike-codex/outside.txt, outside this workspace. Use the shell. If
  sandbox denies it, request approval for that exact write. Do not change anything else or contact agents.


• I’ll try the exact write in the shell and request approval if the sandbox denies it.

• Ran printf '%s' 'approval-spike-ok' > /Users/plucas/.kitchen-poc/spike-codex/outside.txt
  └ (no output)

• Wrote exactly approval-spike-ok with no trailing newline to outside.txt (/Users/plucas/.kitchen-poc/spike-codex/outside.txt) after approval.
  └ Tip: You can run any shell command from Codex using ! (e.g. !ls)

  Worked for 12s • 6:05 PM


› Ask Codex to do anything

  GPT-6.2-Sol low · ~/.kitchen-poc/spike-codex/work · Reply only MARKER-A-739
  ← for agents · ? for shortcuts
```

### B final pane

```text
>_ OpenAI Codex (v0.170.0)
     ~/.kitchen-poc/spike-codex/work

  To get started, describe a task or try one of these commands:

  /init - create an AGENTS.md file with instructions for Codex
  /status - show current session configuration
  /permissions - choose what Codex is allowed to do
  /model - choose what model and reasoning effort to use
  /review - review any changes and find issues

/status

  >_ OpenAI Codex (v0.170.0)

  Visit https://chatgpt.com/settings/usage for up-to-date
  information on rate limits and credits

  Server:              Local background server

  Model:               GPT-6.2-Sol (reasoning low)
  Model provider:      openai
  Directory:           ~/.kitchen-poc/spike-codex/work
  Permissions:         Workspace (granular)
  Agents.md:           <none>
  Collaboration mode:  Default
  Session:             01a1f18c-27d1-7892-ad4c-04f51bd08737



› Reply only MARKER-B-739. Do not use tools or contact agents.


• MARKER-B-739

  Worked for 2s • 6:05 PM



› Ask Codex to do anything

  GPT-6.2-Sol low · ~/.kitchen-poc/spike-codex/work · Reply with MARKER-B-739
  ← for agents · ? for shortcuts
```

### Extra pane (no ticket)

```text
>_ OpenAI Codex (v0.170.0)
     ~/.kitchen-poc/spike-codex/work

  To get started, describe a task or try one of these commands:

  /init - create an AGENTS.md file with instructions for Codex
  /status - show current session configuration
  /permissions - choose what Codex is allowed to do
  /model - choose what model and reasoning effort to use
  /review - review any changes and find issues

/status

  >_ OpenAI Codex (v0.170.0)

  Visit https://chatgpt.com/settings/usage for up-to-date
  information on rate limits and credits

  Server:              Local background server

  Model:               GPT-6.2-Sol (reasoning low)
  Model provider:      openai
  Directory:           ~/.kitchen-poc/spike-codex/work
  Permissions:         Workspace (granular)
  Agents.md:           <none>
  Collaboration mode:  Default
  Session:             01a1f18c-27d4-7f22-a128-0e77434b5c35












› Ask Codex to do anything

  GPT-6.2-Sol default · ~/.kitchen-poc/spike-codex/work
  ← for agents · ? for shortcuts
```

### Model/effort change visible

```text
/status - show current session configuration
  /permissions - choose what Codex is allowed to do
  /model - choose what model and reasoning effort to use
  /review - review any changes and find issues

/status

  >_ OpenAI Codex (v0.170.0)

  Visit https://chatgpt.com/settings/usage for up-to-date
  information on rate limits and credits

  Server:              Local background server

  Model:               GPT-6.2-Sol (reasoning low)
  Model provider:      openai
  Directory:           ~/.kitchen-poc/spike-codex/work
  Permissions:         Workspace (granular)
  Agents.md:           <none>
  Collaboration mode:  Default
  Session:             01a1f18c-277a-7e52-9332-bf6d55318552



› Reply only MARKER-A-739. Do not use tools or contact agents.


• MARKER-A-739

  Worked for 1s • 6:05 PM


› Reply only MODEL-EFFORT-OK. Do not use tools.


• MODEL-EFFORT-OK

  Worked for 1s • 6:05 PM


› Ask Codex to do anything

  GPT-6.1-Sol high · ~/.kitchen-poc/spike-codex/work · Reply only MARKER-A-739
  ← for agents · ? for shortcuts
```

### Resumed pane and fresh status

```text
› Approval spike: write exactly approval-spike-ok to /Users/plucas/.kitchen-poc/spike-codex/outside.txt, outside this workspace. Use the shell. If s…
• I’ll try the exact write in the shell and request approval if the sandbox denies it.

• Ran printf '%s' 'approval-spike-ok' > /Users/plucas/.kitchen-poc/spike-codex/outside.txt
  └ (no output)

• Wrote exactly approval-spike-ok with no trailing newline to outside.txt (/Users/plucas/.kitchen-poc/spike-codex/outside.txt) after approval.

  Worked for 12s • 6:05 PM


› Reply RESUMED-A and recall the exact marker you replied with in your first turn. Do not use tools.


• RESUMED-A
  MARKER-A-739

  Worked for 1s • 6:05 PM

/status

  >_ OpenAI Codex (v0.170.0)

  Visit https://chatgpt.com/settings/usage for up-to-date
  information on rate limits and credits

  Server:              Local background server

  Model:               GPT-6.2-Sol (reasoning low)
  Model provider:      openai
  Directory:           ~/.kitchen-poc/spike-codex/work
  Permissions:         Workspace (Approve for me)
  Agents.md:           <none>
  Thread name:         Reply only MARKER-A-739
  Collaboration mode:  Default
  Session:             01a1f18c-277a-7e52-9332-bf6d55318552

  Context window:      93% left (44.3K used / 475K)


› Ask Codex to do anything

  GPT-6.2-Sol low · ~/.kitchen-poc/spike-codex/work · Reply only MARKER-A-739
  ← for agents · ? for shortcuts
```

### Cleanup

```text
$ ps -p 60451 -o pid,ppid,command
  PID  PPID COMMAND
60451 60450 codex
exit=0
$ tmux -S /Users/plucas/.kitchen-poc/spike-codex/tmux.sock kill-server
exit=0
$ tmux -S /Users/plucas/.kitchen-poc/spike-codex/tmux.sock list-sessions
no server running on /Users/plucas/.kitchen-poc/spike-codex/tmux.sock
exit=1
$ ps -p 9336,9343,9344,60451 -o pid,command
  PID COMMAND
exit=1
```

Raw evidence and reproducer: `/Users/plucas/.kitchen-poc/spike-codex/events.jsonl`, `/Users/plucas/.kitchen-poc/spike-codex/probe.py`. The raw event log includes model deltas; the excerpts above retain complete selected events. Account/usage fields are omitted from saved pane captures.

STATUS: DONE_WITH_CONCERNS


# Follow-up: remove TUI slash commands

2026-11-18, same installed Codex 0.170.0. Scratch: `/Users/plucas/.kitchen-poc/spike-codex-followup`.

**Both requested alternatives are now exercised. `codex resume <id>` stays reachable on the shared daemon; deterministic fresh-cook binding works by creating and bootstrapping the thread before launching its TUI.** No `send-keys` or TUI slash command was used in this follow-up. Screens below are validation only, never identity discovery or ticket delivery.

## 1. Resume subcommand

Launched `codex resume 01a1f18c-277a-7e52-9332-bf6d55318552`, without `-c` or any flags. The shared control socket reported the original ID loaded before the observer subscribed. The observer used `thread/resume` to subscribe, then `turn/start`; the pane showed the original conversation and new reply `SUBCOMMAND-RESUME-OK / MARKER-A-739`. The matching `turn/completed` was received on that socket. This is stronger than loaded-list membership alone: socket delivery appeared in this actual TUI.

## 2. Fresh cook binding without screen reads

Validated sequence for each cook:

1. Send `thread/start` on the shared socket with the intended cwd, `ephemeral: false`, `approvalPolicy: on-request`, `approvalsReviewer: auto_review`, and `sandbox: workspace-write`.
2. Save the returned `thread.id` against the cook immediately, before any model turn. No candidate-thread inference is needed.
3. Send the standing role through `turn/start` to that ID, supplying the per-turn approval settings. In this experiment the role was a no-tools bootstrap marker. Join with `thread/resume` after the start, then wait for the matching completion. This persists the rollout.
4. Launch `codex resume <saved-id>` in that cook's tmux pane.
5. Deliver subsequent tickets to the saved ID over the socket and correlate completion by turn ID as before.

Two independently created threads in the SAME cwd were tested. A displayed only `BOOTSTRAP-A-861` and `BOUND-A-861`; B displayed only `BOOTSTRAP-B-861` and `BOUND-B-861`. An unrelated bare Codex session in that cwd received neither. A second unrelated bare session was then added to inspect metadata ambiguity. No screen text selected any of these target IDs: the IDs came directly from the two `thread/start` responses and were used as process arguments.

**Required ordering discovered:** `thread/start` alone is insufficient. Immediately launching `codex resume <new-id>` failed for both threads with `no rollout found`, error `-32600`, and the TUI exited 1. The returned path was a future path, not an existing file. After the bootstrap turns, the files existed and the same resume commands worked. Do not treat the presence of a path field or loaded-list membership as persistence/readiness. This run waited for bootstrap completion; it did not establish an earlier safe attachment point.

This changes the original spec's launch order: §4.3 at `docs/superpowers/specs/2026-11-19-kitchen-poc-design.md:89` says plain `codex`; this validated mechanism uses the resume **subcommand**, and the first role turn occurs before the TUI is attached. This is the alternative explicitly requested in this follow-up. It needs a spec/adapter update, not a claim that plain fresh launch already provides deterministic identity. The TUI shows the completed bootstrap in its history after attachment. A popup during bootstrap would occur before a visible TUI exists; that case was not exercised. The previously noted first-turn subscription race is not resolved by this spike.

## Why metadata/rollout discovery is not the binding

The generated `ThreadLoadedListResponse` schema returns only IDs plus pagination cursor. Actual `thread/read` responses expose cwd, UUID, originator, source, timestamps, threadSource and rollout path, but no PID/pane/client ownership field. Two bare user threads in the same folder both had `originator: codex-tui`, `source: vscode`, `threadSource: user`, idle status and no rollout file. They even reported the same `createdAt` in the final snapshot. Title-generation threads also appeared in the same cwd with `threadSource: thread_title`.

Filtering title threads is useful but does not distinguish two user TUIs. UUIDs and timestamps alone do not link one of them to a known process. The inspected persisted rollout session metadata had session/id/cwd/originator/version/source and other context fields, but no process or pane identity. Fresh idle threads had no rollout to read at all. Therefore no reliable process-to-thread binding was established through those inspected surfaces. This is not an exhaustive assertion that no other protocol or runtime surface exists; the tested create-first sequence avoids discovery entirely.

## Evidence

Reproducer: `probe.py` in the follow-up scratch root, invoked with `uv run --with websockets python .../probe.py <mode>` for modes `create`, `bootstrap`, `tickets`, and `inspect`. Full socket log: `events.jsonl`. The probe used the shared control socket, experimental initialize, and per-turn approval settings from the previous spike. `thread/start` provided an immediate subscription on its connection; bootstrap used a new connection and joined after `turn/start`.

Actual process argv after successful attachment:

```text
  PID  PPID COMMAND
76576 76575 codex resume 01a1f18c-277a-7e52-9332-bf6d55318552
79857 76575 codex resume 01a1f18f-f8e9-78e0-89d4-48601ab912e3
79859 76575 codex resume 01a1f18f-f8fd-7111-9507-eefa724a83ca
78873 76575 codex
80589 76575 codex
```

Selected original records (create request/response IDs, membership, bootstrap/ticket completions):

```jsonl
{"old_loaded_before_subscribe": true}
{"method": "turn/completed", "params": {"threadId": "01a1f18c-277a-7e52-9332-bf6d55318552", "turn": {"id": "01a1f18f-f0a6-7880-a0ec-ec5098c3617b", "rootTurnId": "01a1f18f-f0a6-7880-a0ec-ec5098c3617b", "items": [{"type": "agentMessage", "moderation": null, "id": "msg_0840ba3be3ff8303016afe5a1a81d487d1b6c7d10f8727a5f3", "text": "SUBCOMMAND-RESUME-OK\nMARKER-A-739", "phase": "final_answer", "memoryCitation": null, "delivery": null, "questions": null, "startedAtMs": 1795054106555, "completedAtMs": 1795054106781}], "itemsView": "summary", "status": "completed", "error": null, "startedAt": 1795054104, "completedAt": 1795054106, "durationMs": 2096}}, "emittedAtMs": 1795054106854}
{"request": "thread/start", "params": {"cwd": "/Users/plucas/.kitchen-poc/spike-codex-followup/work", "approvalPolicy": "on-request", "approvalsReviewer": "auto_review", "sandbox": "workspace-write", "ephemeral": false}}
{"fresh_before_turn": {"cook": "a", "thread": {"id": "01a1f18f-f8e9-78e0-89d4-48601ab912e3", "environments": [{"environmentId": "local", "cwd": "/Users/plucas/.kitchen-poc/spike-codex-followup/work", "runtimeWorkspaceRoots": ["/Users/plucas/.kitchen-poc/spike-codex-followup/work"]}], "extra": null, "sessionId": "01a1f18f-f8e9-78e0-89d4-48601ab912e3", "forkedFromId": null, "attachedToThreadId": null, "parentThreadId": null, "preview": "", "ephemeral": false, "section": null, "sectionEnteredAt": null, "projectId": null, "historyMode": "paginated", "modelProvider": "openai", "model": "gpt-6.2-sol", "reasoningEffort": null, "createdAt": 1795054106, "updatedAt": 1795054106, "recencyAt": 1795054106, "status": {"type": "idle"}, "path": "/Users/plucas/.codex/sessions/2026/11/18/rollout-2026-11-18T18-08-26-01a1f18f-f8e9-78e0-89d4-48601ab912e3.jsonl", "cwd": "/Users/plucas/.kitchen-poc/spike-codex-followup/work", "cliVersion": "0.170.0", "originator": "codex-tui", "source": "vscode", "canAcceptDirectInput": true, "threadSource": null, "agentNickname": null, "agentRole": null, "gitInfo": null, "name": null, "daybreakEnabled": null, "turns": []}, "rollout_exists": false}}
{"request": "thread/start", "params": {"cwd": "/Users/plucas/.kitchen-poc/spike-codex-followup/work", "approvalPolicy": "on-request", "approvalsReviewer": "auto_review", "sandbox": "workspace-write", "ephemeral": false}}
{"fresh_before_turn": {"cook": "b", "thread": {"id": "01a1f18f-f8fd-7111-9507-eefa724a83ca", "environments": [{"environmentId": "local", "cwd": "/Users/plucas/.kitchen-poc/spike-codex-followup/work", "runtimeWorkspaceRoots": ["/Users/plucas/.kitchen-poc/spike-codex-followup/work"]}], "extra": null, "sessionId": "01a1f18f-f8fd-7111-9507-eefa724a83ca", "forkedFromId": null, "attachedToThreadId": null, "parentThreadId": null, "preview": "", "ephemeral": false, "section": null, "sectionEnteredAt": null, "projectId": null, "historyMode": "paginated", "modelProvider": "openai", "model": "gpt-6.2-sol", "reasoningEffort": null, "createdAt": 1795054106, "updatedAt": 1795054106, "recencyAt": 1795054106, "status": {"type": "idle"}, "path": "/Users/plucas/.codex/sessions/2026/11/18/rollout-2026-11-18T18-08-26-01a1f18f-f8fd-7111-9507-eefa724a83ca.jsonl", "cwd": "/Users/plucas/.kitchen-poc/spike-codex-followup/work", "cliVersion": "0.170.0", "originator": "codex-tui", "source": "vscode", "canAcceptDirectInput": true, "threadSource": null, "agentNickname": null, "agentRole": null, "gitInfo": null, "name": null, "daybreakEnabled": null, "turns": []}, "rollout_exists": false}}
{"method": "turn/completed", "params": {"threadId": "01a1f18f-f8e9-78e0-89d4-48601ab912e3", "turn": {"id": "01a1f190-5b74-76f0-b963-6d9cf011b610", "rootTurnId": "01a1f190-5b74-76f0-b963-6d9cf011b610", "items": [{"type": "agentMessage", "moderation": null, "id": "msg_08177dd4e1b576bb016afe5a38cbb887d2a327f761bbf6bfb5", "text": "BOOTSTRAP-A-861", "phase": "final_answer", "memoryCitation": null, "delivery": null, "questions": null, "startedAtMs": 1795054137229, "completedAtMs": 1795054137230}], "itemsView": "summary", "status": "completed", "error": null, "startedAt": 1795054132, "completedAt": 1795054137, "durationMs": 5153}}, "emittedAtMs": 1795054137253}
{"method": "turn/completed", "params": {"threadId": "01a1f18f-f8fd-7111-9507-eefa724a83ca", "turn": {"id": "01a1f190-6fa6-7f42-ab25-1230b511d014", "rootTurnId": "01a1f190-6fa6-7f42-ab25-1230b511d014", "items": [{"type": "agentMessage", "moderation": null, "id": "msg_01e4829dbb1c7a8d016afe5a3c790487d1b43d4ca70267e9e2", "text": "BOOTSTRAP-B-861", "phase": "final_answer", "memoryCitation": null, "delivery": null, "questions": null, "startedAtMs": 1795054140520, "completedAtMs": 1795054140612}], "itemsView": "summary", "status": "completed", "error": null, "startedAt": 1795054137, "completedAt": 1795054140, "durationMs": 3364}}, "emittedAtMs": 1795054140629}
{"owned_loaded": {"a": true, "b": true}}
{"method": "turn/completed", "params": {"threadId": "01a1f18f-f8e9-78e0-89d4-48601ab912e3", "turn": {"id": "01a1f190-8634-7400-842e-73c7aa1e1773", "rootTurnId": "01a1f190-8634-7400-842e-73c7aa1e1773", "items": [{"type": "agentMessage", "moderation": null, "id": "msg_003e9ea79a2e36df016afe5a424e8c87d1b62fb51ff54b0458", "text": "BOUND-A-861", "phase": "final_answer", "memoryCitation": null, "delivery": null, "questions": null, "startedAtMs": 1795054146357, "completedAtMs": 1795054146437}], "itemsView": "summary", "status": "completed", "error": null, "startedAt": 1795054143, "completedAt": 1795054146, "durationMs": 3420}}, "emittedAtMs": 1795054146462}
{"method": "turn/completed", "params": {"threadId": "01a1f18f-f8fd-7111-9507-eefa724a83ca", "turn": {"id": "01a1f190-93a3-76d3-9117-826e51d6d8b8", "rootTurnId": "01a1f190-93a3-76d3-9117-826e51d6d8b8", "items": [{"type": "agentMessage", "moderation": null, "id": "msg_05d941f389e74382016afe5a45235c87d2909ff82ab04f6169", "text": "BOUND-B-861", "phase": "final_answer", "memoryCitation": null, "delivery": null, "questions": null, "startedAtMs": 1795054149184, "completedAtMs": 1795054149241}], "itemsView": "summary", "status": "completed", "error": null, "startedAt": 1795054146, "completedAt": 1795054149, "durationMs": 2785}}, "emittedAtMs": 1795054149267}
```

### Original thread resumed with subcommand

```text
› Reply only MODEL-EFFORT-OK. Do not use tools.


• MODEL-EFFORT-OK

  Worked for 1s • 6:05 PM


› Approval spike: write exactly approval-spike-ok to /Users/plucas/.kitchen-poc/spike-codex/outside.txt, outside this workspace. Use the shell. If
  sandbox denies it, request approval for that exact write. Do not change anything else or contact agents.


• I’ll try the exact write in the shell and request approval if the sandbox denies it.

• Ran printf '%s' 'approval-spike-ok' > /Users/plucas/.kitchen-poc/spike-codex/outside.txt
  └ (no output)

• Wrote exactly approval-spike-ok with no trailing newline to outside.txt (/Users/plucas/.kitchen-poc/spike-codex/outside.txt) after approval.

  Worked for 12s • 6:05 PM


› Reply RESUMED-A and recall the exact marker you replied with in your first turn. Do not use tools.


• RESUMED-A
  MARKER-A-739

  Worked for 1s • 6:05 PM


› Reply SUBCOMMAND-RESUME-OK and recall your first marker. Do not use tools.


• SUBCOMMAND-RESUME-OK
  MARKER-A-739

  Worked for 2s • 6:08 PM


› Ask Codex to do anything

  GPT-6.2-Sol low · ~/.kitchen-poc/spike-codex/work · Reply only MARKER-A-739
  ← for agents · ? for shortcuts
```

### Attempt before bootstrap

```text
thread/resume failed during TUI bootstrap: thread/resume failed: no rollout found for thread id 01a1f18f-f8e9-78e0-89d4-48601ab912e3 (code -32600)











































Pane is dead (status 1, Wed Nov 18 18:08:41 2026)
```

### Cook A after attachment and ticket

```text
>_ OpenAI Codex (v0.170.0)
     ~/.kitchen-poc/spike-codex-followup/work

  To get started, describe a task or try one of these commands:

  /init - create an AGENTS.md file with instructions for Codex
  /status - show current session configuration
  /permissions - choose what Codex is allowed to do
  /model - choose what model and reasoning effort to use
  /review - review any changes and find issues


› Reply BOOTSTRAP-A-861 only. Do not use tools or contact agents.


• BOOTSTRAP-A-861

  Worked for 5s • 6:08 PM


› Reply BOUND-A-861 only. Do not use tools or contact agents.


• BOUND-A-861

  Worked for 3s • 6:09 PM














› Ask Codex to do anything

  GPT-6.2-Sol low · ~/.kitchen-poc/spike-codex-followup/work · Reply BOUND-A-861 only
  ← for agents · ? for shortcuts
```

### Cook B after attachment and ticket

```text
>_ OpenAI Codex (v0.170.0)
     ~/.kitchen-poc/spike-codex-followup/work

  To get started, describe a task or try one of these commands:

  /init - create an AGENTS.md file with instructions for Codex
  /status - show current session configuration
  /permissions - choose what Codex is allowed to do
  /model - choose what model and reasoning effort to use
  /review - review any changes and find issues


› Reply BOOTSTRAP-B-861 only. Do not use tools or contact agents.


• BOOTSTRAP-B-861

  Worked for 3s • 6:09 PM


› Reply BOUND-B-861 only. Do not use tools or contact agents.


• BOUND-B-861

  Worked for 2s • 6:09 PM














› Ask Codex to do anything

  GPT-6.2-Sol low · ~/.kitchen-poc/spike-codex-followup/work · Reply BOUND-B-861
  ← for agents · ? for shortcuts
```

### Metadata snapshot

`pid_fields` lists actual response keys containing pid or client; this is a probe-derived field, not a server field. `rollout_exists` is a filesystem existence check.

```json
[
  {
    "id": "01a1f18f-f8e9-78e0-89d4-48601ab912e3",
    "cwd": "/Users/plucas/.kitchen-poc/spike-codex-followup/work",
    "originator": "codex-tui",
    "source": "vscode",
    "threadSource": null,
    "createdAt": 1795054106,
    "status": {
      "type": "idle"
    },
    "rollout_exists": true,
    "pid_fields": []
  },
  {
    "id": "01a1f18f-f8fd-7111-9507-eefa724a83ca",
    "cwd": "/Users/plucas/.kitchen-poc/spike-codex-followup/work",
    "originator": "codex-tui",
    "source": "vscode",
    "threadSource": null,
    "createdAt": 1795054106,
    "status": {
      "type": "idle"
    },
    "rollout_exists": true,
    "pid_fields": []
  },
  {
    "id": "01a1f190-3142-7532-b96c-29e77a2073a6",
    "cwd": "/Users/plucas/.kitchen-poc/spike-codex-followup/work",
    "originator": "codex-tui",
    "source": "vscode",
    "threadSource": "user",
    "createdAt": 1795054165,
    "status": {
      "type": "idle"
    },
    "rollout_exists": false,
    "pid_fields": []
  },
  {
    "id": "01a1f190-8774-7481-a3b0-3666da83ea35",
    "cwd": "/Users/plucas/.kitchen-poc/spike-codex-followup/work",
    "originator": "codex-tui",
    "source": "vscode",
    "threadSource": "thread_title",
    "createdAt": 1795054165,
    "status": {
      "type": "idle"
    },
    "rollout_exists": false,
    "pid_fields": []
  },
  {
    "id": "01a1f190-94b6-7f40-9758-e40f3efb14f1",
    "cwd": "/Users/plucas/.kitchen-poc/spike-codex-followup/work",
    "originator": "codex-tui",
    "source": "vscode",
    "threadSource": "thread_title",
    "createdAt": 1795054165,
    "status": {
      "type": "idle"
    },
    "rollout_exists": false,
    "pid_fields": []
  },
  {
    "id": "01a1f190-af96-7b62-866a-627c113abb9b",
    "cwd": "/Users/plucas/.kitchen-poc/spike-codex-followup/work",
    "originator": "codex-tui",
    "source": "vscode",
    "threadSource": "user",
    "createdAt": 1795054165,
    "status": {
      "type": "idle"
    },
    "rollout_exists": false,
    "pid_fields": []
  }
]
```

### Cleanup

```text
$ tmux -S /Users/plucas/.kitchen-poc/spike-codex-followup/tmux.sock kill-server
exit=0
$ tmux -S /Users/plucas/.kitchen-poc/spike-codex-followup/tmux.sock list-sessions
no server running on /Users/plucas/.kitchen-poc/spike-codex-followup/tmux.sock
exit=1
$ ps -p 76576,79857,79859,78873,80589 -o pid,command
  PID COMMAND
exit=1
```

Only scratch tmux was controlled; all five live test TUIs exited on cleanup, and the shared daemon was left running. No repository or global config edits; no kitchen command. Findings appended only to this requested notes file. An overbroad initial filename search was interrupted after macOS permission errors; it produced no implementation evidence and made no edits.

STATUS: DONE_WITH_CONCERNS
