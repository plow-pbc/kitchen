# agy (Antigravity CLI) cook backend: design

Date: 2026-11-22, revision 3, the final review round. Status: for approval.

Evidence: `~/.kitchen/kitchens/kitchen-main/notes/research-agy-paths.md` holds the spike
transcripts, the negative discovery lists and the screen captures. It builds on
`research-gemini-backend.md`. Code names are from `origin/main` at `f3092e8`.

## §1 Intent and product stage
- **§1.1** A third cook backend runs Google's Antigravity CLI (`agy`), its interactive TUI, in the
  cook's tmux pane. It sits next to Claude (`src/claude.rs`) and Codex (`src/codex.rs`).
- **§1.2** It is experimental and opt-in per hire: `kitchen hire NAME --backend agy`.
  - `session::Backend` gains `Agy`. Its `clap` help and the `Hire` doc string say "experimental".
  - The default backend stays `claude`.
  - `hire` refuses to make the sous an agy agent, as it does for Codex.
- **§1.3** Claude and Codex behaviour does not change. Shared code gains only:
  - defaulted `Host` and `Adapter` methods (§3.1, §3.7);
  - a `Delivery` result type;
  - a backend dispatch.
- **§1.4** It is for Patrick and the sous, in Patrick's own kitchens. agy must already be installed
  and signed in, and kitchen never drives agy's sign-in. Wherever agy's behaviour is uncertain, the
  backend refuses or pauses instead of guessing.

## §2 CLI contract
| Command | agy cook behaviour |
|---|---|
| `hire NAME --backend agy` | Refuses before any pane opens on a start failure (§4.3), an isolation hit (§3.3) or a global hook. Warns about user-global MCP servers and plugins, and about an untested agy version (§4.1). Otherwise opens agy's own UI in a tmux window. The cook is `ready` only on positive evidence (§3.6). |
| `ticket NAME "…"` | Stays `queued` until the empty-input check passes (§3.6). It is then pasted with first line `Kitchen ticket <short id>`. It is `delivered` only on agy's exact acknowledgement (§3.7), and is never resent automatically. |
| reports | The report is the turn's full final reply (§3.9). `SILENT` is saved without notifying anyone. Possible outcomes: `completed`, `interrupted`, `failed`, `blocked`. |
| `press NAME Escape --expect "esc to cancel"` | Interrupts the turn. An Esc typed in the pane does the same (§3.8). |
| `press NAME Enter --expect "Run this command?"` | Approves a `blocked:kind=permission` prompt (`Permissions::Auto`). Yolo cooks run with `--dangerously-skip-permissions`. |
| `peek` / `attach` | Unchanged (`Host::screen`, the tmux window). |
| `status` | Shows context % from the validated status line (§3.5). |
| `suspend` / `open --resume`, supervisor restart | The pane and its tap outlive the supervisor, which continues from its saved checkpoint (§3.8). A relaunch uses `--conversation <id>` and is verified (§3.10). |
| `unpause NAME` | The recovery step after any pause this backend raises. Each pause notice says what to check first. |
| `clock-out` / `close` | Stop the pane and delete kitchen's per-cook folders. Nothing under `~/.gemini` is deleted. |

## §3 Design
- **§3.1 Pane-host seam.** `session::Host` already has `start`, `screen`, `press` and `stop`. It
  gains three defaulted methods:
  - `paste(handle, text)`: a bracketed paste with no Enter;
  - `status(handle, from) -> Result<Tap>`: the `ProgramStatus` records after byte offset `from`,
    plus the new offset;
  - `cursor(handle) -> Result<(u16, u16)>`.

  `ProgramStatus` follows the shape of Rex's `program_status` record: `state`, an optional `kind`,
  an optional decoded `msg`, and `app`. The parser is strict:
  - it accepts only the grammar captured from agy 1.5.14 (§4.1);
  - `state` must be idle, working, done, blocked or error;
  - `kind` must be permission, question or auth;
  - anything else is `TapIncompatible`, never `idle`.
- **§3.2 tmux implementation (`host::Multiplexer`).**
  - **The tap:** for agy launches only, `start` adds `pipe-pane -o` feeding a hidden
    `kitchen pane-status <file>` filter. The filter keeps only OSC 7501 sequences, buffering
    sequences split across reads, and writes them to `agents/<execution>/status-<pane id>-<pid>.jsonl`.
    Each pane gets a new file.
  - **A lost tap:** a dead pipe (`#{pane_pipe}` = 0) makes `status` return `TapLost`.
  - **Launch env:** `AGY_CLI_OSC7501=on`, because agy's terminal probe fails under tmux.
  - **Paste:** `paste` uses `load-buffer` and `paste-buffer -p`.
- **§3.3 Isolation.** agy 1.5.14 has no per-session way to exclude a project's customizations
  (research note). Kitchen therefore refuses any launch that could load code it doesn't manage.
  - **Roots.** These are scanned before `start`, by both `hire` and `launch`:
    - the `cwd`;
    - each `--add-dir`: the kitchen folder, notes and wiki;
    - every ancestor of those up to `/`. Google's docs say the walk stops at the repo root, but the
      spike loaded configs above it, so kitchen scans further;
    - for any root with `.gemini/config.json`, the `personal_customization_dir` it names, resolved
      as agy does (`{user}` becomes `USER`, else the OS account name).
  - **Dot folders.** In every root, kitchen checks all four names Google documents, each verified
    by the spike: `.agents/`, `.agent/`, `_agents/` and `_agent/`.
  - **Refusals.** In any dot folder outside kitchen's own folder, the launch is refused by:
    - `mcp_config.json` or `hooks.json`;
    - `plugins/`, or any `plugin.json`, `.antigravity-plugin/` or `.gemini-plugin/`;
    - `plugins.json`, the manifest that registers plugins from paths outside the scan;
    - `sidecars.json` or `sidecars/`.

    The error names each file, for example: "agy would load /p/_agent/mcp_config.json; kitchen
    cannot exclude project MCP servers, plugins or hooks for one session. Move them, or use a Claude
    or Codex cook."
  - **Allowed:** text-only customizations: `AGENTS.md`, `GEMINI.md`, `rules/`, `skills/`, `agents/`
    and `workflows/`, and their manifests `skills.json`, `rules.json` and `agents.json`. Claude cooks
    read project text the same way.
  - **Fail closed.** A root that can't be listed, a dot folder that can't be read, or a
    `.gemini/config.json` that can't be parsed refuses the launch, with "cannot check agy discovery
    in <path>: <error>".
  - **Hook cross-check.** `agy --add-dir … -p "/hooks"` lists every hook agy will actually load.
    Any hook whose command isn't kitchen's refuses the launch. This only cross-checks hooks: agy
    has no MCP equivalent, so MCP relies on the scan alone.
  - **User-global state** (`~/.gemini/config/`):
    - `hooks.json`, the legacy `~/.gemini/antigravity-cli/hooks.json`, or any plugin hook found by
      the cross-check: **refuse**. They run in every cook, with kitchen's env, and can rewrite how a
      turn ends.
    - MCP servers in `mcp_config.json`, and plugins from `agy plugin list --json` and
      `config/plugins/`: **warn**. Each is named in the hire output, built-in plugins included.
      These are the user's own tools, and Claude cooks keep user MCP the same way.
    - The plugins registered by a global `plugins.json`: **warn**, named like the others. Any hooks
      they carry are caught, and refused, by the cross-check.
  - **The kitchen folder** `agents/<execution>/agy/` is rewritten on every launch. It holds only:
    - `.agents/hooks.json`, whose commands run `<kitchen>/bin/kitchen hook --marker --agy`. They
      must print nothing, because `{}` denies the tool;
    - `.agents/rules/kitchen-role.md` with `trigger: always_on`: the role from
      `plugin/roles/<role>.md` plus agy-specific lines.
- **§3.4 Session-only `--settings`.** The file is `agents/<execution>/agy-settings.json`. agy
  validates its keys strictly and never saves them.
  - `trustedWorkspaces`: the `cwd`, the kitchen folder and the `shared_dirs`.
  - `permissions.allow`: the notes and wiki rules, the same as Claude's `allow_rules`.
  - `statusLine`: `{"command": "<kitchen>/bin/kitchen statusline"}`.
  - No MCP configuration, and no kitchen MCP server, in v1.
- **§3.5 Validated status line.** Today `statusline::run` trusts env and payload alone
  (`src/statusline.rs:58`). For agy cooks it accepts a payload only if:
  - `KITCHEN_EXECUTION` names an agy agent;
  - `Handle::owns_hook(host, parent_pid)` holds;
  - the payload's `cwd` equals `Agent.cwd`.

  It writes `agents/<execution>/status-line.json` with `{conversation_id, used_percentage,
  agent_state}`, and passes the percentage to `context.json`. The conversation id is only reported:
  only the adapter sets `Agent.session`. `ANTIGRAVITY_CONVERSATION_ID` joins
  `session::SESSION_VARS`, so a nested agy can't inherit it.
- **§3.6 Safe submit and owned readiness.** A ticket is pasted only when all of these hold:
  - the last tap record is `idle` or `done`, and nothing newer is pending;
  - two `Host::screen` captures taken 300 ms apart are identical and end in exactly: a `─` rule
    line, a prompt line of `>` alone, a rule line, and a footer starting `? for shortcuts`;
  - `Host::cursor` is at column 2 of the prompt row.

  Any other state, such as a draft, a modal or a changed screen, leaves the ticket `queued`.

  After the paste and before Enter, the composer's first line must read
  `> Kitchen ticket <short id>`, the cursor must be in that composer, and the tap must read
  without error and show nothing newer than `idle`. If not, kitchen doesn't press Enter. It reports the ticket
  `interrupted` ("delivery not confirmed; an unsent draft may remain in the pane") and pauses the
  agent.

  `ready` requires the same tap and screen evidence, so the `blocked:auth` record agy sends at
  startup never counts.
- **§3.7 Host access and pending acceptance.**
  - `Adapter` gains two defaulted methods, which the supervisor calls in place of `deliver` and
    `poll`:
    - `submit(home, host, agent, ticket) -> Result<Delivery>`, defaulting to
      `deliver(…).map(Delivery::Sent)`;
    - `observe(home, host, state) -> Result<Observed>`, defaulting to `poll(…)` with no receipts.
  - `Delivery::Sent(Option<String>)` keeps today's path at `supervisor.rs:1133` exactly, and Claude
    and Codex override neither method.
  - `Delivery::Pending` (agy) leaves the ticket `delivering`, with `active` set, `busy` true, and
    `prompt` / `ticket_prompt` unset.
  - Only `Lifecycle::Prompt` can then mark the ticket `delivered`, and only when the turn's first
    user input has the exact first line `Kitchen ticket <short id>`.
  - If a turn ends without that line, or the composer still shows the marker after Enter, the ticket
    is reported `interrupted` ("not acknowledged by agy; not resent").
- **§3.8 Reconciling hooks and the tap.**
  - **Routing:** `Supervisor::drain_events` leaves spooled events tagged `"backend":"agy"` in place.
    `agy::Agy::observe` reads them together with the tap.
  - **Persisted tracker:** each agent has an `Agent.agy: AgyTrack`, saved in `state.json`:
    - the tap file and offset;
    - the last spool name consumed;
    - the current turn: marker, conversation, opening offset and phase.
  - **Scope:** a hook counts only if its execution matches, `owns_hook` holds, and its
    `conversationId` equals the cook's bound conversation. Only the active ticket's own
    `PreInvocation` (marker match) binds it, once. A `Stop` counts only if its `lastUserInput`
    starts with the open turn's line. Tap records count only from the current tap file.
  - **One batch:** each `observe` applies the new records and hooks together. A hook joins the turn
    its records belong to, because agy may spool `PreInvocation` after `working` or even `idle`,
    and `Stop` before `done` or `error`. A later turn's `PreInvocation` waits in the spool.
  - **Opening:** a turn opens on the first `PreInvocation` (`invocationNum == 0`) or on `working`,
    whichever arrives first. It closes exactly once.
  - **`Stop` closes the turn** once agy's `done` or `error` has also arrived: `completed`, or
    `failed` with the OSC message if either says so, in either order.
  - **`done` with no `Stop` yet: the turn enters `finishing` and waits at most 10 s.** In every
    spike turn, Stop followed done within the same second.
    - If the matching `Stop` arrives in time, the turn closes normally.
    - If it doesn't, the agent is paused, with the ticket still active and the queue held. The
      notice reads: "agy reported done for ticket <id>, but its Stop hook didn't arrive within 10 s,
      so kitchen is holding NAME's queue. Check kitchen peek NAME and agents/<execution>/agy/.agents/
      hooks.json. Then run kitchen unpause NAME to report the ticket from the transcript and
      continue, or kitchen clock-out NAME."
    - If a matching `Stop` arrives during that pause, the turn closes and the pause lifts.
    - A `Stop` with no `done` or `error` yet waits the same 10 s, keeping any error it carries,
      and then pauses the same way.
  - **Interrupt:** an `idle` with no `done` or `Stop` closes the turn `interrupted`, but only after
    the turn's own `working`. A stale `idle` therefore can't close the next turn. Before the turn's
    `PreInvocation` has arrived, the close waits up to 2 s from the first `idle` for it, so the
    report names the ticket. A `PreInvocation` that comes after that wait doesn't reopen the turn.
  - **Next turn:** a later turn's `working` closes a turn still waiting for its `done`, `error` or
    `Stop`, so the later turn's records stay its own.
  - **Checkpoint:**
    - `observe` returns its facts together with `Lifecycle::AgyCheckpoint(AgyTrack)`;
    - the supervisor saves both;
    - only then does it delete the spool files that were consumed;
    - on replay, spool names at or below the saved one are skipped.
  - **Tap failure:** `TapLost`, `TapIncompatible` or an unknown record pauses the agent with "agy
    status tap lost/incompatible (agy <version>; kitchen tested 1.5.14); check the pane, then
    kitchen unpause NAME". There are no screen-marker or timer fallbacks.
- **§3.9 Final reply, bound to the turn.** Ported from plonkus/kitchen `_agy_summary`.
  - **Path:** only `~/.gemini/antigravity-cli/brain/<conversationId>/.system_generated/logs/`
    `transcript_full.jsonl`. The Stop payload's `transcriptPath` must canonicalise to that exact
    path.
  - **Read:** at most the last 4 MiB.
  - **Selection:** find the last `USER_INPUT` whose content, after its `<USER_REQUEST>` line, starts
    with the turn's exact marker line. Return the last `PLANNER_RESPONSE` after it, and before the
    next `USER_INPUT` if there is one, with `status == "DONE"` and non-empty string `content`. The
    upper bound keeps a later manual turn's reply from being reported as the ticket's.
  - **Fallbacks:** the OSC `done` message (which carries only the first line), then "turn finished
    without a report".
- **§3.10 Verified resume.**
  - `launch(resume = true)` adds `--conversation <full uuid>`. `reopen` fails, and a fresh
    conversation starts, when `~/.gemini/antigravity-cli/conversations/<id>.db` is missing.
  - The first owned conversation id seen after launch (status line or hook) must equal
    `Agent.session`. agy treats an unknown or partial id as a warning and silently starts a new
    conversation.
  - **On a mismatch,** the adapter emits `Lifecycle::Started` with the new id rather than
    `RecoveryFailed`, since `RecoveryFailed` would pause the agent and keep the dead id
    (`supervisor.rs:847`). The existing `Started` arm (`supervisor.rs:721`) then:
    - saves the new session;
    - reports the active ticket `interrupted` ("conversation switched…");
    - clears the prompt state.

    A `Notice` adds "agy started a new conversation; history not restored". The role reloads as
    rules, so the cook keeps working. `SessionStart` doesn't fire after a resume.
- **§3.11 Launch.**
  - **Command:** `agy --add-dir <kitchen folder> --add-dir <notes> --add-dir <wiki> --settings
    <file>`.
  - **Optional flags:** `--model`, `--effort low|medium|high|xhigh|max`,
    `--dangerously-skip-permissions` (Yolo), and `--conversation <id>`.
  - **Mapping:** `Backend::model` passes agy model ids through and refuses Claude and Codex
    shorthands. `Backend::effort` maps `ultra` to `max`.
  - **No `-i`:** the role arrives as rules.
  - **Ticket marker:** the existing `Kitchen ticket <short id>` line, shared with Claude and Codex.
- **§3.12 Not done.**
  - No ACP, Hydra or proxy.
  - No kitchen-drawn pane.
  - No writes to `~/.gemini` global config.
  - No remote-control, no `-p` turns, no agy sous, and no kitchen MCP server.

## §4 Failure handling
- **§4.1 Pinned formats and version.**
  - **Fixtures:** captured from agy 1.5.14, they pin the OSC 7501 grammar
    (`state=…[:kind=…]:app=antigravity[:msg=<base64>]`), the hook payloads, the status-line JSON,
    the `transcript_full.jsonl` steps and the empty-input screen.
  - **Strict parsing:** anything outside the pinned grammar is incompatible (§3.8). There are no
    runtime heuristics.
  - **Version check:** hire records `agy --version`. On any version other than 1.5.14 it prints
    "agy <seen> is untested; kitchen was tested with 1.5.14", still runs the full scan, and
    continues.
- **§4.2 `state=error`.** agy also fires `Stop`, so the turn closes `failed` with the OSC message.
  The cook stays ready.
- **§4.3 Start failures**, each with its own error:
  - **Missing executable:** "agy not found in PATH <path>; install Antigravity CLI".
  - **Sign-in check could not run:** `agy models` exits non-zero without agy's sign-in message:
    "cannot check agy sign-in: <stderr>".
  - **Empty model list:** `agy models` lists no models: "agy lists no models; check the account or
    quota".
  - **Confirmed sign-out:** only agy's own sign-in message in that output, or a `blocked:kind=auth`
    record (`Sign in required`) that persists after startup: "agy is not signed in; run agy once and
    sign in". After launch this shows as `Blocked`.
  - **Failed launch:** `Host::start` fails, or the pane dies before `ready`. The error includes the
    pane's last screen lines.
- **§4.4 A model that ignores instructions.** A turn with no reply text gets the §3.9 fallback.
  Roles name commands exactly, because the spike saw flash-low run a shell `find` instead of the
  tool it was asked for.

## §5 Test matrix
Chunks cite these rows by ID.

| ID | Kind | Covers |
|---|---|---|
| T1 | unit | Strict OSC parser: every state and kind, split escapes, an unknown state → incompatible |
| T2 | unit | Screen classifier: empty, draft, multi-line draft, collapsed paste, help modal, permission modal |
| T3 | unit | Isolation scan: every refused file under all four dot folders; ancestors above a git root and from a plain folder; `personal_customization_dir`; unreadable paths refuse; global hooks refuse; global MCP and plugins warn; the version warning |
| T4 | unit | Status line: an unrelated execution, cwd or process can't write `status-line.json` or change `Agent.session` |
| T5 | unit | Transcript reader: wrong path refused, marker binding, `ERROR` steps skipped, 4 MiB bound |
| T6 | unit | Launch arguments, settings file, model and effort, the `sous` refusal, the start errors (§4.3) |
| T7 | supervisor | deliver → ack → done → Stop → report; Stop before done; a delayed Stop within 10 s; a missing Stop → pause → `unpause` reports from the transcript; a late Stop during the pause; `unpause` after a later manual turn reports the ticket's own reply, not the manual one |
| T8 | supervisor | A stale `idle` after the next prompt; stale records after a relaunch; a restart between acceptance and completion gives exactly one report |
| T9 | supervisor | A stale-idle screen and a partial send leave the ticket queued or `interrupted`, never delivered or resent; a missing ack; blocked → approved; `error`; `SILENT`; a lost tap |
| T10 | supervisor | Resume match; mismatch saves the new id, interrupts the active ticket, and doesn't pause |
| T11 | live | Isolation. Dirty, checked independently: a harmless logging MCP server alone, then a logging hook alone, each makes `hire` refuse with no pane and nothing in either log. Clean: `hire` succeeds, kitchen's own `Stop` hook fires, and both logs stay empty |
| T12 | live e2e | Two agy cooks: hire → ticket → report; Esc; block → `press Enter --expect`; a draft keeps the queue; suspend/resume with history; clock-out; close. Afterwards `~/.gemini/config/` (`mcp_config.json`, `hooks.json`, `config.json`, `plugins/`) and `~/.gemini/antigravity-cli/settings.json` are unchanged (md5 and listing) |

The existing Claude and Codex tests pass unchanged. Live tests (T11, T12) are opt-in and don't run
in CI.

## §6 Out of scope / later
- **§6.1** A native Rex `Host`: `status` from `program_status_changed`, `paste` as a `block.event`
  paste, `screen` from `rex capture`.
- **§6.2** An agy sous.
- **§6.3** A default agy model.
- **§6.4** Clean-room agy cooks, company-skill links, and a kitchen MCP server.
- **§6.5** Per-session exclusion of project customizations, if agy ever offers it.

## §7 Accepted risks
- **§7.1 Discovery drift.** agy updates itself. A future version could add discovery locations the
  §3.3 scan doesn't know about, and could then load an unmanaged MCP server or plugin. This is
  accepted for an experimental backend. The mitigations:
  - the version warning (§4.1);
  - the hook cross-check (§3.3), which catches new hook paths;
  - refreshing the fixtures and the scan list against Google's discovery page whenever kitchen
    adopts a new agy release.
- **§7.2 The ancestor walk.** It was verified only up to the top of the scratch tree. Scanning to
  `/` is safe if agy actually stops earlier.
- **§7.3 The cook can edit its own kitchen folder,** because `--add-dir` makes it part of the
  workspace. Accepted: the folder is rewritten, and the scan and cross-check run again, on every
  launch.

## Chunks

### Global Constraints
- **Product stage:** an experimental, opt-in backend for an internal tool, used in Patrick's own
  kitchens. The review bar puts correctness and safety of shared code paths first; agy-only polish
  can wait.
- **No regressions:**
  - Claude and Codex behaviour is unchanged;
  - `just test` passes on every chunk;
  - existing tests are not loosened;
  - new `Host` and `Adapter` methods are defaulted, and `Delivery::Sent` keeps today's delivery
    path exactly.
- **Hands off agy's global state:** never write `~/.gemini` global config (`settings.json`,
  `config/hooks.json`, `config/mcp_config.json`, `config/config.json`, plugins), never drive
  sign-in, and never delete conversations. Everything per cook lives under the kitchen home.
- **Isolation over convenience:** never start an agy pane if an unmanaged MCP server, plugin,
  plugin manifest, sidecar or hook could load, or if discovery can't be checked (§3.3).
- **No guessing:** unknown or missing agy signals pause or refuse. The only timers are the 10 s Stop
  wait, which ends in a pause, and the 2 s wait for an interrupted turn's `PreInvocation` (§3.8). There are no screen-marker fallbacks and no automatic
  resends.
- **Not in scope anywhere:** ACP, Hydra or any proxy, a kitchen-drawn pane, an agy sous, a kitchen
  MCP server (§3.12).
- **Live testing:**
  - only throwaway kitchens under a temp `KITCHEN_HOME`, on private tmux sockets;
  - agy's cheapest model, with one-line prompts;
  - never touch a running kitchen or Patrick's Rex sessions;
  - check agy's global state as T12 does.
- **Pinned formats:** every parser of undocumented agy output has a fixture from agy 1.5.14 (§4.1).

### Chunk 1: Pane-host seam and the tmux status tap
Implements: §3.1, §3.2.
Interfaces: consumes `session::Host` and `host::Multiplexer`. Produces `Host::paste`,
`Host::status`, `Host::cursor`, `ProgramStatus`, `Tap`, and the hidden `kitchen pane-status`
filter.

Standalone and opt-in: no launch adds `pipe-pane` until Chunk 2.

Done when:
- T1 passes;
- a private-socket tmux test shows a printed OSC 7501 arriving through `Host::status`, an unknown
  state as `TapIncompatible`, a killed pipe as `TapLost`, a paste landing, and the cursor being
  read;
- `just test` passes.

### Chunk 2: Hire, isolation and owned readiness, with tickets held
Implements: §1.2, §3.3, §3.4, §3.6 (readiness only), §3.11, §4.1 (version warning), §4.3, and the
minimal wiring of §3.7.
Interfaces: consumes Chunk 1. Produces `Backend::Agy`; an `agy::Agy` with `hire`, `launch` and
`observe` for readiness; the isolation scan; the kitchen folder; the settings file.

`accepts_tickets` returns false. Tickets to agy cooks stay `queued`, with the notice "agy tickets
arrive in a later kitchen build".

Done when:
- T3, T6 and T11 pass;
- in a throwaway kitchen, `hire gem --backend agy` reaches `ready` from tap and screen evidence,
  with no trust dialog and agy's global state unchanged;
- `hire --help` says "experimental".

### Chunk 3: Turns, safe submit, reports, interrupts and blocks
Implements: §3.5 (ownership checks), §3.6, §3.7, §3.8, §3.9, §4.2, §4.4.
Interfaces: consumes Chunks 1–2, the hook spool and `Handle::owns_hook`. Produces
`Adapter::submit` and `Adapter::observe` with `Delivery`, `AgyTrack` and `AgyCheckpoint`,
`agy::signals`, the transcript reader, and `accepts_tickets` switched on.

Done when:
- T2, T5, T7 and T9 pass;
- the ticket, Esc, `press NAME Enter --expect "Run this command?"` and draft parts of T12 pass in a
  throwaway kitchen.

### Chunk 4: Restart, resume and context %
Implements: §3.5 (status line), §3.10, the restart rows of §2.
Interfaces: consumes Chunks 1–3, `statusline::run`, `Agent.session` and `Agent.context`. Produces
the validated `status-line.json`, verified resume, and mismatch handling via `Started`.

Done when:
- T4, T8 and T10 pass;
- in a throwaway kitchen, `status` shows context %, a supervisor restart mid-turn gives exactly one
  report, and after `suspend` and `open --resume` the cook recalls an earlier message.

### Chunk 5: End-to-end check and docs
Implements: T12 as a script, plus the docs.
Interfaces: consumes Chunks 1–4. Produces the opt-in e2e script, and lines in the README and the
using-kitchen skill.

Done when:
- T12's output shows the whole flow on two agy cooks;
- the README and the using-kitchen skill describe `--backend agy` as experimental, including what
  it needs and what it refuses (project MCP servers, plugins, `plugins.json`, sidecars, project and
  global hooks).
