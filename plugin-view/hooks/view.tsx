import type { Register } from 'claude-code'

// Draws a prompt the kitchen plugin submitted as the one-line summary kitchen's supervisor wrote
// beside it in this session's mailbox. The kitchen plugin can't draw its own prompts' rows (a
// plugin's hooks never run on what it submitted), so this separate plugin does. ctrl+o, or a
// prompt with no summary, keeps Claude's own row; the model reads the full text either way.
export const register: Register = on => {
  const summaries = new Map<string, string>()
  const read = new Set<string>()
  // Each delivery file is written once before its prompt is submitted, so reading the files not
  // read before, as each prompt is submitted, keeps drawing a lookup. A file that can't be read is
  // passed over; its row keeps Claude's drawing.
  on('prompt.submit', async ($, e, next) => {
    const home = await $.env.get('KITCHEN_INSTANCE')
    const execution = await $.env.get('KITCHEN_EXECUTION')
    if (home && execution) {
      const box = `${home}/agents/${execution}/mailbox`
      for (const { name } of await $.fs.list(box).catch(() => [])) {
        if (!name.endsWith('.json') || read.has(name)) continue
        read.add(name)
        try {
          const delivery = JSON.parse(await $.fs.read(`${box}/${name}`))
          if (typeof delivery.summary === 'string') summaries.set(delivery.text, delivery.summary)
        } catch {}
      }
    }
    return next(e)
  })
  on('ui.render', { component: 'UserMessage' }, ($, e, next) => {
    const { origin, isExpanded, text } = e.props
    const summary = summaries.get(text)
    if (isExpanded || origin.kind !== 'plugin' || origin.name !== 'kitchen' || summary === undefined) {
      return next(e)
    }
    const { Text } = $.ui.resolve(e)
    return <Text wrap="truncate-end">{summary}</Text>
  })
}
