import type { Register } from 'claude-code'

// Kitchen's supervisor writes each ticket or report for this session to its mailbox as
// <key>.json. The mod claims one by renaming it to <key>.claimed, which only one caller can do,
// so a reload, restart or overlapping timer never submits it twice, and one the supervisor
// withdrew first is never claimed. The claim is touched to record when it was taken. Once the
// submit settles it writes <key>.accepted (the prompt's turn has started) or <key>.refused.
// The mailbox waits SUBMIT_TIMEOUT_MS for a submit, then moves on while that submit goes on and
// records its own outcome when it settles.
const SUBMIT_TIMEOUT_MS = 60_000

export const register: Register = on => {
  on('session.start', async ($, e, next) => {
    const result = await next(e)
    const home = await $.env.get('KITCHEN_INSTANCE')
    const execution = await $.env.get('KITCHEN_EXECUTION')
    if (!home || !execution) return result
    const box = `${home}/agents/${execution}/mailbox`
    const { version } = await $.session.version()
    await $.fs.write(`${box}/ready`, version)
    const deliver = async (key: string) => {
      let outcome = 'accepted'
      let detail = ''
      try {
        const delivery = JSON.parse(await $.fs.read(`${box}/${key}.claimed`))
        if (delivery.execution !== execution) {
          ;[outcome, detail] = ['refused', 'the delivery names another session']
        } else {
          const submitted = await $.prompt.submit({ text: delivery.text, asUser: true })
          if ('drop' in submitted) [outcome, detail] = ['refused', `a prompt hook dropped it: ${submitted.drop}`]
        }
      } catch (error) {
        ;[outcome, detail] = ['refused', String(error)]
      }
      // The supervisor settles a claim left without an outcome, so a failed write is shown here.
      try {
        await $.fs.write(`${box}/${key}.${outcome}`, detail)
      } catch (error) {
        $.ui.toast(`Kitchen could not record the delivery result (${key}: ${String(error)})`)
      }
    }
    let running = false
    $.clock.every(1000, async () => {
      if (running) return
      running = true
      try {
        const names = new Set((await $.fs.list(box)).map(f => f.name))
        for (const name of [...names].sort()) {
          const key = name.slice(0, -'.json'.length)
          if (!name.endsWith('.json') || names.has(`${key}.claimed`)) continue
          const claim = await $.process.run(['/bin/mv', `${box}/${name}`, `${box}/${key}.claimed`])
          if (claim.exitCode !== 0) continue
          await $.process.run(['/usr/bin/touch', `${box}/${key}.claimed`])
          await Promise.race([deliver(key), $.clock.sleep(SUBMIT_TIMEOUT_MS)])
        }
      } finally {
        running = false
      }
    })
    return result
  })
}
