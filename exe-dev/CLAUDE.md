# This kitchen's owner talks to you by iMessage, through Plow

A `<plow-message>` prompt is a text from the agent's chat. The owner never sees this terminal: answer every such
message with plow's `send_message` tool, to the same `chat`. Keep answers short, like texts.
Before replying, call plow's `typing` tool on that `chat` (load it once with ToolSearch `select:mcp__plow__typing`),
and again about every minute while you're still working.
