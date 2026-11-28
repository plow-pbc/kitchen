import { expect, mock, test } from 'claude-code/testing'

const BOX = '/k/agents/e1/mailbox'
const REPORT = 'From: kitchen-supervisor\nCook eng · ticket 1a2b3c4d · ctx=3%\nReport 9f8e (completed)\nDone.'
const files: Record<string, string> = {
  'report-a.json': JSON.stringify({ execution: 'e1', text: REPORT, summary: 'kitchen · eng · Done.' }),
  'report-b.json': '{ half written',
  'ticket.json': JSON.stringify({ execution: 'e1', text: 'a ticket' }),
}
const row = (text: string, isExpanded = false) => ({
  plugin: 'kitchen-view',
  component: 'UserMessage',
  props: { text, isExpanded, origin: { kind: 'plugin', name: 'kitchen', asUser: true } },
}) as const

for (const surface of ['terminal', 'desktop'] as const) {
  test(`${surface}: a report row is its summary; a miss or ctrl+o keeps Claude's row unread`, async ($, on) => {
    mock.env(on, { KITCHEN_INSTANCE: '/k', KITCHEN_EXECUTION: 'e1' })
    let lists = 0
    on('fs.list', () => {
      lists += 1
      return { value: Object.keys(files).map(name => ({ name, kind: 'file' as const, size: 1 })) }
    })
    on('fs.read', (_, e) => {
      const name = e.path.slice(BOX.length + 1)
      if (name === 'ticket.json') throw new Error('unreadable')
      return { value: files[name] }
    })
    on('prompt.submit', (_, e) => ({ text: e.text }))
    // A file that can't be read or parsed is passed over, and the rest are still read.
    await $.prompt.submit({ text: REPORT, asUser: true })
    expect(lists).toBe(1)
    const shown = await $.ui.mount({ ...row(REPORT), surface })
    expect(await shown.find({ type: 'Text' })).toEqual(expect.objectContaining({ text: 'kitchen · eng · Done.' }))
    await shown.unmount()
    for (const props of [row('not a report'), row(REPORT, true)]) {
      const native = await $.ui.mount({ ...props, surface })
      expect(await native.find({ text: 'kitchen · eng · Done.' })).toBeUndefined()
      await native.unmount()
    }
    // Drawing never reads the mailbox.
    expect(lists).toBe(1)
  })
}
