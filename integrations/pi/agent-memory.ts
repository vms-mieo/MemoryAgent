import { spawn } from "node:child_process";

const LAM_BIN = __LAM_BIN__;
const LAM_HOME = __LAM_DATA_HOME__;
const LAM_HOST = __LAM_HOST__;
const HOOK_TIMEOUT_MS = 3000;
const MAX_CONTEXT_CHARS = 8000;
const MAX_FIELD_CHARS = 8000;
const RECORDED_TOOLS: Record<string, string> = { edit: "Edit", write: "Write", bash: "Bash" };

function runHook(sub: string, event: string, fields: Record<string, unknown>): Promise<string> {
  return new Promise((resolve) => {
    let stdout = "";
    const finish = () => resolve(stdout.trim().slice(0, MAX_CONTEXT_CHARS));
    try {
      const child = spawn(
        LAM_BIN,
        ["--home", LAM_HOME, "hook", sub, "--host", LAM_HOST, "--event", event],
        { stdio: ["pipe", "pipe", "ignore"], timeout: HOOK_TIMEOUT_MS },
      );
      child.on("error", () => resolve(""));
      child.on("close", finish);
      child.stdin.on("error", () => {});
      child.stdout.on("data", (chunk) => (stdout += chunk));
      child.stdin.end(JSON.stringify({ hook_event_name: event, ...fields }));
    } catch {
      resolve("");
    }
  });
}

function textOf(content: unknown): string {
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  return content
    .filter((part) => part?.type === "text" && typeof part.text === "string")
    .map((part) => part.text)
    .join("\n");
}

export default function (pi: any) {
  const briefed = new Set<string>();

  const base = (ctx: any) => ({
    session_id: String(ctx.sessionManager.getSessionId()),
    cwd: ctx.cwd,
  });

  pi.on("before_agent_start", async (event: any, ctx: any) => {
    const fields = base(ctx);
    const outputs: string[] = [];
    if (!briefed.has(fields.session_id)) {
      briefed.add(fields.session_id);
      outputs.push(await runHook("context", "SessionStart", { ...fields, source: "startup" }));
    }
    const prompt = String(event.prompt ?? "").slice(0, MAX_FIELD_CHARS);
    if (prompt.trim() !== "") {
      outputs.push(await runHook("context", "UserPromptSubmit", { ...fields, prompt }));
    }
    const content = outputs.filter((text) => text !== "").join("\n\n");
    if (content === "") return undefined;
    return { message: { customType: "agent-memory", content, display: false } };
  });

  pi.on("tool_result", async (event: any, ctx: any) => {
    const toolName = RECORDED_TOOLS[event.toolName];
    if (toolName === undefined) return undefined;
    const input = event.input ?? {};
    const tool_input =
      toolName === "Bash"
        ? { command: String(input.command ?? "").slice(0, MAX_FIELD_CHARS) }
        : { file_path: input.path ?? input.file_path };
    const output = textOf(event.content).slice(0, MAX_FIELD_CHARS);
    await runHook("ingest", "PostToolUse", {
      ...base(ctx),
      tool_name: toolName,
      tool_use_id: event.toolCallId,
      tool_input,
      tool_response: event.isError ? { error: output, exit_code: 1 } : { output },
    });
    return undefined;
  });

  pi.on("agent_end", async (event: any, ctx: any) => {
    const replies = (event.messages ?? [])
      .filter((message: any) => message?.role === "assistant")
      .map((message: any) => textOf(message.content))
      .filter((text: string) => text.trim() !== "");
    if (replies.length === 0) return;
    await runHook("ingest", "Stop", {
      ...base(ctx),
      last_assistant_message: replies[replies.length - 1].slice(0, MAX_FIELD_CHARS),
    });
  });
}
