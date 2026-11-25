import type { Register } from 'claude-code'

// Kitchen's supervisor writes each ticket or report for this session to its mailbox as
// <key>.json. Each is claimed with <key>.claimed before it is submitted, so a reload or restart
// never submits it twice; a refusal is written to <key>.refused for the supervisor to report.
export const register: Register = on => {
  on('session.start', async ($, e, next) => {
    const result = await next(e)
    const home = await $.env.get('KITCHEN_INSTANCE')
    const execution = await $.env.get('KITCHEN_EXECUTION')
    if (!home || !execution) return result
    const box = `${home}/agents/${execution}/mailbox`
    const { version } = await $.session.version()
    await $.fs.write(`${box}/ready`, version)
    let running = false
    $.clock.every(1000, async () => {
      if (running) return
      running = true
      try {
        const names = new Set((await $.fs.list(box)).map(f => f.name))
        for (const name of [...names].sort()) {
          const key = name.slice(0, -'.json'.length)
          if (!name.endsWith('.json') || names.has(`${key}.claimed`)) continue
          await $.fs.write(`${box}/${key}.claimed`, '')
          let refusal: string | undefined
          try {
            const delivery = JSON.parse(await $.fs.read(`${box}/${name}`))
            if (delivery.execution !== execution) {
              refusal = 'the delivery names another session'
            } else {
              const submitted = await $.prompt.submit({ text: delivery.text, asUser: true })
              if ('drop' in submitted) refusal = `a prompt hook dropped it: ${submitted.drop}`
            }
          } catch (error) {
            refusal = String(error)
          }
          if (refusal !== undefined) await $.fs.write(`${box}/${key}.refused`, refusal)
        }
      } finally {
        running = false
      }
    })
    return result
  })
}
