---
name: using-kitchen
description: Use the isolated kitchen CLI to hire cooks, queue tickets, inspect status, and acknowledge reports.
---
The kitchen binary on PATH belongs to this session's KITCHEN_HOME. Never substitute
a different binary or home. Commands return JSON; failures return an error code.

- `kitchen hire NAME [--backend claude|codex] [--role eng|reviewer|qa|_default] [--cwd PATH] [--model MODEL] [--effort EFFORT]`: start a cook. Codex sends its role before opening the visible window; tickets can queue meanwhile.
- `kitchen ticket NAME "TEXT"`: queue a ticket, even before the cook is ready.
- `kitchen ls`: list known kitchens and running supervisors.
- `kitchen open [--detach] [--model MODEL] [--effort EFFORT]`: start the sous; if already open, use `attach sous`.
- `kitchen roles`: available roles; the default is `_default`.
- `kitchen status [--full]`: compact state, active ticket, unread count and ctx %; full includes history.
- `kitchen unpause NAME`: clear a pause and release queued work.
- `kitchen attach NAME`: attach the user's terminal to a hosted agent; no JSON.
- `kitchen peek NAME [--full]`: busy/idle verdict and readable screen lines (unsupported without a screen).
- `kitchen reports`: unacknowledged reports.
- `kitchen reports --ack ID`: acknowledge one report after reading it.
- `kitchen clock-out NAME`: stop a cook; outstanding tickets become interrupted.
- `kitchen close`: stop this kitchen and its supervisor.

Only the sous manages the brigade. Cooks work on tickets and report via their
finish hook. Do not paste tickets into panes or send duplicate completion messages.
Use `kitchen attach NAME` to view a hosted agent. A foreground sous is already in
the user's terminal. From an ordinary shell, commands select the current project
folder by walking up from cwd. Inside agents, `KITCHEN_INSTANCE` selects the kitchen
regardless of cwd; `--kitchen NAME` (or the kitchen id from status) selects another kitchen
under the same KITCHEN_HOME.

`kitchen ticket sous --kitchen NAME "TEXT"` sends work to another project's sous.
It completes on acceptance, without a Stop report. Answer with `kitchen ticket sous --kitchen <sender> --reply-to <ticket-id> "your answer"`.
Report IDs display an unambiguous prefix; acknowledge by that prefix or the full ID. Head-chef turns sent directly to a cook arrive as
untracked reports. `$KITCHEN_WIKI` persists for this project; `$KITCHEN_NOTES` is
cleared on close. Reports and status include context usage from the transcript;
unknown usage stays unknown rather than being guessed.

Peer answers carry `--reply-to` and no reply invitation; do not answer an answer.

Startup/permission alerts include a screen snapshot. Inspect it, then use
`kitchen press NAME KEY --expect "visible text"` or ask the head chef. Keys include
single letters/digits and Enter, Escape, arrow keys, Tab. Stale text is refused;
`peek --full` includes history but press guards only the visible pane. Tickets wait
for startup check-in and remain active during permission blocks. Native progress
clears the block. No generic silent-hang detection or automatic key pressing.

`--pretty` is global: it indents the same JSON without changing errors. A ticket
may explicitly permit an exact `SILENT` final response; those reports are saved
and listed by `reports`, but do not produce a sous notification.
