# Kitchen (Rust) proof of concept: design

Status: draft, simplified after review · Repo: github.com/plow-pbc/kitchen (private) ·
Local: ~/plow-pbc/plow-pbc-kitchen

## 1. Why

Kitchen runs a sous (always Claude) that dispatches cooks and hears their reports. Today's Python kitchen
(plonkus/kitchen, and Sam's more hardened fork srosro/kitchen) works, but it is brittle at its core: it delivers
tickets by pasting into each cook's tmux window and reading the screen to guess whether the paste landed and the
agent is ready or busy. Every Claude or Codex UI change can break that. It also installs as a Python tool with no
way to update itself.

Goal: an official plow-pbc kitchen in Rust that is robust and dead simple: low code, few concepts. This spec is the
proof of concept that proves the new delivery model end to end. The head chef validates it before anything beyond
the initial commit is pushed. Install and self-update come first thing in v0.

## 2. Scope

In
- One Rust binary, `kitchen`.
- Tickets reach Claude and Codex cooks through each agent's own message port, not typed keys.
- Reports come back through hooks.
- Where agents run is pluggable: tmux, plus a test-only backend, so Rex (or a Windows equivalent) can come later.
- The sous can run in the user's terminal or in tmux.
- Stuck agents and popups are noticed and the sous decides what to do.
- `kitchen open --resume` restores the sous and its cooks.

Out (POC)
- Logging in to Claude or Codex, or any first-run setup. Kitchen assumes both are logged in; if not, it fails
  with a clear message. (Swarm's installer handles login.)
- Gemini cooks. Steering a busy cook mid-turn. A popup policy file.
- Install, self-update, release builds, and the installer-facing commands (v0).
- Rex and Windows (the design leaves room; nothing is built).
- Lifecycle scripts (v0): keep today's user scripts run at kitchen open (e.g. the worktree script) and add one run at
  cook start, so a user can script things like a checkout per cook. Kitchen itself never builds per-cook checkouts.
- An optional Claude channel transport (later), as Swarm offers, for people who want tickets without the "from
  another session" framing. Accepted for now: inbox tickets can't make a cook edit its own `CLAUDE.md` or settings;
  the sous does those or asks the head chef.
- Extra Claude/Codex launch flags or config beyond what today's kitchen passes, except the changes named in §4.3.

Anti-goals
- Reading screens or pressing keys on a timer to deliver tickets.
- Core code that knows it is running on tmux.
- Safeguards for failures nobody has hit. When in doubt, leave it out and report the failure clearly.

## 3. Product stage

Proof of concept, on its way to an internal tool, then user-facing (installed for company agents by Swarm).
Reviewers: the bar is simplicity. Judge whether the model works and stays small; don't ask for production polish.

## 4. Design

### 4.1 Pieces
- **Session host**: where an agent's process lives and how a person sees it. A small interface: start, alive, stop,
  how to view it, and an optional screen (read it, press a key). tmux implements it; a test-only plain-process
  backend implements it too, to prove core never depends on tmux.
- **Agent adapter**, one each for Claude and Codex: how to launch it, how to deliver a ticket, how to read its hooks.
- **Supervisor**: one small background process per kitchen, started by `kitchen open`. It is the only thing that
  delivers tickets, sends reports to the sous, and writes kitchen state.
- **Kitchen state**: one folder, `KITCHEN_HOME` (default `~/.kitchen-poc`), holding everything kitchen writes. It holds
  many kitchens, one per project folder (as today), each with its own supervisor. Agents carry `KITCHEN_INSTANCE`, and
  commands run inside an agent target that kitchen; outside one, the current folder's kitchen or `--kitchen NAME`.
  Each project has a wiki (`$KITCHEN_WIKI`, survives close) and each kitchen notes (`$KITCHEN_NOTES`), as today.

Kitchen's Claude-side pieces ship as a Claude Code plugin built into the binary: the hooks, the sous's prompt, the
cook roles, and a skill teaching how to use the `kitchen` commands. Kitchen writes it under `KITCHEN_HOME` and loads
it on each launch (`--plugin-dir`); it is never installed into `~/.claude`, so the user's own Claude sessions are
untouched. The sous is always Claude.

Code that only works on Unix (sockets, process handling, paths) stays in a few small modules, so a Windows version
replaces those modules later instead of touching the core.

### 4.2 Tickets and reports
- `kitchen ticket <cook> "…"` hands the ticket to the supervisor and returns its id. A ticket to a busy cook, or one
  that hasn't started yet, waits and is delivered when the cook is ready. One ticket at a time per cook.
- Hooks write what happened to kitchen state and wake the supervisor. The supervisor matches each report to its
  ticket, saves it, then tells the sous. Each message to the sous names the cook and ticket on its first line.
- `kitchen reports` lists reports the sous hasn't acknowledged; the sous acks them by id. Unacked reports are sent
  again when the sous restarts. This is also the fallback if pushing to the sous's inbox proves unreliable.
- A turn not started by a ticket (the head chef typing to a cook) still reaches the sous as an untracked report.
- A cook paused by a usage limit or API failure unpauses on its own at the reset time; the sous can also clear it
  (`kitchen unpause`).
- Reports and status carry the cook's context usage (ctx %), so the sous can rotate cooks.
- `kitchen ticket sous --kitchen NAME` reaches another kitchen's sous. It completes once accepted; the other sous
  answers with its own `kitchen ticket sous --kitchen <sender>`.
- `kitchen hook` never fails and prints nothing: in Claude Code a failing hook can keep a cook from finishing its
  turn, and hook output is fed to the model. It only acts when called with kitchen's own marker, so the user's
  existing global `kitchen hook` entry (the Python kitchen's) does nothing for the new binary.
- If the supervisor dies mid-delivery, the ticket is reported to the sous as interrupted, never silently resent.

### 4.3 Agents
- **Claude** (sous and cooks): kitchen picks each agent's session id and launches it with `--session-id <id>`,
  keeping today's other launch flags, so it knows every conversation's id up front and resumes with
  `claude --resume <id>`; never by typing into the pane. Runs in auto mode (`--permission-mode auto`) instead of skipping permissions.
  Tickets go through Claude Code's built-in cross-session inbox
  (https://code.claude.com/docs/en/cross-session-messaging); each agent is launched with
  `crossSessionInbound: "accept"` so tickets aren't held for approval. Kitchen never edits the user's
  `~/.claude/settings.json`; each agent's settings are passed when it launches.
- **Codex**: kitchen creates the cook's conversation through Codex's control socket (`thread/start`), saves its
  id, sends the role as the first turn, then opens it in the host with `codex resume <id>` (a subcommand, no flags;
  it stays on Codex's shared background server). That binds each cook to its own conversation without reading the
  screen, even with other Codex sessions in the same folder, and the same command resumes it later. Spike findings
  in `$KITCHEN_NOTES/spike-codex.md`. Otherwise launched plain, no flags (any flag, `--approve-for-me` included, pushes Codex into a private
  mode its control socket can't reach; spike findings in `docs/spikes/`). Kitchen sends the role and every ticket
  through Codex's control socket (`turn/start`), with `--approve-for-me`'s settings (`on-request`, `auto_review`,
  workspace-write) on each turn, and hears "turn finished" from the socket's own `turn/completed` event, matched by
  turn id. No notify hook for Codex. The supervisor holds that subscription; a turn that ends while it is down is
  checked against the thread's saved state on reconnect, and reported as interrupted if its outcome can't be
  confirmed.
- Agents launch like today's kitchen: through the user's login shell (`bash -lc`), so the profile reloads on every
  hire, with kitchen's own variables exported on top. Kitchen unsets only the few variables that say "which Claude
  session am I" (e.g. `CLAUDE_CODE_SESSION_ID`, `CLAUDE_CODE_MESSAGING_SOCKET`, `CLAUDE_CODE_CHILD_SESSION`), so a
  cook started from the sous doesn't think it is the sous. No saved environment snapshot.

### 4.4 Popups and stuck agents
An agent counts as started only once it checks in. If it hasn't within about 30 seconds, or reports that it is
blocked mid-turn, the supervisor sends the sous a copy of its screen. The sous decides, with its own judgment:
press a key (`kitchen press <cook> <key> --expect <text>`, refused if the expected text is no longer on screen), or
ask the head chef. Where a backend gives no "blocked" signal, the POC says so instead of pretending to detect it.
A cook marked blocked (a permission prompt, a Codex approval request) shows as blocked in `status` until its turn
moves on. A Codex cook counts as started once its visible window has opened the thread.

### 4.5 Commands
Every command prints JSON, failures print one error line with a code, except interactive `kitchen open` and
`kitchen hook`. Commands: `open` (`--resume`, `--detach` to run the sous in tmux), `close`, `hire` (`--role`,
`--model`, `--effort`, `--cwd`), `clock-out`, `ticket`, `reports` (`--ack`), `status` (compact, `--full`; replaces
`brigade`), `peek` (`--full`), `attach`, `press`, `unpause`, `roles`, `statusline`, `hook`. A global `--pretty`
indents any command's JSON (as Swarm does). A cook whose whole final message is `SILENT` (only when its ticket allows
it) files its report without waking the sous; that report counts as already read. Roles: eng, reviewer, qa,
_default. Claude agents keep today's `--remote-control=<kitchen>/<cook>` naming; tmux windows are named after their
cook. Each Claude agent's status line is the user's own plus a short kitchen segment.

### 4.6 Resume
Kitchen remembers each cook's backend, role and its own conversation id. `kitchen open --resume` resumes the sous's
conversation, leaves cooks that are still running alone, and relaunches dead ones with their backend's own resume
(`claude --resume <id>`, Codex's resume). With the sous still alive, it only restarts a dead supervisor. A backend or
session that can't resume gets a fresh launch, and the sous is told.

### 4.7 Living beside the Python kitchen
The POC runs on the same machine as today's kitchen, which is also called `kitchen`. It must never reach it: all
state under `KITCHEN_HOME`, its own tmux server under `KITCHEN_HOME`, its own binary first on every agent's PATH
and called by absolute path from hooks.

## Chunks

### Global Constraints
- Product stage: proof of concept (§3). The bar is simplicity: fewer lines and concepts; no safeguard for a failure
  nobody has hit.
- Rust, one binary. macOS first; Linux not designed out.
- Folders outside git are first-class: everything works the same in a plain folder as in a repo.
- Never edit the user's global Claude or Codex config, and never handle login.
- No reading screens or pressing keys on a timer to deliver tickets.
- Only the tmux backend names tmux.
- `kitchen hook` never fails and prints nothing.
- Never touch the Python kitchen's state or tmux servers (§4.7).
- Done-when evidence is real command output from this machine.
- Work on feature branches in ~/plow-pbc/plow-pbc-kitchen; nothing is pushed until the head chef validates the POC.

### Chunk 1: Spike
Implements: §4.3
Interfaces: produces a short written finding per backend that later chunks build on
Done when: command output shows (a) a Claude cook in tmux, in auto mode, receiving a ticket through its inbox from a
separate process and doing real file-editing work from it, plus how it treats a ticket asking it to change its own
`CLAUDE.md`; (b) a Codex cook, launched as today with `--approve-for-me`, receiving a ticket through its control
socket in the thread a person watching it sees, or a clear report of why not and the options; (c) for each, the
signal that says a ticket's turn finished and how it ties back to that ticket.

### Chunk 2: Core loop
Implements: §4.1, §4.2, §4.3 (Claude), §4.5, §4.7
Interfaces: consumes Chunk 1 · produces the commands, the supervisor, the host and adapter pieces, and the plugin (hooks,
sous prompt, cook roles, kitchen skill)
Done when: a recorded run where a sous (once in the user's terminal, once with `--detach`) hires a Claude cook,
tickets it, and gets its report; the same round trip passes on the test-only backend; a search shows tmux named only
in the tmux backend; a ticket to a busy cook waits and then lands; a report sent while the sous was down arrives when
it comes back; the same run works in a plain (non-git) folder; output shows the agents run the POC binary and nothing of the Python kitchen was touched.

### Chunk 3: Codex cooks
Implements: §4.3 (Codex)
Interfaces: consumes Chunk 2
Done when: the Chunk 2 round trip works with a Codex cook; two Codex cooks (and a user's own Codex session) in one
folder each get the right tickets, so a cook's thread is identified by more than its folder; a ticket that needs an
approval escalation shows what happens; model and effort are set per turn; a turn that finishes while the
supervisor is down is reconciled.

### Chunk 4: Popups and stuck agents
Implements: §4.4
Interfaces: consumes Chunk 2
Done when: a staged startup popup on a Claude and a Codex cook is noticed, the sous gets the screen, and a
`kitchen press` clears it; a press whose expected text is gone is refused.

### Chunk 5: Resume
Implements: §4.6
Interfaces: consumes Chunks 2 and 3
Done when: with a Claude and a Codex cook mid-conversation, killing the whole tmux server then `kitchen open --resume`
brings back the sous and both cooks in their earlier conversations; restarting only the sous's terminal leaves live
cooks untouched.
