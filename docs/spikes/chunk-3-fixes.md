# Chunk 3 review fixes

Validated with Codex 0.170.0 and Claude Code 2.1.328 in the plain folder
`/Users/plucas/.kitchen-poc/k3fix/work`. The kitchen host and a separate Codex home
were under that scratch root. Only that scratch daemon was restarted; the user's
shared daemon and ck-* servers were not stopped or changed.

## Findings and changes

1. **Completion and adapter boundary.** `State::finish_turn` now owns prompt/ticket
   matching, busy clearing and tracked/untracked reports for both backends.
   Codex connection, subscription, reconciliation, bootstrap completion and server
   requests moved into `codex::Runtime`. Backend launch and delivery selection
   remain in the supervisor. No new dependencies.
2. **Server requests.** An incoming frame with both `id` and `method` now pauses
   the cook and sends an untracked “blocked, needs approval” report to the sous.
   It retains the active turn and ticket. The head chef resolves the native prompt
   in the attached UI, then unpauses the cook; unpause itself grants nothing.
   Requests without a cook address are still surfaced to the sous.
3. **Live turns outlive UIs.** Rehire refuses whenever a Codex turn ID remains,
   even if its UI died. Clock-out interrupts before archiving. Failed recovery
   also attempts the native interrupt before clearing the turn. If interruption
   fails, its address is retained and a blocked report explains the failure.
4. **Environment after daemon restart.** A raw resume without config lost the
   probe environment value. Kitchen already resends `shell_environment_policy.set`
   on resume; that behavior is retained in the adapter and passed the live check.
5. **Names and archive.** Threads receive `[kitchen/cook]` via `thread/name/set`.
   Clock-out and close use `thread/archive` after interrupting any active turn.
6. **Escalation instruction.** Codex's bootstrap role now says to request native
   escalation with a concrete justification when required work is sandbox-blocked.
7. **Shorthands.** `astra` maps to `gpt-6-astra` on Codex; Claude's
   `fable`/`sonnet`/`opus` pass through. Known shorthands for the opposite backend
   are rejected. Full model IDs still pass through. Claude folds `ultra` to `max`;
   Codex preserves it. This matches the original kitchen's alias mappings without
   reinstating its restriction against full model IDs.

## Regression evidence

The new rehire, human-approval and name/archive regressions failed against the
unfixed implementation: [red Codex tests](chunk-3-fixes/red-codex.txt).
The effort regression failed because `ultra` reached Claude unchanged:
[red effort test](chunk-3-fixes/red-effort.txt).
The recovery test's new interrupt assertion also failed against a scratch export
of `2b43001`: [red recovery test](chunk-3-fixes/red-recovery.txt).

After the fixes, `just test` passed formatting, clippy with warnings denied,
19 unit tests and 24 integration tests. One real-host unit test remains intentionally
ignored by the regular suite. [Full output](chunk-3-fixes/checks.txt).
`cargo build` passed; `rg -il tmux src` returned only `src/host.rs`.

The deterministic approval test stages auto-review deferral followed by a native
server request. It verifies that the tracked ticket stays active and busy, a blocked
report reaches the sous, and clock-out can still interrupt it. The recovery test
verifies the saved turn is interrupted before an unconfirmable outcome is cleared.

## Live evidence

**Environment persistence:** a separate probe thread printed `PERSISTED-CHUNK3`
before restart and empty output after raw resume with no environment override.
[Before](chunk-3-fixes/env-probe-before.json),
[after](chunk-3-fixes/env-probe-after.json),
[scratch daemon restart](chunk-3-fixes/daemon-restart.txt).
The kitchen worker then wrote and read back its actual environment: agent `worker`,
the correct instance, and the POC `bin/kitchen` executable in PATH.
[Environment file](chunk-3-fixes/environment-file.json),
[acknowledged report](chunk-3-fixes/reports.json).

**Human approval:** a manual turn on the scratch worker requested a bounded write
outside its workspace. For this live test only, the observer passed reviewer `user`
to deterministically exercise the human path; production role/ticket turns still
use `auto_review`. The real native request was visible in the cook's UI and surfaced
as a blocked report, with its turn still pending.
[Request](chunk-3-fixes/native-approval-request.json),
[pane](chunk-3-fixes/approval-pane.txt),
[paused state](chunk-3-fixes/approval-state.json).
The test observer declined the command. The cook reported BLOCKED and did not
write the file. The sous acknowledged both the notification and final report.
[Native completion](chunk-3-fixes/native-approval-completed.json),
[reports](chunk-3-fixes/reports.json).
This is live evidence of human-request handling, not a claim that native auto-review
declined; that transition was staged in the socket regression test.

**Lifecycle:** after a shell command started in the worker, its scratch UI pane was
killed. Rehire refused with “clock it out before rehiring.” Clock-out then succeeded,
and the native archived-thread listing contained `[work/worker]`.
[Refusal](chunk-3-fixes/rehire-refused.json),
[archived worker](chunk-3-fixes/clock-out-archived.json).
A second cook was hired and the kitchen closed; the archived listing contained
`[work/closing]` too. [Archived on close](chunk-3-fixes/close-archived.json).
The approval pane also shows the `[work/worker]` title and the escalation role text.

The scratch UI initially stopped at a `TERM=dumb` confirmation; it was manually
accepted before capturing the visible-session evidence. No automatic popup handling
was added. The previous finding that native interruption can leave an already-started
shell subprocess alive is unchanged; this round does not claim to fix it.

## Cleanup

Both scratch sockets are gone, recorded supervisor/UI/daemon PIDs exited, the
declined file is absent, and global Claude/Codex settings hashes are unchanged.
The user's shared Codex socket remains present. The temporary authentication copy
used by the isolated Codex home was removed after stopping it.
[Cleanup checks](chunk-3-fixes/cleanup.json).
