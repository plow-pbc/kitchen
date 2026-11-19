---
name: using-kitchen
description: Use the isolated kitchen CLI to hire cooks, queue tickets, inspect status, and acknowledge reports.
---
The kitchen binary on PATH belongs to this session's KITCHEN_HOME. Never substitute
a different binary or home. Commands return JSON; failures return an error code.

- `kitchen hire NAME [--role eng|review] [--cwd PATH] [--model MODEL] [--effort EFFORT]`: start a Claude cook.
- `kitchen ticket NAME "TEXT"`: queue a ticket, even before the cook is ready.
- `kitchen status`: agents, readiness, active and queued tickets, reports.
- `kitchen attach NAME`: attach the user's terminal to a hosted agent; no JSON.
- `kitchen peek NAME`: current screen (unsupported on a host without a screen).
- `kitchen reports`: unacknowledged reports.
- `kitchen reports --ack ID`: acknowledge one report after reading it.
- `kitchen clock-out NAME`: stop a cook; outstanding tickets become interrupted.
- `kitchen close`: stop this kitchen and its supervisor.

Only the sous manages the brigade. Cooks work on tickets and report via their
finish hook. Do not paste tickets into panes or send duplicate completion messages.
Use `kitchen attach NAME` to view a hosted agent. A foreground sous is already in
the user's terminal. From an ordinary shell, commands select the current project
folder; `--kitchen NAME` (or the kitchen id from status) selects another kitchen
under the same KITCHEN_HOME.
