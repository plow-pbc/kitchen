import type { Register } from 'claude-code'

// Kitchen's supervisor writes each ticket or report for this session to its mailbox as
// <key>.json. The mod claims one by creating the folder <key>.claimed, which only one caller
// can do, so a reload, restart or overlapping timer never submits it twice. Once the submit
// settles it writes <key>.accepted (the prompt's turn has started) or <key>.refused (why not).
// A submit that has not settled after SUBMIT_TIMEOUT_MS is refused, so one prompt never holds
// the rest of the mailbox.
const SUBMIT_TIMEOUT_MS = 60_000

export const register: Register = on => {
  on('session.start', async ($, e, next) => {
    const result = await next(e)
    const home = await $.env.get('KITCHEN_INSTANCE')
    const execution = await $.env.get('KITCHEN_EXECUTION')
    if (!home || !execution) return result
    const box = `${home}/agents/${execution}/mailbox`
    const { version } = await $.session.version()
    // A claim with no outcome was taken by this mod before a reload or restart, whose submit
    // can no longer report back.
    const found = new Set((await $.fs.list(box)).map(f => f.name))
    for (const name of found) {
      const key = name.slice(0, -'.claimed'.length)
      if (name.endsWith('.claimed') && !found.has(`${key}.accepted`) && !found.has(`${key}.refused`)) {
        await $.fs.write(`${box}/${key}.refused`, 'claim lost across a reload')
      }
    }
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
          const claim = await $.process.run(['/bin/mkdir', `${box}/${key}.claimed`])
          if (claim.exitCode !== 0) continue
          let outcome = 'accepted'
          let detail = ''
          try {
            const delivery = JSON.parse(await $.fs.read(`${box}/${name}`))
            if (delivery.execution !== execution) {
              ;[outcome, detail] = ['refused', 'the delivery names another session']
            } else {
              const timeout = $.clock.sleep(SUBMIT_TIMEOUT_MS).then(() => 'timeout' as const)
              const submitted = await Promise.race([$.prompt.submit({ text: delivery.text, asUser: true }), timeout])
              if (submitted === 'timeout') [outcome, detail] = ['refused', `the submit did not settle within ${SUBMIT_TIMEOUT_MS / 1000} s`]
              else if ('drop' in submitted) [outcome, detail] = ['refused', `a prompt hook dropped it: ${submitted.drop}`]
            }
          } catch (error) {
            ;[outcome, detail] = ['refused', String(error)]
          }
          // The supervisor settles a claim left without an outcome, so a failed write is shown
          // here and the mailbox goes on.
          try {
            await $.fs.write(`${box}/${key}.${outcome}`, detail)
          } catch (error) {
            $.ui.toast(`kitchen could not record delivery ${key}: ${String(error)}`)
          }
        }
      } finally {
        running = false
      }
    })
    return result
  })
}
