import { spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

const PLUGIN_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");
const GUARD = path.join(PLUGIN_ROOT, "hooks", "guard.py");
const SESSION = path.join(PLUGIN_ROOT, "hooks", "session.py");
const TIMEOUT_MS = 10_000;
const TOOLS: Record<string, string> = { bash: "Bash", edit: "Edit", write: "Write" };

type Decision = { permissionDecision?: string; permissionDecisionReason?: string };

export function piCommands(text: string): string {
  return text.replace(/(^|[\s(`'"])\/(?:ratchet|mattpocock-skills|pstack|impeccable):([a-z0-9][a-z0-9-]*)/g, "$1/skill:$2");
}

function run(script: string, event: string, payload: object): { ok: boolean; stdout: string; stderr: string } {
  const ratchetBin = process.env.RATCHET_BIN;
  const options = { input: JSON.stringify(payload), encoding: "utf8" as const, timeout: TIMEOUT_MS };
  const result = ratchetBin
    ? spawnSync(ratchetBin, ["hook", event, "--format", "pi"], options)
    : spawnSync("python3", ["-E", "-s", script], options);
  const errCode = (result.error as { code?: string } | undefined)?.code;
  if (errCode === "ETIMEDOUT" || result.signal === "SIGTERM") {
    return { ok: false, stdout: "", stderr: `timed out after ${TIMEOUT_MS}ms` };
  }
  return { ok: result.status === 0, stdout: result.stdout ?? "", stderr: result.stderr ?? "" };
}

function editInput(args: Record<string, unknown>): Record<string, unknown> {
  const mapped: Record<string, unknown> = { file_path: args.path ?? args.filePath ?? args.file_path };
  if (args.content !== undefined) mapped.content = args.content;
  const oldString = args.old_string ?? args.oldString ?? args.oldText;
  if (oldString !== undefined) mapped.old_string = oldString;
  const newString = args.new_string ?? args.newString ?? args.newText;
  if (newString !== undefined) mapped.new_string = newString;
  const replaceAll = args.replace_all ?? args.replaceAll;
  if (replaceAll !== undefined) mapped.replace_all = replaceAll;
  return mapped;
}

function decide(toolName: string, input: Record<string, unknown>, cwd: string): Decision | null {
  const tool = TOOLS[toolName];
  if (!tool) return null;
  const toolInput = tool === "Bash" ? { command: input.command } : editInput(input);
  const payload = { hook_event_name: "PreToolUse", tool_name: tool, tool_input: toolInput, cwd };
  const result = run(GUARD, "pre-tool", payload);
  if (!result.ok && !result.stdout.trim()) {
    return { permissionDecision: "deny", permissionDecisionReason: `Ratchet guard could not run: ${result.stderr.trim()}` };
  }
  if (!result.stdout.trim()) return null;
  try {
    return (JSON.parse(result.stdout).hookSpecificOutput as Decision) ?? null;
  } catch {
    return { permissionDecision: "deny", permissionDecisionReason: "Ratchet guard returned an unreadable reply" };
  }
}

export default function (pi: any) {
  pi.on("tool_call", async (event: any, ctx: any) => {
    const decision = decide(event.toolName, event.input ?? {}, ctx.cwd ?? process.cwd());
    if (!decision) return;
    const reason = decision.permissionDecisionReason ?? "Ratchet guard refused this call";
    if (decision.permissionDecision === "deny") return { block: true, reason };
    if (decision.permissionDecision === "ask") {
      if (ctx.hasUI && ctx.ui?.confirm) {
        const ok = await ctx.ui.confirm("Ratchet guard", reason);
        return ok ? undefined : { block: true, reason: `The owner declined: ${reason}` };
      }
      return { block: true, reason: `${reason} No one can approve this in a session without a UI.` };
    }
    return;
  });

  pi.on("before_agent_start", async (event: any, ctx: any) => {
    const result = run(SESSION, "session-start", { hook_event_name: "SessionStart", cwd: ctx.cwd ?? process.cwd() });
    const context = piCommands(result.stdout.trim());
    if (!result.ok || !context) return;
    const current = typeof event.systemPrompt === "string" ? event.systemPrompt : "";
    return { systemPrompt: `${current}\n\n${context}` };
  });
}
