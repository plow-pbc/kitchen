# agy (Antigravity CLI) cook backend: design

Date: 2026-11-22, revision 2 (after spec review round 1). Status: draft for review.

Evidence: `~/.kitchen/kitchens/kitchen-main/notes/research-gemini-backend.md` and
`research-agy-paths.md`, covering spikes on agy 1.5.14, the plonkus/kitchen prior art and Rex. The
round-1 isolation and submit spikes are summarised in §3.3 and §3.6. Code names are from
`origin/main` at `f3092e8`.

## §1 Intent and product stage
- **§1.1** A third cook backend that runs Google's Antigravity CLI (`agy`), the interactive TUI, in
  the cook's tmux pane, next to Claude (`src/claude.rs`) and Codex (`src/codex.rs`).
- **§1.2** Experimental and opt-in per hire: `kitchen hire NAME --backend agy`.
  - `session::Backend` gains `Agy`; the `clap` help and the `Hire` doc string say "experimental".
  - The default stays `claude`.
  - `hire` refuses `sous` on agy, as Codex does.
- **§1.3** Claude and Codex behaviour is unchanged. Shared code gains only defaulted `Host` and
  `Adapter` methods (§3.1, §3.7), one `Delivery` result type, and a backend dispatch.
- **§1.4** For Patrick and the sous, in Patrick's own kitchens. agy must already be installed and
  signed in; kitchen never drives agy's sign-in. When agy's behaviour is uncertain, the backend
  refuses or pauses rather than guessing.

## §2 Behaviour as the sous and head chef see it
- **§2.1 Hire.** `hire` fails before any pane opens when:
  - agy is missing or signed out (§4.4);
  - any folder agy would scan holds unmanaged MCP servers, plugins, sidecars or hooks (§3.3);
  - a global agy hook exists (§3.3).

  Otherwise a tmux window runs `agy` in the cook's `cwd`, and Patrick sees agy's own UI. The cook
  becomes `ready` only on positive evidence (§3.6). The role loads as rules, so there is no
  bootstrap turn.
- **§2.2 Ticket.**
  - Kitchen delivers a ticket only when the pane is verified idle with an empty input line (§3.6).
    Otherwise the ticket stays `queued`.
  - The pasted text starts with the existing marker line `Kitchen ticket <short id>`.
  - The ticket becomes `delivered` only when agy acknowledges that exact first line (§3.7). Kitchen
    never resends a ticket on its own.
- **§2.3 Report.** On a normal end, the report is agy's full final reply for that turn (§3.9). A
  reply of exactly `SILENT` is saved without notifying, as for Claude.
- **§2.4 Esc / interrupt.** Esc in the pane, `kitchen press NAME Escape --expect "esc to cancel"`, or
  a cancel ends the turn `interrupted`. The signal is OSC 7501 `working → idle` with no `done` (§3.8).
- **§2.5 Permission block and approve.**
  - In `Permissions::Auto`, agy reports `blocked:kind=permission` (for example
    `Approve Bash: touch x`). That becomes `Lifecycle::Blocked`: "agy blocked, needs approval: …".
  - Patrick approves in the pane, or the sous runs
    `kitchen press NAME Enter --expect "Run this command?"`. The next `working` clears the block.
  - In `Permissions::Yolo`, agy runs with `--dangerously-skip-permissions` and does not block.
- **§2.6 Peek and attach.** Unchanged: `peek` reads `Host::screen`, and attach opens the tmux window.
- **§2.7 Resume after a supervisor restart.**
  - The pane and its status tap outlive the supervisor. The supervisor resumes from the checkpoint
    it saved (§3.8).
  - After `suspend` and `open --resume`, or a dead pane, the UI relaunches with
    `--conversation <full id>`, which is then verified (§3.10).
- **§2.8 Context %.** Shown in `status` and the cook's status line via `Agent.context` (§3.5).
- **§2.9 Clock-out and §2.10 close.**
  - `clock-out` stops the pane (`Host::stop`) and reports an active ticket `interrupted`.
  - `close` deletes the kitchen home, including the per-cook folders.
  - Nothing under `~/.gemini` is deleted; conversations stay there.

## §3 Design
- **§3.1 Pane-host seam.** `session::Host` already has `start`, `screen`, `press` and `stop`. It gains
  three defaulted methods, so `ProcessHost` and the test hosts compile unchanged:
  - **`Host::paste(handle, text)`:** a bracketed paste without Enter.
  - **`Host::status(handle, from) -> Result<Tap>`:** the `ProgramStatus` records after byte offset
    `from`, plus the new offset.
  - **`Host::cursor(handle) -> Result<(u16, u16)>`:** the cursor position.

  `ProgramStatus` mirrors Rex's record (`com.superlogical.terminal.program_status`): `state`, an
  optional `kind`, an optional decoded `msg`, and `app`. Its parser is strict:
  - it accepts only the grammar captured from agy 1.5.14 (§4.1);
  - `state` must be idle, working, done, blocked or error;
  - `kind` must be permission, question or auth.

  Anything else is a `TapIncompatible` record, never `idle`.
- **§3.2 tmux implementation (`host::Multiplexer`).**
  - **Status tap:** for agy launches only, `start` adds `pipe-pane -o` into a hidden
    `kitchen pane-status <file>` filter. The filter keeps only OSC 7501 sequences, buffering escapes
    split across reads, and appends one JSON record per line.
  - **One file per pane:** the file is `agents/<execution>/status-<pane id>-<pid>.jsonl`, so records
    from an earlier pane can never be read as current.
  - **Lost tap:** `#{pane_pipe}` reports whether the pipe is alive. If it is not, `status` returns
    `TapLost`.
  - **Env:** the launch sets `AGY_CLI_OSC7501=on`, because agy's terminal probe fails under tmux.
  - **Paste:** `paste` uses `load-buffer` / `paste-buffer -p`.
  - A tmux-hosted cook viewed in a Rex pane is unaffected, because tmux swallows the OSC.
- **§3.3 Isolation: kitchen's folder only, and refusal for anything unmanaged.**
  - **Spike result (agy 1.5.14):** no per-session exclusion exists.
    - **Untrusted cwd:** with the `cwd` left out of `trustedWorkspaces`, agy offers only "trust" or
      "exit".
    - **Deny rules:** `permissions.deny mcp(srv/*)` still starts the server.
    - **`--settings`:** rejects `mcpServers`, `hooks` and `plugins` as unknown keys.
    - **Plugin switches:** they live only in global `config.json`.
  - **What agy loads:**
    - `.agents/` and the alias `.agent/` in the `cwd`, in every ancestor of the `cwd`, and in each
      `--add-dir`. The walk went past the nearest git root and up from a plain folder; I saw no stop
      within the scratch tree.
    - Plugins at `<dot dir>/plugins/<name>/` marked by `plugin.json` or
      `.antigravity-plugin/plugin.json`, whose MCP servers are namespaced `<plugin>_<server>`.
    - The not-loaded list for v1.5.14: `.antigravity/`, `.gemini/settings.json`,
      `.gemini/mcp_config.json`, `.mcp.json`, and a `.agents/plugins.json` listing.
  - **Startup behaviour:** MCP servers start lazily (first prompt or `/mcp`) and inherit the pane's
    env, `KITCHEN_*` included. Workspace hooks run with that env too.
  - **Rule:** before `start`, both `hire` and `launch` scan every root agy scans. The roots are the
    `cwd`, each `--add-dir` (the kitchen folder, notes, wiki), and every ancestor of each up to `/`.
    In each root's `.agents/` and `.agent/`, they look for:
    - `mcp_config.json`, `hooks.json`, `plugins/`, `plugins.json`, `sidecars.json`, `sidecars/`;
    - `.gemini-plugin/` and `.antigravity-plugin/` markers.

    Any hit outside kitchen's own folder refuses the launch. The error names each file, for example:
    "agy would load project hooks from /p/.agents/hooks.json; kitchen cannot exclude them for one
    session. Remove or move them, or use a Claude or Codex cook."
  - **Allowed:** rules, skills, workflows and agent text (`AGENTS.md`, `GEMINI.md`,
    `.agents/rules|skills|workflows|agents`). Claude cooks read project text the same way.
  - **Cross-check:** `agy --add-dir … -p "/hooks"` lists the hooks agy will actually load, without
    starting MCP or a turn. Any hook whose command is not kitchen's refuses the launch. This catches
    discovery paths the file scan misses.
  - **Global state:**

    | Item | Location | Action |
    |---|---|---|
    | hooks | `~/.gemini/config/hooks.json`, the legacy `~/.gemini/antigravity-cli/hooks.json`, hooks inside plugins | **refuse**; they run in every cook with kitchen's env and can rewrite turn ends |
    | MCP servers | `~/.gemini/config/mcp_config.json` | **warn**, named in the hire output (the user's own tools, as Claude cooks keep user MCP) |
    | non-built-in plugins | `agy plugin list --json` | **warn**, named in the hire output |

    Built-in plugins (`swarm`) are ignored.
  - **The kitchen folder** `agents/<execution>/agy/` holds only `.agents/hooks.json` and
    `.agents/rules/kitchen-role.md` (`trigger: always_on`: the role from `plugin/roles/<role>.md`
    plus agy lines). It is rewritten on every launch. Hook commands run
    `<kitchen>/bin/kitchen hook --marker --agy`, and they must print nothing, because `{}` denies
    the tool.
- **§3.4 Session-only `--settings`** (`agents/<execution>/agy-settings.json`). agy validates the keys
  strictly and never saves them.
  - **`trustedWorkspaces`:** the `cwd`, the kitchen folder and the `shared_dirs`.
  - **`permissions.allow`:** the notes and wiki rules, as in Claude's `allow_rules`.
  - **`statusLine`:** `{"command": "<kitchen>/bin/kitchen statusline"}`.
  - **MCP:** no kitchen MCP server and no MCP plumbing in v1.
- **§3.5 Status line, validated.**
  - `statusline::run` today trusts env and payload (`src/statusline.rs:58`). For agy cooks it
    accepts a payload only if all of these hold:
    - `KITCHEN_EXECUTION` names an agy agent;
    - the agent's `Handle::owns_hook(host, parent_pid)` holds;
    - payload `cwd` equals `Agent.cwd`.
  - It then writes `agents/<execution>/status-line.json`:
    `{conversation_id, used_percentage, agent_state}`.
  - The percent feeds `context.json`. The id is only *reported*: the adapter compares it with
    `Agent.session` (§3.10). Only the adapter sets `Agent.session`, from owned hooks and status
    lines.
  - A nested `agy` the cook starts inherits the env, but fails the ownership and `cwd` checks.
    `ANTIGRAVITY_CONVERSATION_ID` joins `session::SESSION_VARS`.
- **§3.6 Safe submit and owned readiness.** A ticket is pasted only when every check holds:
  - **Tap:** the last tap record is `idle` or `done`, none arrived after it, and none is pending
    from the current poll.
  - **Screen:** two `Host::screen` captures 300 ms apart are identical, and their last non-blank
    lines are exactly:
    - a rule line of `─`;
    - a prompt line that is `>` alone;
    - a rule line;
    - a footer that starts with `? for shortcuts`.
  - **Cursor:** `Host::cursor` sits at column 2 of the prompt row.

  Spike evidence:
  - a draft (`> abc draft`) hides the footer and moves the cursor;
  - modals (`?` help, `/mcp`, permission menus) replace the area and end with a `Keyboard:` or
    `↑/↓` line;
  - a long paste shows `[Pasted text #1 N chars]`.

  Any other state leaves the ticket `queued`. After the paste and before Enter, the composer must
  show `> Kitchen ticket <short id>` as its first line. If it does not, kitchen does not press
  Enter: the ticket is reported `interrupted` ("delivery not confirmed; an unsent draft may remain
  in the pane"), and the agent is paused. `ready` uses the same tap and screen test, so the startup
  `blocked:auth` record never counts as ready.
- **§3.7 Host access and pending acceptance.**
  - `Adapter` gains two defaulted methods that the supervisor calls instead of `deliver` and
    `poll`:
    - `submit(home, host, agent, ticket) -> Result<Delivery>`, which defaults to
      `deliver(…).map(Delivery::Sent)`;
    - `observe(home, host, state) -> Result<Observed>`, which defaults to `poll(…)` with no
      receipts.
  - `Delivery::Sent(Option<String>)` keeps today's path at `supervisor.rs:1133` byte for byte. Claude
    and Codex do not override either method.
  - `Delivery::Pending` (agy): the ticket stays `delivering`, with `active` set, `busy` true, and
    `prompt` / `ticket_prompt` unset.
  - It becomes `delivered` only through `Lifecycle::Prompt`, when the turn's first user input has
    the exact first line `Kitchen ticket <short id>`. The existing `Prompt` arm then sets
    `ticket_prompt`.
  - If a turn ends without that line, or the screen shows the marker still in the composer after
    Enter, the ticket is reported `interrupted` ("not acknowledged by agy; not resent"). An
    unmatched or missing ack never marks a ticket `delivered`.
- **§3.8 Reconciliation of hooks and tap.**
  - **Hook routing:** `Supervisor::drain_events` leaves spooled events tagged `"backend":"agy"` in
    the spool. `agy::Agy::observe` reads them together with the tap, in spool order and tap-offset
    order.
  - **Turn tracker:** each agy agent has `Agent.agy: AgyTrack`, persisted in `state.json`:
    - the tap file and offset;
    - the last consumed spool name;
    - the current turn: marker, conversation and phase.
  - **Scope:** a hook counts only if all of these hold:
    - its execution matches;
    - `owns_hook` holds;
    - its `conversationId` equals `Agent.session`, or `session` is still unset at hire.
  - Tap records count only from the agent's current tap file.
  - **Turn start:** a turn opens on the first `PreInvocation` (`invocationNum == 0`) or on `working`,
    whichever comes first. It closes once.
  - **`Stop` before `done` or `error`:** `Stop` closes the turn (`completed`, or `failed` when its
    `error` is set). A later `done` or `error` in the same phase is absorbed.
  - **`done` with no `Stop` yet:** the turn waits in `finishing`. If the next `working` or a new
    `PreInvocation` arrives first, the turn closes `completed` from the transcript, with a notice
    "agy Stop hook missing; check the kitchen folder's hooks".
  - **Interrupt:** `idle` with no `done` closes `interrupted`, but only if the record's offset
    follows the offset recorded when this turn opened. A stale `idle` from before the next prompt
    can't close the new turn.
  - **Checkpoint:** `observe` returns facts plus `Lifecycle::AgyCheckpoint(AgyTrack)`, then the
    supervisor saves. Only after the save does it delete the consumed spool files. A spool name at or
    below the saved one is skipped, so a crash between the save and the delete replays nothing.
  - **Tap trouble:** `TapLost`, `TapIncompatible` or an unknown record pauses the agent, holding
    dispatch, with a notice: "agy status tap lost/incompatible (agy <version>; kitchen pins
    1.5.14); check the pane, then kitchen unpause NAME". There is no screen-marker or timeout
    fallback.
- **§3.9 Final reply, bound to the turn.**
  - **Path:** only `~/.gemini/antigravity-cli/brain/<conversationId>/.system_generated/logs/`
    `transcript_full.jsonl`. The Stop payload's `transcriptPath` must canonicalise to exactly that
    path, or the reader gives up.
  - **Read:** the last 4 MiB at most.
  - **Selection:** the reader finds the last `USER_INPUT` whose content, after the
    `<USER_REQUEST>` wrapper line, has the turn's exact marker first line. It returns the last
    `PLANNER_RESPONSE` after it with `status == "DONE"` and non-empty string `content`.
  - **Fallbacks:** the OSC `done` message (first line only), then "turn finished without a report".
  - This is ported from plonkus/kitchen `_agy_summary`.
- **§3.10 Resume, verified.**
  - `launch(resume = true)` adds `--conversation <full uuid>`. `reopen` fails, and so starts fresh,
    when `~/.gemini/antigravity-cli/conversations/<id>.db` is missing.
  - **Mismatch:** the first owned conversation id after launch, from the status line or a hook,
    must equal `Agent.session`. If it differs, the adapter emits `Lifecycle::Started` with the new
    id, not `RecoveryFailed`:
    - the existing `Started` arm (`supervisor.rs:721`) already sets the new session;
    - it reports any active ticket `interrupted` ("conversation switched…") and clears
      prompt state;
    - a `Notice` adds "agy started a new conversation; history not restored".

    `RecoveryFailed` would pause the agent and keep the dead id (`supervisor.rs:847`). Here the role
    still loads as rules, so the cook keeps working.
  - `SessionStart` does not fire after a resume.
- **§3.11 Launch flags.**
  - Base command: `agy --add-dir <kitchen folder> --add-dir <notes> --add-dir <wiki> --settings
    <file>`.
  - Optional flags:
    - `--model` and `--effort low|medium|high|xhigh|max` from `Agent.model` and `Agent.effort`;
    - `--dangerously-skip-permissions` for Yolo;
    - `--conversation <id>` on resume.
  - `Backend::model` passes agy ids through and refuses Claude and Codex shorthands.
    `Backend::effort` maps `ultra` to `max`.
  - No `-i`.
- **§3.12 Not done.**
  - No ACP, Hydra or proxy, and no kitchen-drawn pane.
  - No writes to `~/.gemini` global config.
  - No remote-control, `-p` turns or agy sous.
  - No kitchen MCP server.

## §4 Failure handling
- **§4.1 Pinned formats.** Fixtures captured from agy 1.5.14 cover:
  - the OSC 7501 grammar (`state=…[:kind=…]:app=antigravity[:msg=<base64>]`);
  - hook payloads, status-line JSON and `transcript_full.jsonl` steps;
  - the empty-input screen.

  Hire records `agy --version` in `Agent`. Kitchen applies no runtime heuristics: a record or
  payload outside the pinned grammar is incompatible (§3.8), and any message names both the version
  seen and 1.5.14.
- **§4.2 `state=error`.** agy also fires `Stop`, and the turn closes `failed` with the OSC message.
  The cook stays ready.
- **§4.3 Resume mismatch** is handled in §3.10.
- **§4.4 Start failures**, each with its own error:
  - **Missing executable:** "agy not found in PATH <path>; install Antigravity CLI".
  - **Failed launch:** `Host::start` failed, or the pane died before `ready`. The error gives the
    pane's last screen lines.
  - **Confirmed sign-out:** `agy models` exits non-zero, or lists no models: "agy is not signed in;
    run agy once and sign in". A persistent `blocked:kind=auth` after launch becomes `Blocked` with
    the same text.
- **§4.5 Model ignores instructions.** A turn without report text gets the §3.9 fallback. Roles name
  commands exactly, since the spike saw flash-low run a shell `find` instead.

## §5 Testing
- **§5.1 Unit tests with fixtures:**
  - the strict OSC parser: every state and kind, a split escape, an unknown state becoming
    incompatible;
  - the screen-state classifier: empty, placeholder, draft, multi-line draft, collapsed paste,
    help modal, permission modal;
  - the isolation scan: every listed file under `.agents/` and `.agent/`, ancestors above a git
    root, plain folders, plugin markers, global hooks refusing, global MCP warning;
  - status-line validation: an unrelated execution, cwd or process can't update
    `status-line.json`, and so can't change `Agent.session`;
  - the transcript reader: wrong path refused, marker binding, `ERROR` steps skipped, the 4 MiB
    bound;
  - launch arguments, the settings file, and model and effort mapping.
- **§5.2 Supervisor tests:** a fake `Host` replays fixture tap records and spooled hooks. Cases:
  - deliver → ack → done → Stop → report, and Stop before done;
  - a delayed Stop, and a missing Stop after done;
  - a stale `idle` after the next prompt;
  - stale records after a relaunch (a new tap file);
  - a restart between acceptance and completion: exactly one report;
  - a stale-idle screen and a partial send: the ticket is left queued or reported
    `interrupted`, never delivered and never resent;
  - a missing ack, blocked → approved, error, `SILENT`, tap lost, and resume mismatch.

  Existing Claude and Codex supervisor tests pass unchanged.
- **§5.3 Isolation test (live, agy installed):** a fixture project with a harmless logging MCP
  server and hooks under `.agents/` makes `hire` refuse: no pane opens, and the server log stays
  empty. With those files removed, `hire` succeeds, kitchen's own `Stop` hook fires, and the server
  log still stays empty.
- **§5.4 Live e2e (opt-in, not CI):** a throwaway kitchen on a private tmux socket, the cheapest
  model, one-line prompts. It covers:
  - hire → ticket → report, Esc, block → `press Enter --expect`, two cooks at once;
  - `suspend` / `open --resume` with history, clock-out, close.

  Afterwards, nothing under `~/.gemini/config/` (`mcp_config.json`, `hooks.json`, `plugins/`,
  `config.json`) or `~/.gemini/antigravity-cli/settings.json` has changed (md5 and listing).

## §6 Out of scope / later
- **§6.1** A native Rex `Host`: `status` from `program_status_changed`, `paste` as a `block.event`
  paste, `screen` from `rex capture`.
- **§6.2** An agy sous.
- **§6.3** A default agy model.
- **§6.4** Clean-room agy cooks, company-skill links, a kitchen MCP server for agy, and per-session
  exclusion of project customizations if agy ever offers one.

## §7 Open questions (recommended answers)
- **§7.1 Ticket marker.** Recommend the existing `Kitchen ticket <short id>` line, matched exactly
  as the first line.
- **§7.2 Global MCP servers and plugins.** Recommend warning, as in §3.3; refuse only global hooks.
  Patrick's machine has none today.
- **§7.3 How far the ancestor walk goes.** Verified only up to the top of the scratch tree. The scan
  goes to `/`, which is safe if agy stops earlier.
- **§7.4 The cook can edit its kitchen folder** through `--add-dir`. Recommend accepting this: the
  folder is rewritten on every launch, and the hook scan runs again on each one.
- **§7.5 Version drift.** agy updates itself. Recommend no version refusal: rely on the strict
  parser and the incompatibility pause (§3.8), and refresh the fixtures on each agy release kitchen
  adopts.

## Chunks

### Global Constraints
- **Product stage:** an experimental, opt-in backend for an internal tool, used in Patrick's own
  kitchens. Size the review bar to that: correctness and safety of the shared code paths matter
  most; agy-only polish can wait.
- **No regressions:** Claude and Codex behaviour is unchanged. `just test` passes on every chunk,
  and existing tests are not loosened. New `Host` and `Adapter` methods are defaulted, and
  `Delivery::Sent` keeps today's delivery path exactly.
- **Hands off agy's global state:**
  - never write `~/.gemini` global config (`settings.json`, `config/hooks.json`,
    `config/mcp_config.json`, `config/config.json`, plugins);
  - never drive sign-in;
  - never delete conversations.

  Everything per cook lives under the kitchen home.
- **Isolation over convenience:** never start an agy pane when an unmanaged MCP server, plugin,
  sidecar or hook could load (§3.3).
- **No guessing:** unknown or missing agy signals pause or refuse. No screen-marker or timer
  fallbacks, and no automatic resends (§3.6–§3.8).
- **Not in scope anywhere:** ACP, Hydra or any proxy, a kitchen-drawn pane, an agy sous, a kitchen
  MCP server (§3.12).
- **Live testing:**
  - only throwaway kitchens under a temp `KITCHEN_HOME`, on private tmux sockets, on agy's
    cheapest model with one-line prompts;
  - never touch a running kitchen or Patrick's Rex sessions;
  - assert that agy's global config is unchanged after each run (§5.4).
- **Pinned formats:** every parser of undocumented agy output has a fixture captured from agy
  1.5.14 (§4.1).

### Chunk 1: Pane-host seam and the tmux status tap
Implements: §3.1, §3.2

Interfaces:
- consumes `session::Host` and `host::Multiplexer`;
- produces `Host::paste`, `Host::status`, `Host::cursor`, `ProgramStatus`, `Tap`, and the hidden
  `kitchen pane-status` filter.

Standalone and opt-in: nothing calls the tap except tests, and no launch adds `pipe-pane` until
Chunk 2.

Done when:
- strict-parser unit tests pass;
- against a private tmux socket, a test shows:
  - a printed OSC 7501 arriving through `Host::status`;
  - an unknown state becoming `TapIncompatible`;
  - a killed pipe giving `TapLost`;
  - a paste arriving in the pane, and the cursor being read;
- `just test` passes.

### Chunk 2: Hire, isolation and owned readiness; tickets refused
Implements: §1.2, §2.1, §3.3, §3.4, §3.6 (readiness only), §3.11, §4.4, minimal wiring of §3.7

Interfaces:
- consumes Chunk 1;
- produces `Backend::Agy`, `agy::Agy` with `hire`, `launch` and `observe` for readiness, the
  isolation scan, the kitchen folder, and the settings file.

`accepts_tickets` returns false, and tickets to agy cooks stay `queued` with the notice "agy
tickets arrive in a later kitchen build".

Done when:
- unit tests cover the isolation scan (§5.1), launch arguments, settings, model and effort, the
  `sous` refusal, and the three start errors;
- the §5.3 isolation test passes;
- in a throwaway kitchen, `kitchen hire gem --backend agy` opens agy's UI and reaches `ready` from
  the tap and screen test, with no trust dialog and global config unchanged;
- `hire --help` says "experimental".

### Chunk 3: Turns, safe submit, reports, interrupts and blocks
Implements: §2.2–§2.5, §3.5 (ownership checks), §3.6, §3.7, §3.8, §3.9, §4.2, §4.5

Interfaces:
- consumes Chunks 1–2, the hook spool and `Handle::owns_hook`;
- produces `Adapter::submit` / `observe` with `Delivery`, `AgyTrack` and `AgyCheckpoint`,
  `agy::signals`, the transcript reader, and `accepts_tickets` turned on.

Done when:
- the §5.2 cases pass (excluding resume);
- in a throwaway kitchen:
  - a ticket's report is agy's full final reply;
  - Esc gives `interrupted`, and the next queued ticket runs;
  - a permission prompt shows as blocked, and
    `kitchen press gem Enter --expect "Run this command?"` clears it;
  - a draft typed into the pane keeps the next ticket queued.

### Chunk 4: Restart, resume and context %
Implements: §2.7, §2.8, §3.5 (statusline), §3.10, §4.3

Interfaces:
- consumes Chunks 1–3, `statusline::run`, `Agent.session` and `Agent.context`;
- produces validated `status-line.json`, verified resume, and mismatch handling via `Started`.

Done when:
- tests cover the statusline ownership rejection, resume match and mismatch (new id saved, the
  active ticket interrupted, the agent not paused), and a restart between acceptance and completion;
- in a throwaway kitchen:
  - `status` shows context %;
  - a supervisor restart mid-turn gives exactly one report;
  - after `suspend` / `open --resume`, the cook recalls an earlier message.

### Chunk 5: End-to-end check and docs
Implements: §5.4, §2.9–§2.10

Interfaces:
- consumes Chunks 1–4;
- produces the opt-in e2e script, and README and using-kitchen lines.

Done when:
- the e2e output shows the §5.4 flow on two agy cooks with global config unchanged;
- the README and the using-kitchen skill describe `--backend agy` as experimental. They state what
  it needs, and that it refuses project MCP servers, plugins, sidecars and hooks, and global hooks.
