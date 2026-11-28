import { expect, mock, test } from 'claude-code/testing'

const BOX = '/k/agents/e1/mailbox'
const REPORT = 'From: kitchen-supervisor\nCook eng · ticket 1a2b3c4d · ctx=3%\nReport 9f8e (completed)\nDone.'
const TICKET = 'Kitchen ticket 5e6f\nDo the thing.'
const files: Record<string, string> = {
  'report-a.json': JSON.stringify({ execution: 'e1', text: REPORT, summary: 'kitchen · eng · Done.' }),
  'report-b.json': '{ half written',
  'ticket.json': JSON.stringify({ execution: 'e1', text: TICKET }),
}
const row = (text: string, isExpanded = false) => ({
  plugin: 'kitchen-view',
  component: 'UserMessage',
  props: { text, isExpanded, origin: { kind: 'plugin', name: 'kitchen', asUser: true } },
}) as const

for (const surface of ['terminal', 'desktop'] as const) {
  // Claude Code draws a submitted prompt's row before any prompt.submit hook runs, so the first
  // drawing has to find the summary itself.
  test(`${surface}: a report row is its summary from its first drawing; ctrl+o and other rows keep Claude's`, async ($, on) => {
    mock.env(on, { KITCHEN_INSTANCE: '/k', KITCHEN_EXECUTION: 'e1' })
    let lists = 0
    const reads: string[] = []
    on('fs.list', () => {
      lists += 1
      return { value: Object.keys(files).map(name => ({ name, kind: 'file' as const, size: 1 })) }
    })
    on('fs.read', (_, e) => {
      const name = e.path.slice(BOX.length + 1)
      reads.push(name)
      if (name === 'ticket.json') throw new Error('unreadable')
      return { value: files[name] }
    })
    // Two rows drawn at once share one read of the mailbox.
    const [shown, again] = await Promise.all([$.ui.mount({ ...row(REPORT), surface }), $.ui.mount({ ...row(REPORT), surface })])
    for (const view of [shown, again]) {
      expect(await view.find({ type: 'Text' })).toEqual(expect.objectContaining({ text: 'kitchen · eng · Done.' }))
      await view.unmount()
    }
    expect(lists).toBe(1)
    // A file that can't be read or parsed is passed over, and the rest are still read, once each.
    expect(reads.sort()).toEqual(['report-a.json', 'report-b.json', 'ticket.json'])
    for (const props of [row(TICKET), row(TICKET), row(REPORT, true)]) {
      const native = await $.ui.mount({ ...props, surface })
      expect(await native.find({ text: 'kitchen · eng · Done.' })).toBeUndefined()
      await native.unmount()
    }
    // A row with no summary is looked up once; its delivery file was written before it was drawn.
    expect(lists).toBe(2)
    expect(reads.length).toBe(3)
  })
}
