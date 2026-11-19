# Chunk 2 re-review fixes

This round includes the Fable findings, the regression rerun, the Rust review,
and the head chef's spec edits. It supersedes the automatic peer-report behavior
recorded in the previous parity evidence. No push.

## Routing and everyday commands

Resolution is `--kitchen`, then `KITCHEN_INSTANCE`, then cwd. Outside an agent,
lookup walks ancestors to the nearest registered kitchen, stopping at the Git
root. A new Git kitchen opens at that root; plain folders still work.

Live Claude Code 2.1.328 ran under `~/.kitchen-poc/k2r3`. Opened red and blue from
nested directories, using `open --detach --model sonnet --effort low`. Both panes
show Sonnet 5.5 with low effort. Their separate Git checkouts have the same remote
repository name and share `wiki/review-shared`.

The red cook launched with `--cwd .../external`. It ran `kitchen status` from both
that unrelated folder and its nested folder. Both returned `red` and kitchen ID
`bb18697db5c8edd6`: [cwd output](chunk-2-rereview/cwd-status.json),
[nested output](chunk-2-rereview/nested-status.json),
[visible cook pane](chunk-2-rereview/red-eng-pane.txt).
The integration test also runs outside an agent in a plain project's subfolder,
opens Git projects from subfolders, checks shared wiki identity, and checks explicit
selection overrides the agent instance when sending a reply from another folder.

[`kitchen ls`](chunk-2-rereview/kitchens.json) lists both kitchens with string IDs,
project folders and running supervisors. A [second open](chunk-2-rereview/duplicate-open.txt)
refuses with `kitchen already open; use kitchen attach sous`. Restarting a dead
supervisor still replays durable state before returning that refusal for a live sous.
The sous prompt again says: “Report only what a tool result confirms.”

## Peer tickets

Ticket `5aee77ec` was already `completed` while blue's sous was still busy, with
no reports: [acceptance snapshot](chunk-2-rereview/peer-accepted.json).
Blue answered with its own ticket `2f544ec5`, not a Stop report.

A second test, `f237837d`, asked blue to use the reply command supplied in its
incoming ticket, without giving it the destination in the task text. It issued
`kitchen ticket sous --kitchen 'red' ...`, producing `e8b35ac2`.
The [blue pane](chunk-2-rereview/blue-sous-pane.txt) and
[red pane](chunk-2-rereview/red-sous-pane.txt) show the exchange.
[Blue's final history](chunk-2-rereview/blue-final.json) has no reports;
[red's history](chunk-2-rereview/red-final.json) has only the two cook reports.
No automatic peer-report forwarding or acknowledgement echo remains.

## Recovery, IDs and statusline

Hook ownership is verified while the hook runs, against the launch's stored handle.
The durable event carries the verified execution identity and recording time;
replay does not ask whether the former parent process is still alive. Reset-time
parsing uses that recording time, so a restart cannot move a daily reset forward.
An interrupted send clears busy when no actual prompt is active.

For the live recovery check, ticket `3d24c237` ran `sleep 2` and answered
`LIVE_REPLAY_OK`. The supervisor was killed after prompt binding. Its
[saved Stop](chunk-2-rereview/saved-stop.json) was observed on disk, then the cook's
pane/process was terminated. Restart recovered a **completed** report:
[replay result](chunk-2-rereview/replay-result.json). This also shows the full
32-character stored report ID and its short display form.
Report prefixes extend past eight characters when needed; acknowledgement requires
a unique prefix. A collision regression rejects an ambiguous eight-character
prefix and accepts a longer unique one without acknowledging its neighbor.

With the live supervisor stopped, the statusline returned `user line` with no stderr
in **0.213 seconds**: [record](chunk-2-rereview/statusline-timeout.json).
The kitchen lookup has a 200ms timeout; the user's command remains responsible for
its own execution time. Integration checks cover both an unresponsive supervisor
and an absent socket. Socket setup errors from a client that timed out are contained
to that request instead of terminating the supervisor.

## Regression evidence and simplification

Observed red before the corresponding fixes:

- Instance/subfolder routing: `no kitchen for this folder`.
- Peer acceptance: still `delivered`, active and busy until Stop.
- Saved Stop after cook exit: reported `interrupted`, not `completed`.
- Uncertain-send recovery: busy remained true.
- Reset replay: returned the next day's timestamp instead of the recorded day's.
- Report storage: generated eight characters instead of the full UUID.
- Old statusline implementation: regression took 20.47s and failed the under-1s bound.
- Endpoint lock: failed on run 9 of the parallel unit suite (`supervisor already
  running`). Concurrent process creation can retain an inherited lock descriptor
  until exec. Explicit unlock on endpoint drop fixes it; retaining a duplicate
  descriptor makes the regression deterministic. It is red without the unlock.

Final verification:

```text
just test
  fmt and clippy -D warnings: passed
  unit: 19 passed, 1 intentionally ignored live-host test
  integration: 17 passed
100 parallel-unit-suite repetitions after the unlock fix: passed
cargo build: passed
```

Removed the automatic peer-report spool/forwarding path and the regex dependency
(including its transitive packages). Reset parsing uses the existing date/time
libraries; chrono and chrono-tz remain for calendar and timezone correctness.
The additional requested behavior means source did not shrink overall:
`src/*.rs`, including inline tests, went from 2,591 to 2,773 lines. There are no
unrelated refactors or new dependencies in this round.

Both scratch kitchens closed; all captured agent/supervisor PIDs exited and no
scratch sockets remain. Notes were removed and their shared wiki survived:
[cleanup](chunk-2-rereview/cleanup.json). No ck-* server or Python kitchen command
was used. The user's `.gitignore` is untouched.
