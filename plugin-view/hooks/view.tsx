import type { EngineInterface, Register } from 'claude-code'

// Draws a prompt the kitchen plugin submitted as the one-line summary kitchen's supervisor wrote
// beside it in this session's mailbox. The kitchen plugin can't draw its own prompts' rows (a
// plugin's hooks never run on what it submitted), so this separate plugin does. ctrl+o, or a
// prompt with no summary, keeps Claude's own row; the model reads the full text either way.
//
// Claude Code draws a submitted prompt's row before prompt.submit hooks run, and keeps that first
// drawing until the submit settles, so the row's own first drawing reads the mailbox. Each
// delivery file is written once before its prompt is submitted, so a row found in no file
// never gains a summary, and the mailbox is read again only for a row not looked up before.
const summaries = new Map<string, string>()
const read = new Set<string>()
const looked = new Set<string>()
let reading: Promise<void> | undefined

function readMailbox($: EngineInterface) {
  reading ??= readNew($).finally(() => (reading = undefined))
  return reading
}

// A file that can't be read is passed over; its row keeps Claude's drawing.
async function readNew($: EngineInterface) {
  const home = await $.env.get('KITCHEN_INSTANCE')
  const execution = await $.env.get('KITCHEN_EXECUTION')
  if (!home || !execution) return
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

export const register: Register = on => {
  on('ui.render', { component: 'UserMessage' }, ($, e, next) => {
    const { origin, isExpanded, text } = e.props
    if (isExpanded || origin.kind !== 'plugin' || origin.name !== 'kitchen') return next(e)
    const draw = () => {
      looked.add(text)
      const summary = summaries.get(text)
      if (summary === undefined) return next(e)
      const { Text } = $.ui.resolve(e)
      return <Text wrap="truncate-end">{summary}</Text>
    }
    return looked.has(text) ? draw() : readMailbox($).then(draw)
  })
}
