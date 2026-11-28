import type { Register } from 'claude-code'

// Draws a prompt the kitchen plugin submitted as the one-line summary kitchen's supervisor wrote
// beside it in this session's mailbox. The kitchen plugin can't draw its own prompts' rows (a
// plugin's hooks never run on what it submitted), so this separate plugin does. ctrl+o, or a
// prompt with no summary, keeps Claude's own row; the model reads the full text either way.
export const register: Register = on => {
  const summaries = new Map<string, string>()
  const read = new Set<string>()
  on('ui.render', { component: 'UserMessage' }, async ($, e, next) => {
    const { origin, isExpanded, text } = e.props
    if (isExpanded || origin.kind !== 'plugin' || origin.name !== 'kitchen') return next(e)
    if (!summaries.has(text)) {
      const home = await $.env.get('KITCHEN_INSTANCE')
      const execution = await $.env.get('KITCHEN_EXECUTION')
      if (!home || !execution) return next(e)
      const box = `${home}/agents/${execution}/mailbox`
      // Each delivery file is written once, so only files not read before are read.
      for (const { name } of await $.fs.list(box).catch(() => [])) {
        if (!name.endsWith('.json') || read.has(name)) continue
        read.add(name)
        const delivery = JSON.parse(await $.fs.read(`${box}/${name}`))
        if (typeof delivery.summary === 'string') summaries.set(delivery.text, delivery.summary)
      }
    }
    const summary = summaries.get(text)
    if (summary === undefined) return next(e)
    const { Text } = $.ui.resolve(e)
    return <Text wrap="truncate-end">{summary}</Text>
  })
}
