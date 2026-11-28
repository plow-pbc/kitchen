import { expect, test } from 'claude-code/testing'

// The text src/supervisor/tests.rs pins as the supervisor's report layout; change both together.
const NOTICE =
  'From: kitchen-supervisor\nCook eng · ticket untracked · ctx=unknown\nReport 9f8e (blocked)\n\n' +
  'No startup check-in within 30 seconds.\nLook at its screen with kitchen peek eng.\n' +
  'Acknowledge with: kitchen reports --ack 9f8e'
const REPORT =
  'From: kitchen-supervisor\nCook eng-2 · ticket 1a2b3c4d · ctx=3%\nReport 7c6d (completed)\n' +
  '  Done: parser fixed.  \nSecond line.\nAcknowledge with: kitchen reports --ack 7c6d'
const row = (text: string, isExpanded = false, name = 'kitchen') => ({
  plugin: 'kitchen-view',
  component: 'UserMessage',
  props: { text, isExpanded, origin: { kind: 'plugin', name, asUser: true } },
}) as const

for (const surface of ['terminal', 'desktop'] as const) {
  // Claude Code draws a submitted prompt's row before any prompt.submit hook runs, so the row
  // comes from the text alone, with nothing to look up.
  test(`${surface}: a report row is one line from its first drawing`, async $ => {
    for (const [text, line] of [
      [NOTICE, 'kitchen · eng · No startup check-in within 30 seconds.'],
      [REPORT, 'kitchen · eng-2 · Done: parser fixed.'],
    ]) {
      const shown = await $.ui.mount({ ...row(text), surface })
      expect(await shown.find({ type: 'Text' })).toEqual(expect.objectContaining({ text: line }))
      await shown.unmount()
    }
  })
  test(`${surface}: ctrl+o, tickets and other plugins' prompts keep Claude's row`, async $ => {
    const kept = [
      row(REPORT, true),
      row(REPORT, false, 'other'),
      row('Kitchen ticket 5e6f\nFrom: sous\nDo the thing.'),
      row(REPORT.replace('From: kitchen-supervisor', 'From: sous')),
      row(REPORT.slice(0, REPORT.lastIndexOf('\nAcknowledge'))),
      // A kitchen row whose envelope is malformed anywhere stays in full, so the fault shows.
      ...[
        ['--ack 7c6d', '--ack '],
        ['--ack 7c6d', '--ack 7c6e'],
        [' · ctx=3%', ' · ctx='],
        [' (completed)', ' ()'],
        [' (completed)', ' ( )'],
        [' (completed)', ' (\t)'],
        [' · ctx=3%', ' · ctx= '],
        [' · ctx=3%', ' · ctx=\t'],
        ['Cook eng-2', 'Cook  '],
        ['Cook eng-2', 'Cook \t'],
        [' · ticket 1a2b3c4d', ' · ticket  '],
        ['Report 7c6d', 'Report \t'],
        ['Report 7c6d', 'Report '],
        [' · ticket 1a2b3c4d', ' · ticket '],
        ['Cook eng-2', 'Cook '],
      ].map(([from, to]) => row(REPORT.replace(from!, to!))),
    ]
    for (const props of kept) {
      const native = await $.ui.mount({ ...props, surface })
      expect(await native.find({ text: 'kitchen · eng' })).toBeUndefined()
      await native.unmount()
    }
  })
}
