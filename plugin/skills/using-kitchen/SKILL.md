---
name: using-kitchen
description: Use the isolated kitchen CLI to hire cooks, queue tickets, inspect status, and acknowledge reports.
---
The kitchen binary on PATH belongs to this session's KITCHEN_HOME. Never substitute
a different binary or home. Commands return JSON; failures return an error code.

- `kitchen hire NAME [--role eng|review] [--cwd PATH]`: start a Claude cook.
- `kitchen ticket NAME "TEXT"`: queue a ticket, even before the cook is ready.
- `kitchen status`: agents, readiness, active and queued tickets, reports.
- `kitchen peek NAME`: current screen (unsupported on a host without a screen).
- `kitchen reports`: unacknowledged reports.
- `kitchen reports --ack ID`: acknowledge one report after reading it.
- `kitchen clock-out NAME`: stop a cook; outstanding tickets become interrupted.
- `kitchen close`: stop this kitchen and its supervisor.

Only the sous manages the brigade. Cooks work on tickets and report via their
finish hook. Do not paste tickets into panes or send duplicate completion messages.
The `view` field in status tells the user how to view a hosted agent.
