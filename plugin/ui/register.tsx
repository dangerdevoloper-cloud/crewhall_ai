// The Crewhall band above the prompt, its toasts, and the optional pane (/crewhall-panel). Everything comes from
// `crewhall status --json`, run every 3 s while the project has a crew/; nothing here calls a model.

import { atom, read, update } from 'claude-code'
import type { EngineInterface, Register } from 'claude-code'

import {
  bandRuns,
  budgetShare,
  changes,
  COLOR,
  currentTask,
  failedSteps,
  gateAge,
  modeLabel,
  nameOf,
  slotColor,
  workerState,
} from './crew'
import type { CrewPeek, CrewReport, CrewSeen, CrewView, CrewWaitItem } from './types'

// Change a tag when that value's fields change: it declines what an earlier version stored.
const view = atom({ plugin: 'crewhall', key: 'view' } as const, null as CrewView | null, { shape: 'view-1' })
const seen = atom({ plugin: 'crewhall', key: 'seen' } as const, { keys: [], mode: null } as CrewSeen, { shape: 'seen-1' })
const peek = atom({ plugin: 'crewhall', key: 'peek' } as const, null as CrewPeek | null, { shape: 'peek-1' })

const PANE = 'crewhall'
const OPEN_KEY = 'panel-open'
const POLL_MS = 3000

const binary = ($: EngineInterface) => `${$.plugin.root}/bin/crewhall`
const join = (dir: string, name: string) => (dir === '/' ? `/${name}` : `${dir}/${name}`)

/** The folder above `cwd` (or `cwd` itself) that holds `crew/`, looking no higher than the repository root. */
async function crewRoot($: EngineInterface, cwd: string): Promise<string | null> {
  let dir = cwd.replace(/\/+$/, '') || '/'
  for (;;) {
    if (await $.fs.exists(join(dir, 'crew'))) return dir
    if (dir === '/' || (await $.fs.exists(join(dir, '.git')))) return null
    dir = dir.slice(0, dir.lastIndexOf('/')) || '/'
  }
}

// The session's folder, and whether a poll is under way. A reload starts these over and runs session.start again.
let cwd = ''
let isPolling = false

async function forget($: EngineInterface) {
  if ((await read($, view)) !== null) await update($, view, () => null)
}

async function poll($: EngineInterface) {
  if (isPolling) return
  isPolling = true
  try {
    const root = await crewRoot($, cwd)
    if (root === null) return await forget($)
    const status = await $.process.run([binary($), 'status', '--json'], { cwd: root, timeoutMs: 10_000 })
    if (status.exitCode !== 0) return await forget($)
    const report = JSON.parse(status.stdout) as CrewReport
    let budgetPct: number | null = null
    if (report.settings.daily_token_budget != null) {
      const out = await $.process.run([binary($), 'budget'], { cwd: root, timeoutMs: 10_000 })
      budgetPct = out.exitCode === 0 ? budgetShare(out.stdout) : null
    }
    const at = await $.clock.now()
    await update($, view, () => ({ report, budgetPct, at, root }))
    const next = changes(report, await read($, seen))
    await update($, seen, () => next.seen)
    for (const text of next.toasts) $.ui.toast(text)
  } catch {
    // A missing binary, a refused read or output that is not a report: show nothing, toast nothing.
    await forget($).catch(() => undefined)
  } finally {
    isPolling = false
  }
}

/** The owner's own click: run `crewhall <args>` in the crew's folder, then read the crew again. */
async function act($: EngineInterface, args: string[]) {
  const v = await read($, view)
  if (v === null) return
  const out = await $.process.run([binary($), ...args], { cwd: v.root, timeoutMs: 30_000 }).catch((e: Error) => ({
    exitCode: 1,
    stdout: '',
    stderr: e.message,
  }))
  if (args[0] === 'peek') {
    await update($, peek, () => ({ worker: args[1] ?? '', text: out.exitCode === 0 ? out.stdout : out.stderr }))
  } else if (out.exitCode !== 0) {
    $.ui.toast(`crewhall ${args[0]} failed: ${out.stderr.split('\n')[0] ?? ''}`)
  }
  await poll($)
}

export const register: Register = on => {
  on('session.start', async ($, e, next) => {
    const started = await next(e)
    cwd = e.cwd
    await $.command.register({
      name: 'crewhall-panel',
      description: 'Show or hide the Crewhall pane: what needs you, the crew and the gate',
    })
    void poll($)
    $.clock.every(POLL_MS, () => poll($))
    if ((await $.store.get(OPEN_KEY)) === true) await $.ui.open({ id: PANE, title: 'Crewhall' })
    return started
  })

  on('command.run', { command: 'crewhall-panel' }, async $ => {
    if ((await $.ui.panes()).some(p => p.id === PANE)) {
      await $.ui.close({ id: PANE })
      return { text: 'Crewhall pane closed.' }
    }
    await $.ui.open({ id: PANE, title: 'Crewhall' })
    await $.store.set(OPEN_KEY, true)
    return { text: 'Crewhall pane opened. /crewhall-panel again hides it.' }
  })

  // Closed by the command or by the person's close mark, it stays closed next session; an unload keeps the choice.
  on('ui.close', async ($, e, next) => {
    if (e.id === PANE && e.origin.kind !== 'unload') await $.store.set(OPEN_KEY, false)
    return next(e)
  })

  on('ui.render', { component: 'AbovePrompt' }, async ($, e, next) => {
    const v = await read($, view)
    if (v === null || e.props.hasSurvey) return next(e)
    const { Box, Text } = $.ui.resolve(e)
    const runs = bandRuns(v.report, v.budgetPct, v.at, e.props.bodyColumns)

    return (
      <Box flexDirection="row">
        {runs.map(run => (
          <Text color={run.color}>{run.text}</Text>
        ))}
      </Box>
    )
  })

  on('ui.render', { component: 'Pane', requestId: PANE }, async ($, e) => {
    const { Box, Text, Button } = $.ui.resolve(e)
    const v = await read($, view)
    if (v === null) return <Text dimColor>No crew in this project, or crewhall status did not answer.</Text>
    const shown = await read($, peek)
    const r = v.report
    const slotOf = (id: string) => r.workers.findIndex(w => w.id === id)
    const who = (id: string) => {
      const i = slotOf(id)
      return <Text color={i < 0 ? COLOR.muted : slotColor(i)}>{i < 0 ? nameOf(r, id) : `${i + 1} ${nameOf(r, id)}`}</Text>
    }
    const keys = new Set<string>()
    const button = (key: string, label: string, args: string[], isPrimary = false) => {
      if (keys.has(key)) return null
      keys.add(key)
      return <Button key={key} label={label} variant={isPrimary ? 'primary' : undefined} onPress={() => act($, args)} />
    }
    const KIND: Record<string, string> = {
      waiting: 'permission or answer',
      handover: 'hand-over ready',
      owner_only: 'only you',
      question: 'question',
      proposal: 'proposal',
      alert: 'alert',
    }
    const buttons = (item: CrewWaitItem) => {
      const id = item.from
      const peekButton = () => button(`peek-${id}`, 'Peek', ['peek', id, '--lines', '20'])
      if (item.kind === 'waiting') {
        return [button(`allow-${id}`, 'Allow', ['allow', id], true), button(`deny-${id}`, 'Deny', ['deny', id]), peekButton()]
      }
      if (item.kind === 'handover' && item.task !== null) {
        const t = item.task
        return [
          button(`accept-${t}`, 'Accept', ['accept', t]),
          button(`send-back-${t}`, 'Send back', ['send-back', t, '--reason', 'sent back from the panel']),
        ]
      }
      return slotOf(id) >= 0 && item.kind !== 'owner_only' ? [peekButton()] : []
    }
    const gate = r.last_gate
    const age = gateAge(r, v.at)

    return (
      <Box flexDirection="column" gap={1}>
        <Box flexDirection="row" justifyContent="space-between">
          <Text weight="semibold">
            <Text color={COLOR.gold}>◆</Text> Crewhall
          </Text>
          <Text color={COLOR.muted}>{modeLabel(r.settings.mode)}</Text>
        </Box>

        <Box flexDirection="column" gap={1}>
          <Text color={COLOR.waiting} weight="semibold">
            NEEDS YOU · {r.waiting.length}
          </Text>
          {r.waiting.length === 0 && <Text color={COLOR.muted}>Nothing needs you.</Text>}
          {r.waiting.map(item => (
            <Box flexDirection="column" borderStyle="round" borderColor={COLOR.hair} paddingX={1}>
              <Text>
                {who(item.from)}
                <Text color={COLOR.muted}>
                  {item.task === null ? '' : ` · ${item.task}`} · {KIND[item.kind] ?? item.kind}
                </Text>
              </Text>
              <Text>{item.text}</Text>
              <Box flexDirection="row" gap={1}>
                {buttons(item)}
              </Box>
            </Box>
          ))}
          {shown !== null && (
            <Box flexDirection="column">
              <Text color={COLOR.muted}>Peek · {nameOf(r, shown.worker)}</Text>
              <Text>{shown.text}</Text>
            </Box>
          )}
        </Box>

        <Box flexDirection="column">
          <Text color={COLOR.faint} weight="semibold">
            CREW
          </Text>
          {r.workers.map((w, i) => {
            const state = workerState(r, w, v.at)
            return (
              <Box flexDirection="row" justifyContent="space-between">
                <Text>
                  <Text color={slotColor(i)}>
                    {i + 1} {w.name}
                  </Text>
                  <Text color={COLOR.muted}> {currentTask(w)?.id ?? '—'}</Text>
                </Text>
                <Text color={state.color}>{state.text}</Text>
              </Box>
            )
          })}
        </Box>

        <Box flexDirection="column">
          <Text color={COLOR.faint} weight="semibold">
            GATE
          </Text>
          {gate === null ? (
            <Text color={COLOR.muted}>No gate run yet.</Text>
          ) : gate.green ? (
            <Text>
              <Text color={COLOR.done}>✓</Text> green{age}
              <Text color={COLOR.muted}> · {gate.steps.map(s => s.name).join(' · ')}</Text>
            </Text>
          ) : (
            <Text color={COLOR.error}>
              ✕ red{age} · {failedSteps(r)} failed
            </Text>
          )}
          {r.frozen !== null && <Text color={COLOR.error}>Merges frozen: {r.frozen.reason}</Text>}
          {v.budgetPct !== null && <Text color={COLOR.muted}>Today {v.budgetPct}% of the usage budget</Text>}
        </Box>
      </Box>
    )
  })
}
