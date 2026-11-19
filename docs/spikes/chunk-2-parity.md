# Chunk 2 parity round

This round follows the separately committed review-fix round (`d1a6cbc`). It
implements the fourteen items in the parity brief. No push. Live checks used
Claude Code 2.1.328 and private servers under `~/.kitchen-poc/k2par2`.

## Stuck states: regression and live evidence

| Finding | Fix and observed result |
| --- | --- |
| Session switches wedge an agent | Stable launch identity plus owning-process validation identifies the cook; SessionStart can change its conversation ID. Live `/clear` on both cook and sous was followed by successful ticket/report delivery. |
| Child-session marker disables transcripts | Launch scrubs child/parent/session identity markers while retaining user settings. Open was deliberately invoked with `CLAUDE_CODE_CHILD_SESSION=1`; both agents saved transcripts. |
| Paused cooks never resume | `unpause NAME` clears the pause. Explicit reset timestamps and recognized reset text schedule automatic release; unknown reset text remains paused. |
| Failed inbox sends leave busy set | The uncertain ticket is reported interrupted, active/busy/prompt binding is released, and the queue can proceed. The actual missing-socket regression was red before this change. |
| Direct turns discard tickets and vanish | Direct cook turns produce untracked reports. An existing ticket's prompt binding remains intact; its later Stop produces its own report. |

[Session identity records](chunk-2-parity/session-identities.json) contain selected
fields from actual status output. The cook's execution stayed
`d7a0f1b1-b20e-473d-8328-8a02a3dec3fe`; `/clear` changed its conversation to
`c9287685-21ec-4734-b5a4-070aceaa8761`. Ticket `7bd6b8ea` then wrote `after.txt`
containing `after-clear` and completed. The [cook pane](chunk-2-parity/red-eng-pane.txt)
shows the clear, new ticket and result.

A direct head-chef turn was typed into that real pane. It answered `MANUAL_OK`;
[report `80ca7830`](chunk-2-parity/red-reports.json) has `ticket:null`, outcome
`completed`, context usage, and is acknowledged. The regression also exercises a
manual turn while another ticket is bound, then the original ticket's later Stop.
After clearing the sous, ticket `75bd11ab` reported `AFTER_SOUS_CLEAR`; the new sous
conversation received and acknowledged report `36cbe55d`.

[Pause records](chunk-2-parity/pause-cases.json) are selected fields from actual
scratch state. StopFailure events were deliberately staged in the scratch event
spool; this did not induce a real account limit. With the sous temporarily stopped
to prevent it intervening:

- A reset timestamp four seconds ahead held ticket `b26db185` queued, then the real
  cook returned `AUTO_UNPAUSED` after automatic release.
- A pause without a reset held `6cd033dd` queued. `kitchen unpause eng` returned
  `{"unpaused":"eng"}`; the real cook then returned `MANUAL_UNPAUSED`.

The sous was continued and acknowledged both. The parser also tests clock times,
explicit dates, IANA timezones, UTC and structured timestamps. Unrecognized strings
are not interpreted as a guessed reset.

### Hook ownership detail

The live run exposed that Claude adds `CLAUDE_CODE_CHILD_SESSION` to normal hook
subprocesses too. Rejecting hooks on that flag blocked legitimate startup. The
flag is therefore scrubbed at launch, not used as the hook gate. The supervisor
checks the hook's process ancestry against the owning agent executable and rejects
a nested instance before accepting a session change. The fake agent now emulates
Claude's hook environment; restoring the bad filter produces the recorded
[red regression](chunk-2-parity/hook-child-marker-red.txt). A separate process test
runs a nested copy of the same executable and confirms it is rejected.

## Daily workflow

- [Compact status](chunk-2-parity/red-compact.json) lists state, role, active ticket,
  queued count, unread count, ctx %, and pause deadline, without history. The live
  two-agent output was **507 bytes**, versus **5,176 bytes** with `status --full`.
- Context occupancy comes from the latest assistant usage in the transcript:
  input + cache creation + cache read, excluding output tokens. Capacity comes from
  Claude's statusline payload. For example, the post-clear cook status recorded
  **44,939 / 1,000,000 = 4%**. Reports snapshot the available usage at Stop; missing
  transcript usage or capacity stays unknown. The first peer reply had no usage
  available at Stop; a later [peer status](chunk-2-parity/blue-compact.json) reads
  its transcript and shows 3%.
- [Peek output](chunk-2-parity/peek-full.json) is pretty JSON with a `lines` array
  and busy/idle verdict. The live host test generated 250 lines and returned
  `screen lines: recent=144 full=250`, proving `--full` reaches scrollback.
- [Help](chunk-2-parity/help.txt), [hire help](chunk-2-parity/hire-help.txt), and the
  [unknown-cook error](chunk-2-parity/unknown-cook.txt) show descriptions and next
  actions, including available cooks. Invalid-role errors list valid roles.
- [`roles`](chunk-2-parity/roles.json) returns `eng`, `reviewer`, `qa`, `_default`.
  The default is `_default`; all roles share `plugin/roles/cook.md`. The obsolete
  `review` role is removed, including its previously materialized plugin file.
- Agent launches export project-local `KITCHEN_WIKI` and `KITCHEN_NOTES`. Observed
  launch values were under `k2par2/kitchens/2d1ce5459ff81b18/wiki` and `/notes` for
  both sous and cook. The [cleanup record](chunk-2-parity/cleanup-memory.json)
  confirms a wiki file survived close and notes were removed. The integration
  test additionally reopens the same project and checks persistence.
- The sous prompt ports the existing boundary/relay test, memory, spec/chunk/review
  workflow, three-round cap, verification standard, head-chef communication and PR
  rules. It uses full-text tickets and reports/ack, with briefs only for shared or
  long-lived material. There are no channel or nested-kitchen instructions.
- Ticket/report IDs are eight characters. Public history and acknowledgement also
  accept/display short forms of older IDs; launch/session UUIDs retain their
  separate identity purpose.

### Sous-to-sous transport

From the red project, ran:

```sh
kitchen ticket sous --kitchen blue 'Transport check: reply with exactly PEER_OK. No investigation, tools or hiring are needed. Your Stop report returns automatically; do not send a new ticket as a reply.'
```

It returned ticket `00442a97`. The [blue sous pane](chunk-2-parity/blue-sous-pane.txt)
shows `Message from @red/sous` and `PEER_OK`. Its Stop report was durably delivered
to the origin's event spool, then pushed to the red sous and acknowledged there.
[Report `8be9418c`](chunk-2-parity/red-reports.json) names `blue/sous`; exactly one
peer report exists. Responses are reports, not new tickets, preventing echo loops.
The test backend exercises the same two-kitchen route and acknowledgement.

## Verification and cleanup

```text
just test
  cargo fmt --check: passed
  clippy --all-targets --all-features -D warnings: passed
  unit: 17 passed, 1 ignored
  integration: 14 passed
cargo test --all-features handles_windows_and_socket_cleanup -- --ignored --nocapture
  screen lines: recent=144 full=250
  1 passed
cargo build
  passed
rg -il tmux src
  src/host.rs
```

Before implementation, regression tests failed for the session switch, child marker,
expired pause, failed-send busy flag and discarded manual-turn ticket. Existing
restart, delivery, nested-session, socket, identity and queue tests still pass.
The final live runs validate user-visible behavior separately from these tests.

Both closes returned `{"closed":true}`. The [cleanup record](chunk-2-parity/cleanup-memory.json)
confirms agent/supervisor exit, no remaining sockets in either parity scratch root,
and unchanged hashes for global Claude settings, Codex config and the user's
statusline script. No Python-kitchen command or ck-* server was used.

Implementation choices: peer responses use the existing durable event-spool
mechanism, not SendMessage or a second ticket; hook ownership uses process ancestry
because session IDs change and child markers also appear on legitimate hooks.
These choices implement the requested behaviors without changing the brigade model.
