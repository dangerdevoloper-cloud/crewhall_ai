// What the band, the toasts and the pane say, from one report. Pure: no `$`.

import type { CrewReport, CrewSeen, CrewTask, CrewWaitItem, CrewWorker } from './types'

/** Conclave obsidian, the values in web/app.css. */
export const COLOR = {
  gold: '#c9a96e',
  ink: '#f2ece2',
  muted: '#a69d90',
  faint: '#8a8175',
  hair: '#4a443d',
  working: '#d4b06a',
  waiting: '#e8a066',
  done: '#8fb59a',
  error: '#e57f72',
  idle: '#857c71',
} as const

/** A worker's identity colour by its slot, as the console's --a1..--a8. */
const SLOTS = ['#d8bf8a', '#9cc0a6', '#dc9e90', '#8db7bf', '#e0b25c', '#bda6c8', '#d6d0c4', '#cc8f63']
export const slotColor = (index: number) => SLOTS[index % SLOTS.length] ?? COLOR.ink

export type Run = { text: string; color: string }

/** "ask" is ask me; "founder" (and "auto", its name before R18a) is founder. */
export const modeLabel = (mode: string) => (mode === 'ask' ? 'ask me' : 'founder')

export function duration(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000))
  if (s < 60) return `${s}s`
  if (s < 3600) return `${Math.floor(s / 60)}m`
  if (s < 86400) return `${Math.floor(s / 3600)}h`
  return `${Math.floor(s / 86400)}d`
}

const since = (at: string | null, now: number) => {
  const t = at === null ? NaN : Date.parse(at)
  return Number.isNaN(t) ? null : duration(now - t)
}

/** The task a worker is on: an open one first, then one waiting for review. */
export function currentTask(w: CrewWorker): CrewTask | undefined {
  for (const state of ['running', 'sent_back', 'handed_over', 'accepted']) {
    const t = w.tasks.find(x => x.state === state)
    if (t) return t
  }
  return undefined
}

const ownerWaitsOn = (r: CrewReport, w: CrewWorker) => r.waiting.some(i => i.kind === 'waiting' && i.from === w.id)

/** A worker's state as the band and the pane show it. */
export function workerState(r: CrewReport, w: CrewWorker, now: number): Run {
  if (w.state === 'busy') {
    const d = since(w.since, now)
    return { text: d === null ? '● working' : `● working ${d}`, color: COLOR.working }
  }
  if (w.state === 'waiting') return { text: '◐ waiting', color: ownerWaitsOn(r, w) ? COLOR.waiting : COLOR.idle }
  if (currentTask(w)?.state === 'handed_over') return { text: '● handed over', color: COLOR.done }
  // A worker that was never launched has no state yet.
  return { text: w.state === 'unknown' ? '○ not started' : `○ ${w.state}`, color: COLOR.idle }
}

export const failedSteps = (r: CrewReport) => {
  const g = r.last_gate
  if (g === null || g.green) return ''
  return (
    g.steps
      .filter(s => !s.passed)
      .map(s => s.name)
      .join(', ') ||
    g.error ||
    'failed'
  )
}

/** ` 12m ago` for the last gate, or nothing. */
export const gateAge = (r: CrewReport, now: number) => {
  const age = r.last_gate === null ? null : since(r.last_gate.finished, now)
  return age === null ? '' : ` ${age} ago`
}

const SEP: Run ={ text: ' │ ', color: COLOR.hair }
const width = (runs: Run[]) => runs.reduce((n, r) => n + [...r.text].length, 0)

/**
 * The band's one row: the mark and mode, the workers that fit `columns` with `+N more` after them, what needs the
 * owner, the gate and today's budget.
 */
export function bandRuns(r: CrewReport, budgetPct: number | null, now: number, columns: number): Run[] {
  const head: Run[] = [
    { text: '◆ Crewhall ', color: COLOR.gold },
    { text: modeLabel(r.settings.mode), color: r.settings.mode === 'ask' ? COLOR.muted : COLOR.gold },
  ]
  const workers: Run[][] = r.workers.map((w, i) => [
    { text: `${i + 1} ${w.name} `, color: slotColor(i) },
    { text: `${currentTask(w)?.id ?? '—'} `, color: COLOR.muted },
    workerState(r, w, now),
  ])

  const tail: Run[][] = []
  const n = r.waiting.length
  const first = r.waiting[0]
  if (n === 0 || first === undefined) tail.push([{ text: 'nothing needs you', color: COLOR.muted }])
  else if (r.settings.mode === 'ask') tail.push([{ text: `! ${n} need you`, color: COLOR.waiting }])
  else tail.push([{ text: n === 1 ? `! 1 only you: ${first.text}` : `! ${n} only you`, color: COLOR.waiting }])

  const g = r.last_gate
  if (g !== null) {
    const when = gateAge(r, now)
    tail.push(
      g.green
        ? [
            { text: 'gate ', color: COLOR.muted },
            { text: '✓', color: COLOR.done },
            { text: when, color: COLOR.muted },
          ]
        : [{ text: `✕ gate red: ${failedSteps(r)}${when}`, color: COLOR.error }],
    )
  }
  if (r.frozen !== null) tail.push([{ text: 'merges frozen', color: COLOR.error }])
  if (budgetPct !== null) tail.push([{ text: `today ${budgetPct}% of budget`, color: COLOR.muted }])

  const join = (groups: Run[][]) => groups.flatMap((runs, i) => (i === 0 ? runs : [SEP, ...runs]))
  for (let k = workers.length; ; k--) {
    const more: Run[][] = k < workers.length ? [[{ text: `+${workers.length - k} more`, color: COLOR.muted }]] : []
    const row = join([head, ...workers.slice(0, k), ...more, ...tail])
    if (k === 0 || width(row) <= columns) return row
  }
}

export const nameOf = (r: CrewReport, id: string) => r.workers.find(w => w.id === id)?.name ?? id

/** One thing that may be toasted, by a key that stays the same while it is the same event. */
type Event = { key: string; text: string }

function eventOf(r: CrewReport, item: CrewWaitItem): Event | undefined {
  const name = nameOf(r, item.from)
  if (item.kind === 'waiting') {
    const w = r.workers.find(x => x.id === item.from)
    const task = (w && currentTask(w)?.id) ?? '—'
    const what = item.text.startsWith(`${name} is `) ? item.text.slice(name.length + 4) : item.text
    return { key: `waiting:${item.from}:${w?.since ?? ''}`, text: `${name} needs you · ${task} · ${what}` }
  }
  const key = `msg:${item.message ?? `${item.kind}:${item.from}:${item.task ?? ''}:${item.text}`}`
  if (item.kind === 'handover') return { key, text: `${name} handed over ${item.task ?? ''} · ${item.text}` }
  if (item.kind === 'owner_only') return { key, text: `Only you · ${name} · ${item.text}` }
  return undefined
}

/**
 * The toasts this report brings, against what was seen before: a worker that starts waiting, a hand-over, an
 * owner-only item, the gate turning red, the mode changing. The first report only fills what was seen.
 */
export function changes(r: CrewReport, seen: CrewSeen): { toasts: string[]; seen: CrewSeen } {
  const events = r.waiting.map(i => eventOf(r, i)).filter((e): e is Event => e !== undefined)
  const g = r.last_gate
  if (g !== null && !g.green) events.push({ key: `gate:${g.id}`, text: `Gate red · ${failedSteps(r)} failed` })

  const fresh = events.filter(e => !seen.keys.includes(e.key))
  const mode = modeLabel(r.settings.mode)
  const isFirst = seen.mode === null
  const toasts = isFirst ? [] : fresh.map(e => e.text)
  if (!isFirst && seen.mode !== mode) toasts.push(`Crewhall mode: ${mode}`)
  return { toasts, seen: { keys: [...seen.keys, ...fresh.map(e => e.key)].slice(-500), mode } }
}

/** `crewhall budget`'s line for the crew, as a share: `crew budget: 41000 of 100000 (41%)`. */
export function budgetShare(text: string): number | null {
  const m = /^crew budget: \d+ of \d+ \((\d+)%\)$/m.exec(text)
  return m?.[1] === undefined ? null : Number(m[1])
}
