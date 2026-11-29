import { expect, mock, test } from 'claude-code/testing'
import type { Engine, MockClock } from 'claude-code/testing'
import type { On } from 'claude-code'

import type { CrewReport, CrewWorker } from './types'

const NOW = Date.parse('2026-11-29T10:00:00Z')
const ago = (minutes: number) => new Date(NOW - minutes * 60_000).toISOString().replace('.000Z', 'Z')
const CWD = '/home/owner/app/src'
const ROOT = '/home/owner/app'

const BAND = {
  plugin: 'crewhall',
  component: 'AbovePrompt',
  props: {
    hasSurvey: false,
    isCollapsed: false,
    isWorking: false,
    maxRows: 10,
    bodyColumns: 200,
    scroll: { offset: 0, bodyRows: 10 },
    view: {},
  },
} as const

const PANE = {
  plugin: 'crewhall',
  component: 'Pane',
  requestId: 'crewhall',
  props: {
    title: 'Crewhall',
    isFocused: false,
    bodyColumns: 48,
    placement: 'dock',
    scroll: { offset: 0, bodyRows: 40 },
    view: {},
  },
} as const

function worker(name: string, state: string, since: string | null, tasks: [string, string][]): CrewWorker {
  const id = name.toLowerCase()
  return {
    id,
    name,
    state,
    since,
    tasks: tasks.map(([tid, tstate]) => ({ id: tid, title: `task ${tid}`, worker: id, state: tstate, sha: null })),
  }
}

const green = (minutes: number) => ({
  id: `g-${minutes}`,
  finished: ago(minutes),
  green: true,
  steps: [
    { name: 'build', passed: true },
    { name: 'test', passed: true },
  ],
})

// The States artboard, one report per state.
const ALL_WORKING: CrewReport = {
  settings: { mode: 'ask', daily_token_budget: null },
  workers: [worker('Ava', 'busy', ago(6), [['R3', 'running']]), worker('Ben', 'busy', ago(4), [['R4', 'running']])],
  waiting: [],
  last_gate: green(60),
  frozen: null,
}

const NEEDS_YOU: CrewReport = {
  settings: { mode: 'ask', daily_token_budget: 100_000 },
  workers: [worker('Ava', 'idle', ago(3), [['R3', 'handed_over']]), worker('Ben', 'waiting', ago(1), [['R4', 'running']])],
  waiting: [
    { kind: 'waiting', from: 'ben', task: null, text: 'Ben is waiting for a permission or an answer', message: null },
    { kind: 'handover', from: 'ava', task: 'R3', text: 'R3 verified at 4f2a91c', message: 'm1' },
  ],
  last_gate: green(12),
  frozen: null,
}

const GATE_RED: CrewReport = {
  settings: { mode: 'ask', daily_token_budget: null },
  workers: [worker('Ava', 'busy', ago(2), [['R5', 'running']])],
  waiting: [],
  last_gate: {
    id: 'g-red',
    finished: ago(5),
    green: false,
    steps: [
      { name: 'build', passed: true },
      { name: 'test', passed: false },
    ],
  },
  frozen: { since: ago(5), reason: 'main is red', sha: 'abc1234' },
}

const FOUNDER: CrewReport = {
  settings: { mode: 'founder', daily_token_budget: null },
  workers: [worker('Ava', 'busy', ago(1), [['R6', 'running']])],
  waiting: [{ kind: 'owner_only', from: 'ava', task: 'R6', text: 'restart the server', message: 'm9' }],
  last_gate: null,
  frozen: null,
}

type World = {
  report: CrewReport | null
  hasCrew: boolean
  budget: string
  runs: { argv: string[]; cwd: string | undefined }[]
  toasts: string[]
  open: Set<string>
  peek: string
  clock: MockClock
}

const ran = (exitCode: number, stdout: string) => ({
  value: { exitCode, stdout, stderr: '', isStdoutTruncated: false, isStderrTruncated: false },
})

/** Stands for the engine beneath the plugin: the files, the binary, toasts and panes. */
function world(on: On, report: CrewReport | null, store: Record<string, unknown> = {}): World {
  const clock = mock.clock(on, { now: NOW })
  const w: World = { report, hasCrew: true, budget: '', runs: [], toasts: [], open: new Set(), peek: '', clock }
  // The plugin's store, kept in `store` so a test can read what was written.
  on('store.get', (_, e) => ({ value: store[e.key] }))
  on('store.set', (_, e) => {
    store[e.key] = e.value
    return { value: undefined }
  })
  on('fs.exists', (_, e) => ({ value: (w.hasCrew && e.path === `${ROOT}/crew`) || e.path === `${ROOT}/.git` }))
  on('process.run', (_, e) => {
    const argv = [...e.argv]
    w.runs.push({ argv, cwd: e.init?.cwd })
    const sub = argv.slice(1).join(' ')
    if (sub === 'status --json') return w.report === null ? ran(1, '') : ran(0, JSON.stringify(w.report))
    return ran(0, sub === 'budget' ? w.budget : sub.startsWith('peek') ? w.peek : '')
  })
  on('ui.toast', (_, e) => {
    w.toasts.push(e.text)
    return { value: undefined }
  })
  on('command.register', (_, e) => ({ value: { command: e.name } }))
  on('ui.open', (_, e) => {
    w.open.add(e.id)
    return { value: { isPlaced: true } }
  })
  on('ui.close', (_, e) => {
    w.open.delete(e.id)
    return { value: undefined }
  })
  on('ui.panes', () => ({
    value: [...w.open].map(id => ({ id, title: 'Crewhall', isShown: true, isFocused: false, isPlaced: true })),
  }))
  on('session.start', (_, e) => ({ cwd: e.cwd }))
  return w
}

const PANEL = {
  command: 'crewhall-panel',
  args: '',
  origin: { kind: 'composer' },
  presentation: { isFullscreen: true, columns: 160 },
} as const
const SURFACES = ['terminal', 'desktop', 'vscode', 'mobile'] as const
type Surface = (typeof SURFACES)[number]

const start = async ($: Engine, w: World) => {
  await $.session.start({ cwd: CWD, surface: 'terminal', isInteractive: true })
  await w.clock.settle()
}

/** One poll period on. */
const tick = (w: World) => w.clock.advance(3000)

/** Everything a drawing shows, its strings joined in order. */
function shown(node: unknown): string {
  if (typeof node === 'string') return node
  if (Array.isArray(node)) return node.map(shown).join('')
  if (node === null || typeof node !== 'object') return ''
  const el = node as { children?: unknown; props?: { children?: unknown; label?: unknown } }
  const own = shown(el.children ?? el.props?.children)
  return own === '' && typeof el.props?.label === 'string' ? el.props.label : own
}

async function band($: Engine, surface: Surface, columns = 200) {
  const ui = await $.ui.mount({ ...BAND, surface, props: { ...BAND.props, bodyColumns: columns } })
  const text = shown(await ui.drawn())
  await ui.unmount()
  return text
}

test('the band in each state of the States artboard, on every surface', async ($, on) => {
  const w = world(on, ALL_WORKING)
  w.budget = 'Token use on 2026-11-29\ncrew budget: 41000 of 100000 (41%)\nworker budget: none\n'
  await start($, w)

  const states: [CrewReport, string][] = [
    [ALL_WORKING, '◆ Crewhall ask me │ 1 Ava R3 ● working 6m │ 2 Ben R4 ● working 4m │ nothing needs you │ gate ✓ 1h ago'],
    [
      NEEDS_YOU,
      '◆ Crewhall ask me │ 1 Ava R3 ● handed over │ 2 Ben R4 ◐ waiting │ ! 2 need you │ gate ✓ 12m ago │ today 41% of budget',
    ],
    [GATE_RED, '◆ Crewhall ask me │ 1 Ava R5 ● working 2m │ nothing needs you │ ✕ gate red: test 5m ago │ merges frozen'],
    [FOUNDER, '◆ Crewhall founder │ 1 Ava R6 ● working 1m │ ! 1 only you: restart the server'],
    // Before R18a the same mode reads "auto".
    [
      { ...FOUNDER, settings: { mode: 'auto', daily_token_budget: null } },
      '◆ Crewhall founder │ 1 Ava R6 ● working 1m │ ! 1 only you: restart the server',
    ],
  ]
  for (const [report, line] of states) {
    w.report = report
    // Each period moves the clock 3 s, under a minute in all: the ages read as written.
    await tick(w)
    for (const surface of SURFACES) {
      expect(await band($, surface)).toBe(line)
    }
  }
  const status = w.runs.filter(r => r.argv[1] === 'status')
  expect(status[0]?.argv).toEqual([expect.stringMatching(/\/bin\/crewhall$/), 'status', '--json'])
  expect(status[0]?.cwd).toBe(ROOT)
  // `crewhall budget` runs only while a budget is set.
  expect(w.runs.filter(r => r.argv[1] === 'budget').length).toBe(1)
})

test('the gate colours: gold mark, waiting only for what needs the owner, error for a red gate', async ($, on) => {
  const w = world(on, NEEDS_YOU)
  await start($, w)
  const ui = await $.ui.mount({ ...BAND, surface: 'terminal' })
  expect((await ui.find({ type: 'Text', text: /◆ Crewhall/ }))?.props.color).toBe('#c9a96e')
  expect((await ui.find({ type: 'Text', text: /need you/ }))?.props.color).toBe('#e8a066')
  await ui.unmount()

  w.report = GATE_RED
  await tick(w)
  const red = await $.ui.mount({ ...BAND, surface: 'terminal' })
  expect((await red.find({ type: 'Text', text: /gate red/ }))?.props.color).toBe('#e57f72')
  expect((await red.find({ type: 'Text', text: /nothing needs you/ }))?.props.color).toBe('#a69d90')
  await red.unmount()
})

test('workers are cut to fit the width, with +N more at the end', async ($, on) => {
  const many: CrewReport = {
    ...ALL_WORKING,
    workers: ['Ava', 'Ben', 'Cole', 'Dee', 'Eli'].map((n, i) => worker(n, 'busy', ago(i + 1), [[`R${i + 1}`, 'running']])),
  }
  const w = world(on, many)
  await start($, w)
  // Two workers and "+3 more" take 111 cells; a third would take 136.
  for (const columns of [111, 135]) {
    const line = await band($, 'terminal', columns)
    expect(line).toBe('◆ Crewhall ask me │ 1 Ava R1 ● working 1m │ 2 Ben R2 ● working 2m │ +3 more │ nothing needs you │ gate ✓ 1h ago')
    expect([...line].length).toBeLessThanOrEqual(columns)
  }
  expect(await band($, 'terminal', 400)).toContain('5 Eli R5 ● working 5m │ nothing needs you')
})

test('no band and no process without a crew', async ($, on) => {
  const w = world(on, ALL_WORKING)
  w.hasCrew = false
  await start($, w)
  await tick(w)
  expect(await band($, 'terminal')).not.toContain('Crewhall')
  expect(w.runs).toEqual([])
  expect(w.toasts).toEqual([])
})

test('a missing or failing binary shows nothing and toasts nothing', async ($, on) => {
  const w = world(on, ALL_WORKING)
  await start($, w)
  expect(await band($, 'terminal')).toContain('◆ Crewhall')

  w.report = null
  await tick(w)
  expect(await band($, 'terminal')).not.toContain('Crewhall')
  expect(w.toasts).toEqual([])
})

test('a toast once per event, and not again on the next poll', async ($, on) => {
  const w = world(on, ALL_WORKING)
  await start($, w)
  // The first poll only learns what is there.
  expect(w.toasts).toEqual([])

  w.report = NEEDS_YOU
  await tick(w)
  expect(w.toasts).toEqual([
    'Ben needs you · R4 · waiting for a permission or an answer',
    'Ava handed over R3 · R3 verified at 4f2a91c',
  ])

  await tick(w)
  await tick(w)
  expect(w.toasts.length).toBe(2)

  w.report = GATE_RED
  await tick(w)
  expect(w.toasts.slice(2)).toEqual(['Gate red · test failed'])

  // A failed poll forgets nothing: the same red gate is not toasted again.
  w.report = null
  await tick(w)
  w.report = GATE_RED
  await tick(w)
  expect(w.toasts.length).toBe(3)

  w.report = FOUNDER
  await tick(w)
  expect(w.toasts.slice(3)).toEqual(['Only you · Ava · restart the server', 'Crewhall mode: founder'])

  w.report = { ...FOUNDER, settings: { mode: 'ask', daily_token_budget: null } }
  await tick(w)
  await tick(w)
  expect(w.toasts.slice(5)).toEqual(['Crewhall mode: ask me'])
})

test("the pane's buttons run the right command, on every surface", async ($, on) => {
  const w = world(on, NEEDS_YOU)
  w.peek = 'line one\nline two'
  await start($, w)

  for (const surface of SURFACES) {
    w.runs = []
    const ui = await $.ui.mount({ ...PANE, surface })
    const text = shown(await ui.drawn())
    expect(text).toContain('NEEDS YOU · 2')
    expect(text).toContain('CREW')
    expect(text).toContain('GATE')

    await ui.press({ key: 'allow-ben' })
    await ui.press({ key: 'deny-ben' })
    await ui.press({ key: 'accept-R3' })
    await ui.press({ key: 'send-back-R3' })
    await ui.press({ key: 'peek-ben' })
    const asked = w.runs.map(r => r.argv.slice(1)).filter(a => a[0] !== 'status' && a[0] !== 'budget')
    expect(asked).toEqual([
      ['allow', 'ben'],
      ['deny', 'ben'],
      ['accept', 'R3'],
      ['send-back', 'R3', '--reason', 'sent back from the panel'],
      ['peek', 'ben', '--lines', '20'],
    ])
    expect(w.runs.every(r => r.cwd === ROOT)).toBe(true)
    expect(shown(await ui.drawn())).toContain('line two')
    await ui.unmount()
  }
})

test('/crewhall-panel toggles the pane and the store remembers it', async ($, on) => {
  const store: Record<string, unknown> = {}
  const w = world(on, ALL_WORKING, store)
  await start($, w)
  expect(w.open.has('crewhall')).toBe(false)

  await $.command.run(PANEL)
  expect(w.open.has('crewhall')).toBe(true)
  expect(store['panel-open']).toBe(true)

  await $.command.run(PANEL)
  expect(w.open.has('crewhall')).toBe(false)
  expect(store['panel-open']).toBe(false)
})

test('a pane left open opens again at the next session', async ($, on) => {
  const w = world(on, ALL_WORKING, { 'panel-open': true })
  await start($, w)
  expect(w.open.has('crewhall')).toBe(true)
})
