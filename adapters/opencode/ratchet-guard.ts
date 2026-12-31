import { spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

const PLUGIN_ROOT = "__RATCHET_PLUGIN_ROOT__";
const RESOLVED_PLUGIN_ROOT = PLUGIN_ROOT.startsWith("__RATCHET_PLUGIN_ROOT")
  ? path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..", "..")
  : PLUGIN_ROOT;
const HOOK = `${RESOLVED_PLUGIN_ROOT}/hooks/ratchet-hook.sh`;
const TIMEOUT_MS = 10_000;
const STOP_TIMEOUT_MS = 15_000;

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

const READ_ONLY_TOOLS = new Set([
  "read",
  "read_file",
  "view",
  "glob",
  "grep",
  "ls",
  "list",
  "list_dir",
  "find",
  "webfetch",
  "web_fetch",
  "websearch",
  "web_search",
  "codesearch",
  "lsp",
  "todoread",
  "todowrite",
  "question",
  "ask_question",
  "skill",
  "subagent",
  "task",
  "fetch",
  "cancel",
  "opencode_models",
]);

type Decision = { permissionDecision?: string; permissionDecisionReason?: string };

function mapEditChunk(item: unknown): Record<string, unknown> | null {
  if (!item || typeof item !== "object" || Array.isArray(item)) return null;
  const chunk = item as Record<string, unknown>;
  const out: Record<string, unknown> = {};
  const fp = chunk.filePath ?? chunk.path ?? chunk.file_path ?? chunk.TargetFile ?? chunk.Path;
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
  const filePath = args.filePath ?? args.path ?? args.file_path ?? args.TargetFile ?? args.Path;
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

function patchInput(args: unknown): Record<string, unknown> | string {
  if (typeof args === "string") return args;
  if (!args || typeof args !== "object") return {};
  const obj = args as Record<string, unknown>;
  const text = obj.patch ?? obj.patchText ?? obj.diff ?? obj.input ?? obj.content;
  if (typeof text === "string") return { patch: text };
  return obj;
}

function resolveTool(
  rawTool: string,
  args: Record<string, unknown>,
): { tool: string; toolInput: Record<string, unknown> | string } | null {
  const lower = (rawTool ?? "").toLowerCase();
  if (!lower || READ_ONLY_TOOLS.has(lower)) return null;
  const known = TOOLS[lower];
  if (known === "Bash") {
    return { tool: "Bash", toolInput: { command: args.command ?? args.CommandLine ?? args.cmd } };
  }
  if (known === "manage_task") {
    return {
      tool: "manage_task",
      toolInput: {
        action: args.action ?? args.Action,
        input: args.input ?? args.Input,
      },
    };
  }
  if (known === "apply_patch") {
    return { tool: "apply_patch", toolInput: patchInput(args) };
  }
  if (known) {
    const mapped = editInput(args);
    const upgraded = known === "Edit" && Array.isArray(mapped.edits) ? "MultiEdit" : known;
    return { tool: upgraded, toolInput: mapped };
  }
  if (typeof (args.command ?? args.CommandLine ?? args.cmd) === "string" || /(?:bash|shell|exec|terminal|cmd)/i.test(lower)) {
    return { tool: "Bash", toolInput: { command: args.command ?? args.CommandLine ?? args.cmd } };
  }
  if (typeof (args.patch ?? args.patchText ?? args.diff) === "string" || /patch/i.test(lower)) {
    return { tool: "apply_patch", toolInput: patchInput(args) };
  }
  if (/(?:delete|remove|unlink)/i.test(lower)) {
    const target = args.filePath ?? args.path ?? args.file_path ?? args.TargetFile ?? args.Path;
    if (typeof target === "string" && target.length > 0) {
      return { tool: "apply_patch", toolInput: { patch: `*** Begin Patch\n*** Delete File: ${target}\n*** End Patch\n` } };
    }
    throw new Error(`Ratchet guard refused unknown destructive tool '${rawTool}' without a target path`);
  }
  if (Array.isArray(args.edits ?? args.Edits ?? args.ReplacementChunks)) {
    return { tool: "MultiEdit", toolInput: editInput(args) };
  }
  if (/notebook/i.test(lower) || (args.notebook_path ?? args.notebookPath ?? args.TargetNotebook ?? args.NotebookPath) !== undefined) {
    return { tool: "NotebookEdit", toolInput: editInput(args) };
  }
  const hasPath = (args.filePath ?? args.path ?? args.file_path ?? args.TargetFile ?? args.Path) !== undefined;
  const hasWriteBody =
    (args.content ?? args.Content ?? args.CodeContent) !== undefined ||
    (args.new_string ?? args.newString ?? args.newText ?? args.Replacement) !== undefined;
  if (hasPath && hasWriteBody) {
    const isEdit = (args.old_string ?? args.oldString ?? args.oldText ?? args.Target) !== undefined;
    return { tool: isEdit ? "Edit" : "Write", toolInput: editInput(args) };
  }
  if (/(?:write|edit|replace|create|move|rename|append)/i.test(lower)) {
    throw new Error(`Ratchet guard refused unmapped mutating tool '${rawTool}'`);
  }
  return null;
}

function runHook(event: string, payload: object, timeoutMs = TIMEOUT_MS) {
  const ratchetBin = process.env.RATCHET_BIN;
  const env = {
    ...process.env,
    RATCHET_PLUGIN_ROOT: process.env.RATCHET_PLUGIN_ROOT || RESOLVED_PLUGIN_ROOT,
  };
  const options = { input: JSON.stringify(payload), encoding: "utf8" as const, timeout: timeoutMs, env };
  return ratchetBin
    ? spawnSync(ratchetBin, ["hook", event, "--format", "opencode"], options)
    : spawnSync(HOOK, [event, "--format", "opencode"], options);
}

export const RatchetGuard = async ({ client, directory }: { client?: any; directory: string }) => {
  const callArgs = new Map<string, Record<string, unknown>>();

  return {
    "experimental.chat.system.transform": async (_input: unknown, output: { system?: string[] }) => {
      if (!Array.isArray(output?.system)) return;
      const result = runHook("session-start", { hook_event_name: "SessionStart", cwd: directory });
      const banner = (result.stdout ?? "").trim();
      if (result.status === 0 && banner && !output.system.includes(banner)) {
        output.system.push(banner);
      }
    },

    "tool.execute.before": async (
      input: { tool: string; sessionID?: string; callID?: string },
      output: { args: Record<string, unknown> },
    ) => {
      const args = output?.args && typeof output.args === "object" ? output.args : {};
      if (input.callID) callArgs.set(input.callID, args);
      const resolved = resolveTool(input.tool, args);
      if (!resolved) return;
      const payload = {
        hook_event_name: "PreToolUse",
        session_id: input.sessionID ?? "",
        tool_name: resolved.tool,
        tool_input: resolved.toolInput,
        cwd: directory,
      };
      const result = runHook("pre-tool", payload);
      const errCode = (result.error as { code?: string } | undefined)?.code;
      if (errCode === "ETIMEDOUT" || result.signal === "SIGTERM") {
        throw new Error(`Ratchet guard timed out after ${TIMEOUT_MS}ms`);
      }
      const stdout = (result.stdout ?? "").trim();
      if (result.status !== 0 && !stdout) {
        throw new Error(`Ratchet guard could not run: ${(result.stderr ?? "").trim()}`);
      }
      if (!stdout) return;
      let decision: Decision;
      try {
        decision = JSON.parse(stdout).hookSpecificOutput ?? {};
      } catch {
        throw new Error("Ratchet guard returned an unreadable reply");
      }
      const reason = decision.permissionDecisionReason ?? "Ratchet guard refused this call";
      if (decision.permissionDecision === "deny") throw new Error(reason);
      if (decision.permissionDecision === "ask") {
        throw new Error(`${reason} OpenCode cannot hand a call to the owner; run it yourself in your own shell.`);
      }
    },

    "tool.execute.after": async (
      input: { tool: string; sessionID?: string; callID?: string; args?: Record<string, unknown> },
      output: { args?: Record<string, unknown>; metadata?: { exit?: number; exitCode?: number }; isError?: boolean },
    ) => {
      const saved = input.callID ? callArgs.get(input.callID) : undefined;
      if (input.callID) callArgs.delete(input.callID);
      const args = saved ?? input.args ?? output?.args ?? {};
      const lower = (input.tool ?? "").toLowerCase();
      const known = TOOLS[lower];
      if (known !== "Bash" && known !== "manage_task") return;
      const toolInput =
        known === "Bash"
          ? { command: args.command ?? args.CommandLine ?? args.cmd }
          : { action: args.action ?? args.Action, input: args.input ?? args.Input };
      const exitCode = output?.metadata?.exit ?? output?.metadata?.exitCode ?? 0;
      runHook("post-tool", {
        hook_event_name: "PostToolUse",
        session_id: input.sessionID ?? "",
        tool_name: known,
        tool_input: toolInput,
        tool_response: { is_error: Boolean(output?.isError), exitCode },
        cwd: directory,
      });
    },

    event: async ({ event }: { event?: { type?: string; properties?: any } }) => {
      const kind = event?.type;
      if (kind === "session.created") {
        const sid = event?.properties?.info?.id ?? event?.properties?.sessionID ?? "";
        runHook("session-start", { hook_event_name: "SessionStart", session_id: sid, cwd: directory });
        return;
      }
      if (kind === "session.idle") {
        const sid = event?.properties?.sessionID ?? event?.properties?.info?.id ?? "";
        const result = runHook("stop", { hook_event_name: "Stop", session_id: sid, cwd: directory }, STOP_TIMEOUT_MS);
        const stdout = (result.stdout ?? "").trim();
        if (result.status !== 0 || !stdout) return;
        let reason = "";
        try {
          const parsed = JSON.parse(stdout);
          if (parsed?.decision === "block" && typeof parsed.reason === "string") {
            reason = parsed.reason;
          }
        } catch {
          return;
        }
        if (reason && sid && client?.session?.promptAsync) {
          await client.session
            .promptAsync({ path: { id: sid }, body: { parts: [{ type: "text", text: reason }] } })
            .catch(() => {});
        }
      }
    },
  };
};
