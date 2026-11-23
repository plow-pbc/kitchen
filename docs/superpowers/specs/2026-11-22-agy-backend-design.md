# agy (Antigravity CLI) cook backend: design

Date: 2026-11-22. Status: draft for review. Evidence: `~/.kitchen/kitchens/kitchen-main/notes/`
`research-gemini-backend.md` and `research-agy-paths.md` (spikes on agy 1.5.14, the plonkus/kitchen
prior art and the Rex section). The code names below are from `origin/main` at `f3092e8`.

## §1 Intent and product stage
- **§1.1** A third cook backend that runs Google's Antigravity CLI (`agy`), the interactive TUI, in
  the cook's tmux pane, next to Claude (`src/claude.rs`) and Codex (`src/codex.rs`).
- **§1.2** Experimental and opt-in per hire: `kitchen hire NAME --backend agy`.
  - `session::Backend` gains `Agy`. Its `clap` help and the `Hire` doc string say "experimental".
  - The default stays `claude`.
  - `hire` refuses `sous` on agy, as Codex does.
- **§1.3** Claude and Codex are unchanged. Shared code only gains a seam (§3.1) and a backend
  dispatch (§3.9).
- **§1.4** For Patrick and the sous, in Patrick's own kitchens. agy must already be installed and
  signed in. Kitchen never drives agy's sign-in.

## §2 Behaviour as the sous and head chef see it
- **§2.1 Hire.** After the checks in §4.4, a tmux window runs `agy` in the cook's `cwd`, and Patrick
  sees agy's own UI. The cook is `ready` at its first OSC `idle` (§3.2) after the startup
  `blocked:auth` flash. There is no bootstrap turn: the role loads as rules (§3.3).
- **§2.2 Ticket.** Delivered only while the cook is idle. Kitchen pastes the text with the existing
  first line `Kitchen ticket <short id>`, then presses Enter. The ticket is `delivered` once the
  turn starts and its marker matches (§3.5).
- **§2.3 Report.** On a normal end, the report is agy's full final reply (§3.6), not the one-line
  OSC summary. A reply of exactly `SILENT` is saved without notifying, as for Claude.
- **§2.4 Esc / interrupt.** Esc in the pane, `kitchen press NAME Escape`, or a cancel ends the turn
  `interrupted`. agy fires no Stop hook on Esc; the signal is OSC 7501 `working → idle` with no
  `done` between.
- **§2.5 Permission block and approve.** In `Permissions::Auto`, agy reports
  `blocked:kind=permission` (for example `Approve Bash: touch x`). That becomes `Lifecycle::Blocked`
  ("agy blocked, needs approval: …"). Patrick approves in the pane, or the sous runs
  `kitchen press NAME Enter --expect "Run this command?"`. The next `working` clears the block. In
  `Permissions::Yolo`, agy runs with `--dangerously-skip-permissions` and never blocks.
- **§2.6 Peek and attach.** Unchanged: `peek` reads `Host::screen`, and attach opens the normal
  tmux window, where Patrick types, presses Esc and switches modes as in any agy session.
- **§2.7 Resume after a supervisor restart.** The pane and its status tap (§3.2) outlive the
  supervisor, which catches up from the tap file and the hook spool. After `suspend` and
  `open --resume`, or a dead pane, the UI relaunches with `--conversation <full id>`, verified
  (§3.7).
- **§2.8 Context %.** Shown in `status` and the cook's status line via `Agent.context`, from agy's
  status-line JSON (§3.4).
- **§2.9 Clock-out and §2.10 close.** `clock-out` stops the pane (`Host::stop`) and reports an
  active ticket `interrupted`, as for other backends. `close` deletes the kitchen home, including
  the per-cook folders (§3.3). Nothing under `~/.gemini` is deleted; conversations stay there.

## §3 Design
- **§3.1 The pane-host seam.** `session::Host` already gives `start` (spawn), `screen` (capture),
  `press` (key) and `stop` (kill). It gains two defaulted methods, so `ProcessHost` and the test
  hosts compile unchanged:
  - **`Host::paste(handle, text)`**: a bracketed paste of the text, without Enter. Callers follow it
    with `press(handle, "Enter")`.
  - **`Host::status(handle) -> Vec<ProgramStatus>`**: the program-status records reported since the
    last call, oldest first.

  `ProgramStatus` has Rex's record shape (`com.superlogical.terminal.program_status`): `state`
  (idle, working, done, blocked, error), optional `kind` (permission, question, auth), optional
  decoded `msg`, `app` and `updated_at`.

  Unknown states read as idle and unknown kinds as none, as Rex documents. The adapter reads only
  this type and never sees tmux.
- **§3.2 The tmux implementation (`host::Multiplexer`).**
  - **Status:** `start` adds `pipe-pane -o` into a hidden `kitchen pane-status <file>` filter. It
    keeps only OSC 7501 sequences, buffering escapes split across reads, and appends one JSON
    `ProgramStatus` per line to `agents/<execution>/status.jsonl`, so the file stays small.
  - `Host::status` reads from a saved byte offset. tmux owns the pipe, so the stream survives
    supervisor restarts.
  - The launch env sets `AGY_CLI_OSC7501=on`, because agy's terminal probe fails under tmux.
  - `paste` uses `load-buffer` / `paste-buffer -p`.
  - A tmux-hosted cook viewed in a Rex pane is unaffected: tmux swallows the OSC.
- **§3.3 The per-cook kitchen folder.** The adapter writes `agents/<execution>/agy/` and passes it
  with `--add-dir`. The cook's `cwd` stays untouched; the spike confirmed agy writes nothing there.
  The folder holds:
  - **`.agents/hooks.json`:** `SessionStart`, `PreInvocation`, `Stop`, plus `PreToolUse` and
    `PostToolUse` for progress. Each runs `<kitchen>/bin/kitchen hook --marker --agy`. Commands
    must print nothing, because a hook printing `{}` denies the tool.
  - **`.agents/rules/kitchen-role.md`:** front matter `trigger: always_on`, then
    `plugin/roles/<role>.md` plus agy-specific lines.
  - **`.agents/mcp_config.json`:** reserved, not written in v1 (§7.1).

  agy also reads the `cwd`'s `AGENTS.md`, as Claude reads project files; that is accepted.
- **§3.4 Session-only `--settings`.** The adapter writes `agents/<execution>/agy-settings.json` and
  passes its path. agy validates the keys strictly and never saves them.
  - **`trustedWorkspaces`:** the `cwd`, the kitchen folder and the `shared_dirs`. This avoids the
    trust dialog without touching `settings.json`.
  - **`permissions.allow`:** the notes and wiki rules, as in Claude's `allow_rules`.
  - **`statusLine`:** `{"command": "<kitchen>/bin/kitchen statusline"}`. The existing
    `statusline::run` already stores `context_window.used_percentage` in
    `agents/<execution>/context.json`. It is extended to record `conversation_id` and
    `agent_state` (§3.7).
  - **`agentMode`:** unset, so agy's default Auto applies.
- **§3.5 Turn and ticket matching.**
  - A pane holds one cook, so the pane identifies the stream.
  - Prompt ids are kitchen's:
    - `deliver` returns `Some(ticket id)`;
    - a turn Patrick types himself gets `agy:<conversationId>:<n>`, numbered from `PreInvocation`
      hooks with `invocationNum == 0`.
  - Facts:
    - **OSC `working`** → `TurnStarted`.
    - **The first `PreInvocation`** of a turn → `Prompt`, with its tickets taken from
      `lastUserInput` lines starting `Kitchen ticket `. The ticket moves to `delivered` only when a
      marker matches.
    - **OSC `done`**, then the `Stop` hook whose `lastUserInput` holds the same marker →
      `TurnFinished` `completed`. `Stop` is the authoritative end: it carries `conversationId` and
      `lastUserInput`. OSC `done` alone triggers a short wait for it.
    - **OSC `idle` with no `done` since `working`** → `TurnFinished` `interrupted`.
    - **OSC `blocked:permission`** → `Blocked`. **`blocked:question`** → `Blocked` with
      `NEEDS_CONTEXT` guidance.
    - **OSC `error`**, with its `Stop` → see §4.2.
  - Hooks reach `claude::hook`'s spool unchanged, gated by `KITCHEN_EXECUTION` and
    `Handle::owns_hook`. The spooled event is tagged `"backend":"agy"`, and a new `agy::signals`
    decodes it (camelCase `hookEventName`).
- **§3.6 Final-reply reader**, ported from plonkus/kitchen `_agy_summary`.
  - It reads the Stop payload's `transcriptPath` (`…/transcript_full.jsonl`) and returns the last
    non-empty string `content` of a `PLANNER_RESPONSE` since the turn's `USER_INPUT`.
  - It never panics. It falls back to the OSC `done` message (first line only), then to "turn
    finished without a report".
  - The path feeds `Lifecycle::Transcript`.
- **§3.7 Resume by full conversation id, verified.** `Agent.session` holds agy's `conversationId`
  (from the first hook or status-line record).
  - `launch(resume = true)` adds `--conversation <full uuid>`. `reopen` fails, and so starts fresh,
    if `~/.gemini/antigravity-cli/conversations/<id>.db` is missing.
  - The first `conversation_id` seen after launch must equal the saved id (§4.3). agy treats an
    unknown or partial id as a warning and starts a new conversation.
  - `SessionStart` does not fire after a resume, so `Started` comes from the status line.
  - Model and mode are not kept across a resume; the launch flags reapply them.
- **§3.8 Launch flags.**
  - Base command: `agy --add-dir <kitchen folder> --add-dir <notes> --add-dir <wiki> --settings
    <file>`.
  - Optional: `--model`, `--effort low|medium|high|xhigh|max`, `--dangerously-skip-permissions`
    (Yolo), `--conversation <id>`.
  - `Backend::model` passes agy ids through and refuses Claude and Codex shorthands with the
    existing error. `Backend::effort` maps `ultra` to `max`.
  - No `-i`: the role comes from rules, so plonkus's `< /dev/null` workaround and role footer are
    not needed.
- **§3.9 Wiring.** `Supervisor` gains an `agy: agy::Agy` field and a third `adapter()` arm.
  `Supervisor::hook` dispatches on the spooled event's `backend`. `agy::Agy` implements `Adapter`:

  | Method | Behaviour |
  |---|---|
  | `hire` | returns the UI launch |
  | `turns_outlive_ui` | false |
  | `accepts_tickets` | ready, idle and not blocked |
  | `deliver` | `Host::paste`, then `press("Enter")` |
  | `context` | `context::read` |
  | `poll` | turns `Host::status` records into facts |

  `poll` needs the host's records: either `poll` takes the host, or the supervisor passes the
  records in. The chunk decides.
- **§3.10 Ignoring the user's own agy sessions.** Hooks live only in the kitchen folder, so a
  plain `agy` never loads them. The hook still no-ops without `KITCHEN_EXECUTION` and
  `KITCHEN_INSTANCE`, and when `owns_hook` fails, as Claude's does. The status line does the same.
- **§3.11 Deliberately not done.**
  - No ACP (`agy acp`), no Hydra or other proxy, no kitchen-written pane renderer.
  - No writes to `~/.gemini` global config (`settings.json`, `config/hooks.json`,
    `config/mcp_config.json`, plugins).
  - No remote-control, `-p`/stream-json or agy sous.

## §4 Failure handling
- **§4.1 Undocumented-format drift.** Google documents neither the OSC 7501 payload nor the
  status-line JSON.
  - Fixture tests pin bytes and JSON captured from agy 1.5.14.
  - At runtime the adapter records `agy --version` at hire. It raises a `Lifecycle::Notice` ("agy
    <version> status format not recognised (kitchen tested 1.5.14); turn tracking may be wrong")
    when either holds:
    - a cook is `working` for 120 s with no status record;
    - the status-line JSON lacks `context_window`.
  - Interrupt detection then falls back to the Stop hook plus the `esc to cancel` screen marker.
- **§4.2 `state=error`.** For example "agent executor error: … blocked" from a filtered reply.
  agy also fires `Stop`. The result is `TurnFinished` `failed`, with the OSC message and the
  transcript's last `ERROR_MESSAGE`. The cook stays ready, and the sous decides whether to retry.
- **§4.3 Resume-id mismatch.** If the observed `conversation_id` differs from the saved one:
  - the adapter emits `RecoveryFailed`, and active tickets are reported `interrupted` ("agy
    started a new conversation; history not restored");
  - `Agent.session` takes the new id, so the cook is not left pointing at a dead conversation.
- **§4.4 agy missing or signed out.**
  - `hire` and `launch` fail before tmux, naming the PATH searched, as Claude's check does.
  - Sign-in check: `agy models` must exit 0 and list a model; otherwise "agy is not signed in; run
    agy once and sign in".
  - A `blocked:kind=auth` that persists past startup becomes `Blocked`.
- **§4.5 The model ignores kitchen instructions or tools.** A turn with no report text gets the
  fallback (§3.6). A reply without a STATUS line is passed through as is, as for other backends.
  Roles name commands exactly, since the spike saw flash-low substitute a shell `find`. The
  default model choice is §6.3.
- **§4.6 The status tap is lost.** If `pipe-pane` dies, `Host::status` returns nothing new.
  Detection falls back to hooks, so `Stop` still ends turns. A `peek` that shows `? for shortcuts`
  with the agent `busy` and no Stop for 30 s reports `interrupted`.

## §5 Testing
- **§5.1 Unit tests with fixtures, in `src/agy.rs` and `host.rs`.** They cover:
  - the OSC 7501 parser: every state and kind, base64 `msg`, a split escape, noise bytes;
  - decoding agy hook payloads into facts, ticket-marker matching, and the `working → idle`
    interrupt rule;
  - the final-reply reader: a pinned `transcript_full.jsonl`, non-string content, a missing file;
  - status-line `conversation_id` and percent extraction;
  - launch argument and settings-file shape, model and effort mapping, and resume mismatch.
- **§5.2 Supervisor tests.** A `ScreenHost`-style fake `Host` replays fixture `ProgramStatus`
  records and spooled hooks. It covers deliver → working → done/Stop → report, plus the
  interrupted, blocked → approved and error paths, and a restart from a saved offset with no
  duplicate reports.
- **§5.3 Live e2e (opt-in, not CI).** A throwaway kitchen on a private tmux socket, with
  `--backend agy` on the cheapest model and one-line prompts. It covers:
  - hire → ticket → report, Esc, block → `press Enter`, two cooks at once;
  - `suspend` / `open --resume` with history checked, then clock-out and close.

  It asserts that the md5 of `~/.gemini/antigravity-cli/settings.json` is unchanged. Each run
  leaves one conversation under `~/.gemini`; that is documented, and it is not deleted.

## §6 Out of scope / later
- **§6.1** A native Rex `Host` implementation: its `status` comes from `program_status_changed`,
  `paste` is a `block.event` paste, `screen` is `rex capture`, and `stop` is block close. The §3.1
  seam is the only preparation.
- **§6.2** An agy sous.
- **§6.3** Choosing a default agy model (agy's own default is `gemini-4-neon-high`). v1 uses agy's
  default unless `--model` is given.
- **§6.4** Clean-room agy cooks, company-skill linking (`link_company_skills`) and remote control.

## §7 Open questions (recommended answers)
- **§7.1 Kitchen MCP server for agy cooks?** `main` has no kitchen MCP channel: Claude tickets go
  through Claude's messaging socket (`crossSessionInbound`). **Recommend: none in v1.** Tickets go in
  by paste and reports come out by Stop hook. Keep `.agents/mcp_config.json` and
  `permissions.allow mcp(...)` as the documented place if a server is added.
- **§7.2 Ticket marker:** the research suggested `[kitchen-ticket ID]`. **Recommend the existing
  `Kitchen ticket <short id>` first line**, which `claude::decode` and Codex delivery already use,
  so matching code and the role text stay shared.
- **§7.3 The project's own MCP servers and rules.** A cook's `cwd` may carry
  `.agents/mcp_config.json`, which agy loads; it has no flag like Claude's
  `disabledMcpjsonServers`. **Recommend: allow in v1, and say so in `--backend agy` help.**
  Revisit if a project server holds sous-only credentials.
- **§7.4 The kitchen folder is writable by the cook,** because `--add-dir` makes it a workspace
  and the agent could edit its own hooks or rules. **Recommend accepting this for an experimental
  backend**, and rewriting the folder on every launch.
- **§7.5 Ready signal:** OSC `idle` or the `? for shortcuts` screen marker. **Recommend OSC
  `idle`** after the first non-auth record, with the marker as a 20 s fallback.
- **§7.6 Delivery while agy queues:** agy queues typed messages during a turn. **Recommend
  delivering only when idle** (`accepts_tickets`), matching Claude, and never using
  `Send Immediately`.

## Chunks

### Global Constraints
- **Product stage:** an experimental, opt-in backend for an internal tool, used in Patrick's own kitchens. Size the review bar to that: correctness and safety of the shared code paths matter most; agy-only polish can wait.
- **No regressions:** Claude and Codex behaviour is unchanged. `just test` passes on every chunk, and existing tests are not loosened to make room.
- **Hands off agy's global state:** never write `~/.gemini` global config (`settings.json`, `config/hooks.json`, `config/mcp_config.json`, plugins), never drive sign-in, and never delete conversations. Everything per cook lives under the kitchen home.
- **Not in scope anywhere:** ACP, Hydra or any proxy, a kitchen-drawn pane, or an agy sous (§3.11).
- **Shared code stays small:** the seam is two defaulted `Host` methods (§3.1) plus a backend dispatch (§3.9). No refactors of the Claude or Codex adapters beyond what the dispatch needs.
- **Live testing:** only throwaway kitchens under a temp `KITCHEN_HOME`, on private tmux sockets, on agy's cheapest model with one-line prompts. Never touch a running kitchen or Patrick's Rex sessions. Assert that the md5 of agy's `settings.json` is unchanged after each run.
- **Pinned formats:** every parser of undocumented agy output (OSC 7501, hook payloads, status-line JSON, `transcript_full.jsonl`) has a fixture captured from agy 1.5.14.

### Chunk 1: Pane-host seam and the tmux status tap
Implements: §3.1, §3.2, §4.6 (tap side)
Interfaces: consumes `session::Host`, `host::Multiplexer` · produces `Host::paste`, `Host::status`, the `ProgramStatus` type, the hidden `kitchen pane-status` filter and `agents/<execution>/status.jsonl`
Done when:
- unit tests for the OSC 7501 parser pass (every state and kind, base64 `msg`, a split escape, noise bytes);
- a test against a private tmux socket shows a printed OSC 7501 sequence arriving through `Host::status`, a paste arriving in the pane, and the offset surviving a re-read;
- `just test` passes.

### Chunk 2: `--backend agy` hire and launch
Implements: §1.2, §2.1, §3.3, §3.4, §3.8, §3.10, §4.4
Interfaces: consumes Chunk 1's `Host` · produces `session::Backend::Agy`, the per-cook kitchen folder, the settings file, and the launch arguments used by Chunks 3–4
Done when:
- unit tests cover the launch arguments, the settings-file shape, model and effort mapping, the `sous` refusal, and the not-installed / not-signed-in errors;
- `kitchen hire --help` marks agy experimental;
- in a throwaway kitchen, `kitchen hire gem --backend agy` opens agy's own UI and the cook reaches `ready`, with no trust dialog and an unchanged `settings.json` md5.

### Chunk 3: Turns, tickets, reports, interrupts and blocks
Implements: §2.2–§2.5, §3.5, §3.6, §3.9, §4.2, §4.5
Interfaces: consumes Chunks 1–2, the hook spool (`kitchen hook --marker`), `Handle::owns_hook` · produces `agy::Agy: Adapter`, `agy::signals`, the final-reply reader
Done when:
- supervisor tests with a fake `Host` replaying fixture records and spooled hooks cover deliver → working → done/Stop → report, interrupted (`working → idle`), blocked → approved, error, `SILENT`, and one report per turn;
- in a throwaway kitchen: a ticket gets agy's full final reply as its report; Esc mid-turn gives an `interrupted` report and the next queued ticket runs; a permission prompt shows as blocked and `kitchen press gem Enter` clears it.

### Chunk 4: Resume, context % and drift handling
Implements: §2.7, §2.8, §3.7, §4.1, §4.3, §4.6 (fallback side)
Interfaces: consumes Chunks 1–3, `statusline::run`, `Agent.session`, `Agent.context` · produces verified resume, `conversation_id` recording, the drift notice
Done when:
- tests cover resume-id match and mismatch (`RecoveryFailed`, tickets `interrupted`, the new id saved), the drift notice, and the lost-tap fallback;
- in a throwaway kitchen: `status` shows the agy cook's context %; after `suspend` and `open --resume` the cook continues the same conversation (it recalls an earlier message); a supervisor restart mid-turn produces exactly one report.

### Chunk 5: End-to-end check and docs
Implements: §5.3, §2.9–§2.10, §7.3 (help text)
Interfaces: consumes Chunks 1–4 · produces the opt-in live e2e script, README and using-kitchen skill lines
Done when:
- the e2e script's output shows, on two agy cooks at once: hire → ticket → report, Esc, block → `press Enter`, suspend / resume with history, clock-out and close, plus the unchanged `settings.json` md5;
- the README and the using-kitchen skill describe `--backend agy` as experimental, including what it needs (agy installed and signed in) and the §7.3 note about project MCP servers.
