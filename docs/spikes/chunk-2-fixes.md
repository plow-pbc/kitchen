# Chunk 2 review-fix round

Changes follow the review brief, including the later custom Claude statusline
request and the correction distinguishing that line from the host's status bar.
This supersedes the background-work and statusline decisions in the original
Chunk 2 evidence. No push.

## Changed live behavior

Used the default-feature binary with Claude Code 2.1.328, isolated under
`~/.kitchen-poc/k2fix`. Opened `alpha` and `beta` concurrently in plain project
folders under that one home. [Alpha status](chunk-2-fixes/alpha-status.json) and
[beta status](chunk-2-fixes/beta-status.json) show separate supervisors, sessions,
project names and kitchen IDs. Commands from the repository selected each with
`--kitchen alpha` / `--kitchen beta`.

### Restart recovery

The real alpha sous hired `eng --model sonnet --effort low` and ticketed a file
write. A watcher killed only the supervisor after its ticket prompt was confirmed,
then ran `open --detach`. The sous and cook remained alive. The final report was
preserved as `completed`, with the cook's real text and `STATUS: DONE`:

- [Before restart](chunk-2-fixes/restart-before.json): bound prompt
  `bc5ba27a-f5bc-4b23-ac8a-b4aa596ea28a`, ticket
  `ce66e812-f3b7-4cf0-98df-e2e25846e585`.
- [After restart](chunk-2-fixes/restart-after.json): report
  `a7aaec24-101c-43ed-8896-8f0c2e1bf2bb`, outcome `completed`.
- Independent read of `alpha/recovery.txt`: exactly `restart-ok`.

Startup now replays durable hooks first, preserves delivered tickets and their
confirmed prompt bindings, and interrupts only an unconfirmed mid-send ticket.
An unrelated prompt before the ticket marker cannot bind or cancel that ticket.
Pre-check-in exits with outstanding work are checked too. Host liveness runs once
per three seconds, not once per event-loop tick.

### Background work releases the queue

The cook started a real background `sleep 60`. Its Stop produced a completed report
with the remaining task explicitly noted. The next ticket wrote `next.txt` and
completed while the same sleep was still running. Both reports contain that task's
`status:"running"`: [recorded reports](chunk-2-fixes/background-reports.json).
Independent read of `next.txt`: exactly `queue-released`.

The sous was temporarily stopped during this check to hold unread reports, then
continued and acknowledged them. Turn completion does not claim background work
has completed successfully.

### Attach, window names, model and statusline

Ran `kitchen --kitchen alpha attach eng` in a real PTY. It exec'd the host, printed
no JSON, and displayed the cook. Ctrl-b d detached successfully. The
[recorded terminal frames](chunk-2-fixes/attach-eng.txt) show the host bar as:

```text
kitchen  sous  eng
```

[Window inspection](chunk-2-fixes/window-names.txt):

```text
@0 name=sous automatic-rename=0 pane=%0
@1 name=eng automatic-rename=0 pane=%1
```

The cook pane shows **Sonnet 5.5 with low effort**, and the
[launch arguments](chunk-2-fixes/launch-arguments.json) contain
`--remote-control=alpha/eng`, `--model sonnet`, `--effort low`. Names are display
labels only; targeting still uses the pane ID and PID.

Claude's separate statusline retains the user's context/model output and appends:

```text
alpha/eng | eng | idle
```

The [cook pane](chunk-2-fixes/alpha-eng-pane.txt) and attach frames show it running.
Calls to the same wrapper against live state, with a supplied 5% context payload,
recorded these dynamic segments in [statuslines.json](chunk-2-fixes/statuslines.json):

```text
alpha/eng | eng | 8380f79c
alpha | cooks 1/1 | unread 0
alpha | cooks 0/1 | unread 2
```

The wrapper runs the user's configured statusline command with Claude's input on
stdin. The legacy `statusline-segment` is silent. The user's script prints a valid
line then exits 1 when that optional legacy segment is empty; the wrapper preserves
printed output in that case. A failing command without output, missing kitchen,
and other wrapper errors stay silent. Global settings and the user's script were
not edited.

### Foreground process identity and cleanup

Reopened beta in a real terminal. [Recorded identity](chunk-2-fixes/foreground-identity.json)
contains both PID 30685 and process start time 1795055982762235; liveness was true.
`close` terminated that exact process, and its PTY exited with SIGTERM (143).
A regression checks that a mismatched start time cannot pass liveness or signal
that PID.

Both closes returned `{"closed":true}`. [Cleanup evidence](chunk-2-fixes/cleanup.json)
records exited agent/supervisor PIDs, no remaining scratch sockets, and unchanged
hashes for global Claude settings, Codex config and the user's statusline script.
No ck-* server was addressed.

## Validation

```text
just test
  fmt: passed
  clippy --all-targets --all-features -D warnings: passed
  unit tests: 11 passed, 1 ignored
  integration tests: 11 passed
cargo test --all-features handles_windows_and_socket_cleanup -- --ignored
  1 passed
cargo build
  passed
rg -il tmux src
  src/host.rs
```

Regressions cover durable Stops queued while the supervisor is down, real reports
after restart, uncertain sends never resent, the prompt-binding gap, pre-check-in
exit, slow liveness polling, background-work completion, PID reuse, remote naming
and model/effort arguments, multiple folders, explicit kitchen selection with a
relative cook cwd, statusline composition/errors, attach unsupported on a screenless
host, window labels and socket-lock cleanup.

Observed red checks included the old restart outcome (`interrupted` instead of
`completed`), cancelled pre-marker ticket, blocked background report, single-home
collision and noisy legacy segment. Additional recorded red checks restore the
specific faulty behavior then run its regression: [pre-check-in](chunk-2-fixes/dead_cook_before_checkin_reports_queued_work-red.txt),
[liveness](chunk-2-fixes/liveness_checks_run_on_slow_beat-red.txt),
[window names](chunk-2-fixes/window-name-red.txt), [PID identity](chunk-2-fixes/pid-reuse-red.txt).

One additional fix came from the final concurrent run: macOS accepted control
sockets inherited nonblocking mode, so a client connecting before writing got
`Resource temporarily unavailable` and a closed connection. A deterministic
200 ms delayed-request regression failed with BrokenPipe before the fix. Accepted
connections now use blocking mode with the existing two-second read timeout; that
regression passes. This is the only added fix outside the review list.

## Usage/storage changes

Use `kitchen attach NAME`; `hire` accepts `--model` and `--effort`. Ordinary commands
target the current project folder, or `--kitchen NAME` / kitchen ID. A relative
`hire --cwd` is resolved relative to the caller. The embedded skill documents these
commands. State is now `KITCHEN_HOME/kitchens/ID`; the earlier single-kitchen root
layout is left intact, not migrated. Close an old running build before switching.
Socket cleanup is protected by the lifetime lock; device/inode/ctime tracking was
removed as requested. The per-launch statusline was retained per the later head-chef
instruction, replacing item 7's original removal request.
