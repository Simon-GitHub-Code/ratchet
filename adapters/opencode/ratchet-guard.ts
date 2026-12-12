import { spawnSync } from "node:child_process";

const PLUGIN_ROOT = "__RATCHET_PLUGIN_ROOT__";
const HOOK = `${PLUGIN_ROOT}/hooks/ratchet-hook.sh`;
const TIMEOUT_MS = 10_000;
const TOOLS: Record<string, string> = { bash: "Bash", edit: "Edit", write: "Write" };

type Decision = { permissionDecision?: string; permissionDecisionReason?: string };

function editInput(args: Record<string, unknown>): Record<string, unknown> {
  const mapped: Record<string, unknown> = { file_path: args.filePath ?? args.path ?? args.file_path };
  if (args.content !== undefined) mapped.content = args.content;
  const oldString = args.old_string ?? args.oldString ?? args.oldText;
  if (oldString !== undefined) mapped.old_string = oldString;
  const newString = args.new_string ?? args.newString ?? args.newText;
  if (newString !== undefined) mapped.new_string = newString;
  const replaceAll = args.replace_all ?? args.replaceAll;
  if (replaceAll !== undefined) mapped.replace_all = replaceAll;
  return mapped;
}

export const RatchetGuard = async ({ directory }: { directory: string }) => ({
  "tool.execute.before": async (input: { tool: string }, output: { args: Record<string, unknown> }) => {
    const tool = TOOLS[input.tool];
    if (!tool) return;
    const toolInput = tool === "Bash" ? { command: output.args.command } : editInput(output.args);
    const payload = { hook_event_name: "PreToolUse", tool_name: tool, tool_input: toolInput, cwd: directory };
    const ratchetBin = process.env.RATCHET_BIN;
    const options = { input: JSON.stringify(payload), encoding: "utf8" as const, timeout: TIMEOUT_MS };
    const result = ratchetBin
      ? spawnSync(ratchetBin, ["hook", "pre-tool", "--format", "opencode"], options)
      : spawnSync(HOOK, ["pre-tool", "--format", "opencode"], options);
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
});
