---
name: using-kitchen
description: Use the kitchen CLI to hire cooks, queue tickets, inspect status, and acknowledge reports.
---
Only the sous manages the brigade. Cooks work on tickets; Kitchen collects each
cook’s final response. Do not paste tickets into panes or send duplicate completion
messages.

Use the kitchen binary on PATH and this session’s KITCHEN_HOME. Never substitute
a different binary or home. Status and reports return JSON. `open` uses the user’s
terminal unless detached; `attach` takes over the terminal without printing JSON.

- `kitchen open`: start the sous.
- `kitchen close`: stop the kitchen and forget its agents.
- `kitchen hire eng`: start a cook. Use `kitchen hire --help` for options.
- `kitchen ticket eng "Implement the assigned change and report the result."`: queue a ticket, even before the cook is ready.
- `kitchen status`: agent state, readiness, tickets, and reports.
- `kitchen attach eng`: view a hosted agent in the user’s terminal.
- `kitchen peek eng`: the captured screen as JSON.
- `kitchen reports`: list unacknowledged reports. Acknowledge a report after reading it with `kitchen reports --ack 12345678-1234-1234-1234-123456789abc`, using its report ID.
- `kitchen clock-out eng`: stop a cook and mark outstanding tickets interrupted.

From a shell, select the project folder or use `--kitchen demo` with a project
folder name or kitchen ID. A foreground sous is already in the user’s terminal.
