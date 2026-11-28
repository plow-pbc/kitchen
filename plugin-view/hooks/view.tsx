import type { Register } from 'claude-code'

// Draws a report kitchen's supervisor sent through the kitchen plugin as one line:
// `kitchen · <cook> · <first line of the cook's answer>`. The kitchen plugin can't draw its own
// prompts' rows (a plugin's hooks never run on what it submitted), so this separate plugin does.
// The row is read from the report's own text, so its first drawing is already one line. ctrl+o,
// or any other prompt, keeps Claude's own row; the model reads the full text either way.
export const register: Register = on => {
  on('ui.render', { component: 'UserMessage' }, ($, e, next) => {
    const { origin, isExpanded, text } = e.props
    const summary = origin.kind === 'plugin' && origin.name === 'kitchen' && !isExpanded && summarize(text)
    if (!summary) return next(e)
    const { Text } = $.ui.resolve(e)
    return <Text wrap="truncate-end">{summary}</Text>
  })
}

// A report as the supervisor writes it (src/supervisor.rs):
//   From: kitchen-supervisor
//   Cook <name> · ticket <id> · ctx=<n>
//   Report <id> (<outcome>)
//   <the cook's answer, or a notice's reason>
//   Acknowledge with: kitchen reports --ack <id>
// Only that whole envelope collapses: any other text, or a malformed one, keeps Claude's row.
function summarize(text: string): string | undefined {
  const lines = text.split('\n')
  const last = lines.length - 1
  const cook = /^Cook (\S+) · ticket \S+ · ctx=\S+$/.exec(lines[1] ?? '')?.[1]
  const id = /^Report (\S+) \([^()\s]+\)$/.exec(lines[2] ?? '')?.[1]
  if (
    lines[0] !== 'From: kitchen-supervisor' ||
    !cook ||
    !id ||
    last < 3 ||
    lines[last] !== `Acknowledge with: kitchen reports --ack ${id}`
  ) {
    return undefined
  }
  const first = lines.slice(3, last).find(l => l.trim() !== '') ?? ''
  return `kitchen · ${cook} · ${first.trim()}`
}
