import { expect, mock, test } from 'claude-code/testing'

const BOX = '/k/agents/x/mailbox'

// A mailbox in memory beneath the mod: file name to contents, folders as ''.
function mailbox(on: Parameters<Parameters<typeof test>[1]>[1], files: Record<string, string>) {
  const box = new Map(Object.entries(files))
  mock.env(on, { KITCHEN_INSTANCE: '/k', KITCHEN_EXECUTION: 'x' })
  on('session.start', (_, e) => ({ cwd: e.cwd }))
  on('session.version', () => ({ value: { version: 'test' } }))
  on('fs.list', () => ({
    value: [...box.keys()].map(name => ({ name, kind: 'file' as const, size: 0, mtimeMs: 0 })),
  }))
  on('fs.read', (_, e) => ({ value: box.get(e.path.slice(BOX.length + 1)) ?? '' }))
  on('fs.write', (_, e) => (box.set(e.path.slice(BOX.length + 1), e.text), { value: undefined }))
  on('process.run', (_, e) => {
    const name = e.argv[1].slice(BOX.length + 1)
    if (box.has(name)) return { value: { exitCode: 1, stdout: '', stderr: 'File exists' } }
    box.set(name, '')
    return { value: { exitCode: 0, stdout: '', stderr: '' } }
  })
  return box
}
const delivery = (text: string) => JSON.stringify({ execution: 'x', text })

test('a submit that never settles is refused and the mailbox goes on', async ($, on) => {
  const clock = mock.clock(on)
  const box = mailbox(on, { 't1.json': delivery('first'), 't2.json': delivery('second') })
  const submitted: string[] = []
  on('prompt.submit', (_, e) => {
    submitted.push(e.text)
    return e.text === 'first' ? new Promise(() => {}) : { text: e.text }
  })
  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  await clock.advance(1000)
  expect(submitted).toEqual(['first'])
  await clock.advance(59_000)
  expect(box.has('t1.refused')).toBe(false)
  await clock.advance(1000)
  expect(box.get('t1.refused')).toBe('the submit did not settle within 60 s')
  await clock.advance(1000)
  expect(submitted).toEqual(['first', 'second'])
  expect(box.has('t2.accepted')).toBe(true)
})

test('a claim left without an outcome by an earlier load is refused as lost', async ($, on) => {
  mock.clock(on)
  const box = mailbox(on, {
    't1.json': delivery('lost'),
    't1.claimed': '',
    't2.json': delivery('done'),
    't2.claimed': '',
    't2.accepted': '',
  })
  on('prompt.submit', (_, e) => ({ text: e.text }))
  await $.session.start({ cwd: '/', surface: 'terminal', isInteractive: true })
  expect(box.get('t1.refused')).toBe('claim lost across a reload')
  expect(box.has('t2.refused')).toBe(false)
})
