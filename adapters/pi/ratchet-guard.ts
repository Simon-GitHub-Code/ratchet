import { spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

const PLUGIN_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..");
const HOOK = path.join(PLUGIN_ROOT, "hooks", "ratchet-hook.sh");
const TIMEOUT_MS = 10_000;
const STOP_TIMEOUT_MS = 15_000;
const CUSTOM_TYPE = "ratchet-ci-watch";

const TOOLS: Record<string, string> = {
  bash: "Bash",
  shell: "Bash",
  run_command: "Bash",
  run_terminal_command: "Bash",
  edit: "Edit",
  edit_file: "Edit",
  str_replace: "Edit",
  strreplace: "Edit",
  search_replace: "Edit",
  replace_file_content: "Edit",
  multiedit: "MultiEdit",
  multi_edit: "MultiEdit",
  multi_replace_file_content: "MultiEdit",
  write: "Write",
  write_file: "Write",
  write_to_file: "Write",
  patch: "apply_patch",
  apply_patch: "apply_patch",
  notebook_edit: "NotebookEdit",
  notebookedit: "NotebookEdit",
  edit_notebook: "NotebookEdit",
  editnotebook: "NotebookEdit",
  hashline_edit: "hashline_edit",
  manage_task: "manage_task",
};

type Decision = { permissionDecision?: string; permissionDecisionReason?: string };

export function piCommands(text: string): string {
  return text.replace(/(^|[\s(`'"])\/(?:ratchet|mattpocock-skills|pstack|impeccable):([a-z0-9][a-z0-9-]*)/g, "$1/skill:$2");
}

function run(event: string, payload: object, timeoutMs = TIMEOUT_MS): { ok: boolean; stdout: string; stderr: string } {
  const ratchetBin = process.env.RATCHET_BIN;
  const env = {
    ...process.env,
    RATCHET_PLUGIN_ROOT: process.env.RATCHET_PLUGIN_ROOT || PLUGIN_ROOT,
  };
  const options = { input: JSON.stringify(payload), encoding: "utf8" as const, timeout: timeoutMs, env };
  const result = ratchetBin
    ? spawnSync(ratchetBin, ["hook", event, "--format", "pi"], options)
    : spawnSync(HOOK, [event, "--format", "pi"], options);
  const errCode = (result.error as { code?: string } | undefined)?.code;
  if (errCode === "ETIMEDOUT" || result.signal === "SIGTERM") {
    return { ok: false, stdout: "", stderr: `timed out after ${timeoutMs}ms` };
  }
  return { ok: result.status === 0, stdout: result.stdout ?? "", stderr: result.stderr ?? "" };
}

function mapEditChunk(item: unknown): Record<string, unknown> | null {
  if (!item || typeof item !== "object" || Array.isArray(item)) return null;
  const chunk = item as Record<string, unknown>;
  const out: Record<string, unknown> = {};
  const fp = chunk.path ?? chunk.filePath ?? chunk.file_path ?? chunk.TargetFile ?? chunk.Path;
  if (fp !== undefined) out.file_path = fp;
  const oldStr = chunk.old_string ?? chunk.oldString ?? chunk.oldText ?? chunk.TargetContent ?? chunk.Target;
  if (oldStr !== undefined) out.old_string = oldStr;
  const newStr = chunk.new_string ?? chunk.newString ?? chunk.newText ?? chunk.ReplacementContent ?? chunk.Replacement;
  if (newStr !== undefined) out.new_string = newStr;
  const repAll = chunk.replace_all ?? chunk.replaceAll ?? chunk.AllowMultiple;
  if (repAll !== undefined) out.replace_all = repAll;
  for (const key of [
    "content",
    "replacement",
    "lines",
    "op",
    "operation",
    "mode",
    "start_line",
    "startLine",
    "end_line",
    "endLine",
    "line",
    "pos",
    "end",
    "anchor",
  ]) {
    if (chunk[key] !== undefined) out[key] = chunk[key];
  }
  return out;
}

function editInput(args: Record<string, unknown>): Record<string, unknown> {
  const mapped: Record<string, unknown> = {};
  const filePath = args.path ?? args.filePath ?? args.file_path ?? args.TargetFile ?? args.Path;
  if (filePath !== undefined) mapped.file_path = filePath;
  const notebookPath = args.notebook_path ?? args.notebookPath ?? args.TargetNotebook ?? args.NotebookPath;
  if (notebookPath !== undefined) mapped.notebook_path = notebookPath;
  if (args.content !== undefined || args.Content !== undefined || args.CodeContent !== undefined) {
    mapped.content = args.content ?? args.Content ?? args.CodeContent;
  }
  if (args.append !== undefined || args.Append !== undefined) {
    mapped.append = args.append ?? args.Append;
  }
  const oldString = args.old_string ?? args.oldString ?? args.oldText ?? args.TargetContent ?? args.Target;
  if (oldString !== undefined) mapped.old_string = oldString;
  const newString = args.new_string ?? args.newString ?? args.newText ?? args.ReplacementContent ?? args.Replacement;
  if (newString !== undefined) mapped.new_string = newString;
  const replaceAll = args.replace_all ?? args.replaceAll ?? args.AllowMultiple;
  if (replaceAll !== undefined) mapped.replace_all = replaceAll;
  const rawEdits = args.edits ?? args.Edits ?? args.ReplacementChunks ?? args.operations ?? args.changes;
  if (Array.isArray(rawEdits)) {
    mapped.edits = rawEdits.map(mapEditChunk).filter((item): item is Record<string, unknown> => item !== null);
  }
  for (const key of [
    "replacement",
    "lines",
    "op",
    "operation",
    "mode",
    "start_line",
    "startLine",
    "end_line",
    "endLine",
    "line",
    "pos",
    "end",
    "anchor",
  ]) {
    if (args[key] !== undefined) mapped[key] = args[key];
  }
  return mapped;
}

function buildToolCall(
  toolName: string,
  input: Record<string, unknown>,
): { tool: string; toolInput: Record<string, unknown> | string } | null {
  const lower = (toolName ?? "").toLowerCase();
  const known = TOOLS[lower];
  if (known === "Bash") {
    return { tool: "Bash", toolInput: { command: input.command ?? input.CommandLine ?? input.cmd } };
  }
  if (known === "manage_task") {
    return {
      tool: "manage_task",
      toolInput: { action: input.action ?? input.Action, input: input.input ?? input.Input },
    };
  }
  if (known === "apply_patch") {
    const text = input.patch ?? input.patchText ?? input.diff ?? input.input ?? input.content;
    return { tool: "apply_patch", toolInput: typeof text === "string" ? { patch: text } : input };
  }
  if (known) {
    const mapped = editInput(input);
    const upgraded = known === "Edit" && Array.isArray(mapped.edits) ? "MultiEdit" : known;
    return { tool: upgraded, toolInput: mapped };
  }
  return null;
}

function sessionIdOf(ctx: any): string {
  return ctx?.sessionManager?.getSessionId?.() ?? "";
}

function decide(toolName: string, input: Record<string, unknown>, cwd: string, sessionId: string): Decision | null {
  const built = buildToolCall(toolName, input);
  if (!built) return null;
  const payload = {
    hook_event_name: "PreToolUse",
    session_id: sessionId,
    tool_name: built.tool,
    tool_input: built.toolInput,
    cwd,
  };
  const result = run("pre-tool", payload);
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

function evaluateStop(ctx: any): string {
  const cwd = ctx?.cwd ?? process.cwd();
  const result = run("stop", { hook_event_name: "Stop", session_id: sessionIdOf(ctx), cwd }, STOP_TIMEOUT_MS);
  const stdout = result.stdout.trim();
  if (!result.ok || !stdout) return "";
  try {
    const parsed = JSON.parse(stdout);
    return parsed?.decision === "block" && typeof parsed.reason === "string" ? parsed.reason : "";
  } catch {
    return "";
  }
}

export default function (pi: any) {
  let settleHandled = false;

  pi.on("tool_call", async (event: any, ctx: any) => {
    const decision = decide(event.toolName, event.input ?? {}, ctx?.cwd ?? process.cwd(), sessionIdOf(ctx));
    if (!decision) return;
    const reason = decision.permissionDecisionReason ?? "Ratchet guard refused this call";
    if (decision.permissionDecision === "deny") return { block: true, reason };
    if (decision.permissionDecision === "ask") {
      if (ctx?.hasUI && ctx.ui?.confirm) {
        const ok = await ctx.ui.confirm("Ratchet guard", reason);
        return ok ? undefined : { block: true, reason: `The owner declined: ${reason}` };
      }
      return { block: true, reason: `${reason} No one can approve this in a session without a UI.` };
    }
    return;
  });

  pi.on("tool_result", async (event: any, ctx: any) => {
    if (event?.isError) return;
    const built = buildToolCall(event?.toolName ?? "", event?.input ?? {});
    if (!built || (built.tool !== "Bash" && built.tool !== "manage_task")) return;
    const exitCode = event?.details?.exitCode ?? event?.exitCode ?? 0;
    run("post-tool", {
      hook_event_name: "PostToolUse",
      session_id: sessionIdOf(ctx),
      tool_name: built.tool,
      tool_input: built.toolInput,
      tool_response: { is_error: Boolean(event?.isError), exitCode },
      cwd: ctx?.cwd ?? process.cwd(),
    });
  });

  pi.on("before_agent_start", async (event: any, ctx: any) => {
    settleHandled = false;
    const result = run("session-start", {
      hook_event_name: "SessionStart",
      session_id: sessionIdOf(ctx),
      cwd: ctx?.cwd ?? process.cwd(),
    });
    const context = piCommands(result.stdout.trim());
    if (!result.ok || !context) return;
    const current = typeof event?.systemPrompt === "string" ? event.systemPrompt : "";
    return { systemPrompt: `${current}\n\n${context}` };
  });

  pi.on("agent_before_settle", async (event: any, ctx: any) => {
    if (event?.outcome && event.outcome !== "completed") return;
    const entries = Array.isArray(event?.entries) ? event.entries : [];
    if (entries.some((entry: any) => entry?.customType === CUSTOM_TYPE)) return;
    const reason = evaluateStop(ctx);
    if (!reason) return;
    settleHandled = true;
    return {
      entries: [...entries, { type: "custom_message", customType: CUSTOM_TYPE, content: reason, display: true }],
      continue: true,
    };
  });

  pi.on("agent_end", async (_event: any, ctx: any) => {
    if (settleHandled) {
      settleHandled = false;
      return;
    }
    const reason = evaluateStop(ctx);
    if (!reason) return;
    if (typeof pi?.sendMessage === "function") {
      pi.sendMessage({ customType: CUSTOM_TYPE, content: reason, display: true }, { triggerTurn: true });
    } else if (typeof pi?.sendUserMessage === "function") {
      pi.sendUserMessage(reason);
    }
    return { block: true, reason };
  });
}
