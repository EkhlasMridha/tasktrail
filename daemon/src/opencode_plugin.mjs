// TaskTrail's opencode plugin (PLAN.md, section 19). TaskTrail writes it to its daemon
// folder and loads it into the opencode sessions it starts (OPENCODE_CONFIG_CONTENT).
// It turns opencode's hooks and events into the Claude-shaped events `tasktrail hook`
// forwards to the daemon, so a card follows its opencode agent as it follows Claude.
// Outside a TaskTrail session it does nothing.
import { spawn } from "node:child_process"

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
    await hook("tool", "execute.before", (e) => {
      if (mine(e.sessionID)) send({ hook_event_name: "PreToolUse", tool_name: e.tool, tool_input: toolInput(e.input) })
    })
    await hook("tool", "execute.after", (e) => {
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
          if (ENDED.has(ev.type)) send({ hook_event_name: "Stop" })
          else if (ASKS.has(ev.type)) send({ hook_event_name: "Notification", message: ev.type === "form.created" ? "has a question for you" : "needs your permission" })
        }
      } catch {}
    })()
    return () => stop.abort()
  },
}
