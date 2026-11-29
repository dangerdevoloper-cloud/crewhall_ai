// The part of `crewhall status --json` (the console's /api/report, `Report` in src/report.rs) the UI reads.

export type CrewTask = {
  id: string
  title: string
  worker: string
  /** running, handed_over, sent_back, accepted or merged. */
  state: string
  sha: string | null
}

export type CrewWorker = {
  id: string
  name: string
  /** busy, idle, waiting, limit, stopped or unknown. */
  state: string
  since: string | null
  tasks: CrewTask[]
}

export type CrewWaitItem = {
  /** owner_only, handover, question, proposal, alert or waiting. */
  kind: string
  from: string
  task: string | null
  text: string
  message: string | null
}

export type CrewGate = {
  id: string
  finished: string
  green: boolean
  steps: { name: string; passed: boolean }[]
  error?: string | null
}

export type CrewReport = {
  /** mode is "ask", or "founder" ("auto" before R18a). */
  settings: { mode: string; daily_token_budget: number | null }
  workers: CrewWorker[]
  waiting: CrewWaitItem[]
  last_gate: CrewGate | null
  frozen: { since: string; reason: string; sha: string } | null
}

/** What the last poll saw: the report, today's share of the budget, when, and the folder that holds `crew/`. */
export type CrewView = { report: CrewReport; budgetPct: number | null; at: number; root: string }

/** What has been toasted already: event keys, and the mode last seen (null before the first poll). */
export type CrewSeen = { keys: string[]; mode: string | null }

/** The last `crewhall peek` the pane showed. */
export type CrewPeek = { worker: string; text: string }

declare module 'claude-code' {
  interface PluginState {
    crewhall: {
      view: Shaped<CrewView | null>
      seen: Shaped<CrewSeen>
      peek: Shaped<CrewPeek | null>
    }
  }
}
