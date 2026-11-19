# SILENT, pretty output and login-shell launches

Implemented after the separate Chunk 4 commit `886d8ce`.

## Changes

- A cook's exact final message `SILENT` is saved as a quiet report. Notification
  delivery skips it, including after supervisor restart; `kitchen reports` still
  lists it until acknowledged. There is no whitespace trimming or prefix matching.
  The comparison precedes supervisor annotations, so background-work notes can
  remain saved without accidentally notifying. The common cook role permits this
  response only when the ticket explicitly allows it, without a STATUS line.
- Global `--pretty` indents the same JSON result before or after the command name.
  All JSON commands share one formatter, including roles, ls and supervisor replies.
  Default JSON is compact, including peek. Error formatting is unchanged; silent
  hooks, statusline text and interactive execution retain their existing behavior.
  The reference was Swarm's `pc-module/crates/swarm/src/main.rs` and `out.rs`.
- Every agent launches through `bash -lc`. Known session identity variables are
  unset after shell startup; only kitchen-owned overrides and the POC PATH prefix
  are applied. Other user variables remain inherited. Removed `env -i`, the full
  environment copy, saved `launch.sh`, and its now-unused private-write helper.
  Codex tools run in the shared daemon, so their per-thread kitchen identity/PATH
  override remains; its PATH is now read from a fresh login shell at hire/resume.

## Tests

One new SILENT test covers persistence, listing, notification suppression, literal
matching and preservation of background notes, with Codex final-text extraction
checked in the same test. One new pretty test checks flag placement, equality of
parsed JSON, indentation, identical errors and silent hooks. Both failed before
implementation: [SILENT red](output-and-launch/red-silent.txt),
[pretty red](output-and-launch/red-pretty.txt).

The existing child-session/transcript-protection regression and its inherited
`CLAUDE_CODE_MAX_OUTPUT_TOKENS` sentinel remain. A new launch test changes a shell
startup-file sentinel between sous launch and cook hire, while reintroducing a bad
child-session marker in that file. The old launch used the inherited value instead
of reloading it; the new launch sees both updated values and clears the marker.
[Launch red](output-and-launch/red-launch.txt).

`just test` passed fmt, clippy with warnings denied, 22 unit tests and 26 integration
tests (48 total); the two live-host tests remain excluded from the normal suite.
[Full output](output-and-launch/checks.txt). `cargo build` passed.

## Live evidence

The real Claude cook's ticket `94dc111d` and Codex cook's ticket `e46b4d21` explicitly
allowed SILENT. Both final messages were exactly `SILENT`, both reports were saved,
and neither acquired `sent_to` or was acknowledged. A subsequent ordinary Claude
control report was delivered to the live sous, proving notification delivery was
available. [Reports including the control](output-and-launch/live-reports.json),
[remaining quiet reports](output-and-launch/pretty-reports-final.json),
[Codex pane](output-and-launch/pretty-peek.json).

A scratch `BASH_ENV` file supplied the changing sentinel without editing the user's
profile. Small test wrappers recorded selected variables immediately before exec
of the real agents. Successive sous, Claude and Codex launches saw `first`, `second`
and `third`; both known child-session markers were absent, while the inherited
output-token setting stayed `1234`.
[Observed launch values](output-and-launch/launch-observed.json).
Both Claude sessions saved nonempty transcript files:
[paths and sizes](output-and-launch/transcripts.json). The wrappers and selected
test observations are test instrumentation, not production environment snapshots.

Native indented command output: [open](output-and-launch/pretty-open.json),
[roles](output-and-launch/pretty-roles.json),
[reports](output-and-launch/pretty-reports-final.json),
[peek](output-and-launch/pretty-peek.json).

The run used `~/.kitchen-poc/outputs`, a plain folder and an isolated Codex home.
No launch scripts were written. Scratch UI/supervisor/daemon processes exited,
sockets were removed, and the temporary authentication copy was removed. Global
Claude settings and Codex config hashes are unchanged; the user's shared daemon
socket remains present. [Cleanup](output-and-launch/cleanup.json).
