// TaskTrail's opencode plugin (PLAN.md, section 19). TaskTrail writes it to its daemon
// folder and loads it into the opencode sessions it starts (OPENCODE_CONFIG_CONTENT).
// It turns opencode's hooks and events into the Claude-shaped events `tasktrail hook`
// forwards to the daemon, so a card follows its opencode agent as it follows Claude.
// For an agent under the user's rules (TASKTRAIL_GUARD), every tool call is checked first
// and a call that breaks a rule is refused with the rule's message (PLAN.md, 23.3).
// What opencode would ask the user (its `ask` rules, `.env` files) is answered by
// `tasktrail hook` too; its own `deny` rules have refused before that.
// Outside a TaskTrail session it does nothing.
import { spawn, spawnSync } from "node:child_process"

const exe = process.env.TASKTRAIL_HOOK_EXE
const own = process.env.TASKTRAIL_AGENT_SESSION

function send(payload) {
  if (!exe || !process.env.TASKTRAIL_SESSION) return
  try {
    const p = spawn(exe, ["hook"], { stdio: ["pipe", "ignore", "ignore"], windowsHide: true })
    p.on("error", () => {})
    p.stdin.on("error", () => {})
    p.stdin.end(JSON.stringify(payload))
  } catch {}
}

// Asks TaskTrail whether a tool call may run; returns the reason when it may not. Fails
// closed: if the check can't run, the call doesn't either.
function check(payload) {
  if (!process.env.TASKTRAIL_GUARD || !process.env.TASKTRAIL_SESSION) return null
  let r
  try {
    r = spawnSync(exe, ["hook"], { input: JSON.stringify(payload), encoding: "utf8", windowsHide: true, timeout: 15000 })
  } catch (e) {
    return "Stopped by TaskTrail: it couldn't check this step against the user's rules. Tell the user."
  }
  if (r.error || r.status !== 0) return "Stopped by TaskTrail: it couldn't check this step against the user's rules. Tell the user."
  for (const line of String(r.stdout || "").split(/\r?\n/)) {
    try {
      const out = JSON.parse(line).hookSpecificOutput
      if (out && out.permissionDecision === "deny") return out.permissionDecisionReason || "Stopped by TaskTrail's rules."
    } catch {}
  }
  return null
}

// The calls that passed the check and haven't ended, by id: what a permission is asked for.
const running = new Map()

// Answers a permission opencode would ask the user for; returns the reason when it is
// refused. Fails closed, as `check` does.
function answer(payload) {
  const failed = "Stopped by TaskTrail: it couldn't check this step against the user's rules. Tell the user."
  try {
    const r = spawnSync(exe, ["hook"], { input: JSON.stringify(payload), encoding: "utf8", windowsHide: true, timeout: 15000 })
    if (r.error || r.status !== 0) return failed
    for (const line of String(r.stdout || "").split(/\r?\n/)) {
      try {
        const d = JSON.parse(line).hookSpecificOutput.decision
        if (d.behavior === "allow") return null
        if (d.behavior === "deny") return d.message || failed
      } catch {}
    }
  } catch {}
  return failed
}

// Only the agent's own session moves the card (not a subagent's).
const mine = (id) => !own || !id || id === own

// Claude's names, so the card shows "Edit: src/main.rs".
function toolInput(input) {
  const i = input && typeof input === "object" ? input : {}
  return { ...i, file_path: i.file_path ?? i.filePath ?? i.path }
}

const ENDED = new Set(["session.execution.succeeded", "session.execution.failed", "session.execution.interrupted"])
const ASKS = new Set(["permission.asked", "form.created"])

export default {
  id: "tasktrail-hooks",
  async setup(ctx) {
    const hook = async (area, name, fn) => {
      try {
        await ctx[area].hook(name, (e) => {
          try {
            fn(e || {})
          } catch {}
        })
      } catch {}
    }
    // Not through `hook`: a refusal has to reach opencode as a thrown error.
    try {
      await ctx.tool.hook("execute.before", (e) => {
        e = e || {}
        const payload = { hook_event_name: "PreToolUse", tool_name: e.tool, tool_input: toolInput(e.input), cwd: process.cwd() }
        if (process.env.TASKTRAIL_GUARD) {
          // Subagents are checked too; only the agent's own calls show on the card.
          const reason = check({ ...payload, tasktrail_forward: mine(e.sessionID) })
          if (reason) throw new Error(reason)
          if (e.id) running.set(e.id, payload)
        } else if (mine(e.sessionID)) {
          send(payload)
        }
      })
    } catch {}
    await hook("permission", "evaluate", (e) => {
      if (e.effect !== "ask" || e.action === "question" || !process.env.TASKTRAIL_ANSWERS || !process.env.TASKTRAIL_SESSION) return
      const call = running.get(e.source?.id) || { tool_name: e.action, tool_input: {}, cwd: process.cwd() }
      const reason = answer({ ...call, hook_event_name: "PermissionRequest", tasktrail_forward: mine(e.sessionID) })
      e.effect = reason ? "deny" : "allow"
      if (reason) e.message = reason
    })
    await hook("tool", "execute.after", (e) => {
      running.delete(e.id)
      if (mine(e.sessionID)) send({ hook_event_name: "PostToolUse", tool_name: e.tool })
    })
    await hook("session", "prompt", (e) => {
      if (mine(e.sessionID)) send({ hook_event_name: "UserPromptSubmit" })
    })
    const stop = new AbortController()
    ;(async () => {
      try {
        for await (const ev of ctx.event.subscribe({ signal: stop.signal })) {
          const data = ev.data || {}
          if (!mine(data.sessionID)) continue
          // A usage or rate limit, as TaskTrail hears it from Claude Code (PLAN-30, 30.17b).
          // The event's shape is to be checked on the user's machine.
          if (ev.type === "session.execution.failed" || ev.type === "session.error") {
            const text = JSON.stringify(data.error || data).slice(0, 2000)
            if (/rate.?limit|usage.?limit|quota|\b429\b/i.test(text)) send({ hook_event_name: "StopFailure", error: "rate_limit", message: text })
          }
          if (ENDED.has(ev.type)) send({ hook_event_name: "Stop" })
          else if (ASKS.has(ev.type)) send({ hook_event_name: "Notification", message: ev.type === "form.created" ? "has a question for you" : "needs your permission" })
        }
      } catch {}
    })()
    return () => stop.abort()
  },
}
