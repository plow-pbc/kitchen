import type { Register } from 'claude-code'

// Kitchen drops each ticket in ./inbox and deletes the file once the ticket's prompt has started.
// Until then this submits it once per session, as the user's own words.
export const register: Register = on => {
  on('session.start', async ($, e, next) => {
    const result = await next(e)
    const inbox = `${$.plugin.root}/inbox`
    const sent = new Set<string>()
    let sending = false
    $.clock.every(1000, async () => {
      if (sending || !(await $.fs.exists(inbox))) return
      const names = (await $.fs.list(inbox)).map(f => f.name)
      const next = names.filter(n => n.endsWith('.txt') && !sent.has(n)).sort()[0]
      if (!next) return
      sending = true
      try {
        sent.add(next)
        const text = await $.fs.read(`${inbox}/${next}`)
        const submitted = await $.prompt.submit({ text, asUser: true })
        if ('drop' in submitted) sent.delete(next)
      } catch {
        sent.delete(next)
      } finally {
        sending = false
      }
    })
    return result
  })
}
