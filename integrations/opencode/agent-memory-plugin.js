const LAM_BIN = __LAM_BIN__;
const LAM_HOME = __LAM_DATA_HOME__;
const HOOK_TIMEOUT_MS = 1500;
const RECALL_THROTTLE_MS = 60000;
const MAX_PART_CHARS = 8000;

import { execFile, execFileSync } from "node:child_process";

function pickSession(candidates) {
  for (const candidate of candidates) {
    if (typeof candidate === "string" && candidate.trim() !== "") {
      return candidate.trim();
    }
  }
  return "";
}

function safeString(value, limit) {
  if (typeof value !== "string") {
    return "";
  }
  const trimmed = value.trim();
  if (trimmed === "") {
    return "";
  }
  return trimmed.length > limit ? trimmed.slice(0, limit) : trimmed;
}

function runHook(sub, event, envelope) {
  try {
    const argv = [LAM_BIN, "--home", LAM_HOME, "hook", sub, "--host", "opencode", "--event", event];
    const stdout = execFileSync(argv[0], argv.slice(1), {
      input: JSON.stringify(envelope),
      timeout: HOOK_TIMEOUT_MS,
      stdio: ["pipe", "pipe", "ignore"],
      encoding: "utf8",
      maxBuffer: 65536,
    });
    return (stdout || "").trim();
  } catch {
    return "";
  }
}

function parseContextText(stdout) {
  const text = (stdout || "").trim();
  if (text === "") {
    return "";
  }
  try {
    const parsed = JSON.parse(text);
    if (parsed && typeof parsed.context_text === "string") {
      return parsed.context_text.trim().slice(0, MAX_PART_CHARS);
    }
  } catch {
  }
  return text.slice(0, MAX_PART_CHARS);
}

function injectText(output, text) {
  const clean = (text || "").trim();
  if (clean === "") {
    return;
  }
  try {
    const parts = output && output.parts;
    if (Array.isArray(parts)) {
      for (let index = parts.length - 1; index >= 0; index -= 1) {
        const part = parts[index];
        if (part && part.type === "text" && typeof part.text === "string") {
          part.text = part.text + "\n\n" + clean;
          return;
        }
      }
      parts.push({ type: "text", text: clean });
    }
  } catch {
  }
}

function isOwnMemoryTool(tool) {
  const name = String(tool || "").toLowerCase();
  return name.indexOf("memory") !== -1 && (name.indexOf("agent") !== -1 || name.indexOf("memory_") === 0 || name.indexOf("memory-") === 0);
}

const serverV1 = async ({ directory, worktree }) => {
  const cwd = worktree || directory || process.cwd();
  let sessionId = "";
  let briefed = false;
  let briefing = "";
  let lastRecall = 0;

  function envelope(event, extra) {
    const fields = extra || {};
    return {
      host: "opencode",
      event,
      sessionId: pickSession([fields.sessionId, sessionId]),
      cwd,
      branch: fields.branch,
      timestamp: new Date().toISOString(),
      payload: fields.payload || {},
    };
  }

  function refreshBriefing() {
    const text = parseContextText(runHook("context", "session.created", envelope("session.created", {})));
    if (text !== "") {
      briefing = text;
    }
    return briefing;
  }

  return {
    "session.created": async (input) => {
      try {
        sessionId = pickSession([input && input.sessionId, input && input.sessionID, sessionId]);
        refreshBriefing();
      } catch {
      }
      return {};
    },
    "chat.message": async (input, output) => {
      try {
        const role = output && output.message && output.message.role;
        if (role && role !== "user") {
          return {};
        }
        sessionId = pickSession([
          output && output.message && output.message.sessionID,
          input && input.sessionId,
          input && input.sessionID,
          sessionId,
        ]);
        const parts = (output && output.parts) || [];
        let prompt = "";
        for (const part of parts) {
          if (part && part.type === "text" && typeof part.text === "string" && part.text.trim() !== "") {
            prompt = part.text;
            break;
          }
        }
        const now = Date.now();
        if (!briefed) {
          briefed = true;
          lastRecall = now;
          const first = briefing !== "" ? briefing : refreshBriefing();
          injectText(output, first);
          return {};
        }
        if (prompt !== "" && now - lastRecall >= RECALL_THROTTLE_MS) {
          lastRecall = now;
          const text = parseContextText(
            runHook("context", "chat.message", envelope("chat.message", { payload: { prompt: safeString(prompt, 2000) } }))
          );
          injectText(output, text);
        }
      } catch {
      }
      return {};
    },
    "tool.execute.after": async (input) => {
      try {
        const tool = (input && (input.tool || input.toolName)) || "";
        if (isOwnMemoryTool(tool)) {
          return {};
        }
        sessionId = pickSession([input && input.sessionId, input && input.sessionID, sessionId]);
        const payload = {
          tool: safeString(String(tool), 256),
          output: safeString(JSON.stringify(input && input.output).slice(0, 2000), 2000),
        };
        runHook("ingest", "tool.execute.after", envelope("tool.execute.after", { payload }));
      } catch {
      }
      return {};
    },
    "file.edited": async (input) => {
      try {
        const filePath = safeString((input && (input.file || input.filePath || input.path)) || "", 1024);
        if (filePath === "") {
          return {};
        }
        sessionId = pickSession([input && input.sessionId, input && input.sessionID, sessionId]);
        runHook("ingest", "file.edited", envelope("file.edited", { payload: { file: filePath } }));
      } catch {
      }
      return {};
    },
    "session.idle": async (input) => {
      try {
        sessionId = pickSession([input && input.sessionId, input && input.sessionID, sessionId]);
        runHook("ingest", "session.idle", envelope("session.idle", { payload: {} }));
      } catch {
      }
      return {};
    },
    "experimental.session.compacting": async (input, output) => {
      try {
        sessionId = pickSession([input && input.sessionId, input && input.sessionID, sessionId]);
        const text = parseContextText(runHook("context", "session.compacted", envelope("session.compacted", {})));
        if (text !== "" && output && Array.isArray(output.context)) {
          output.context.push(text);
        }
      } catch {
      }
      return {};
    },
  };
};

function runHookAsync(sub, event, fields) {
  return new Promise((resolve) => {
    try {
      const argv = ["--home", LAM_HOME, "hook", sub, "--host", "opencode", "--event", event];
      const child = execFile(LAM_BIN, argv, { timeout: 3000, maxBuffer: 65536 }, (error, stdout) =>
        resolve(error ? "" : stdout),
      );
      child.stdin.on("error", () => {});
      child.stdin.end(JSON.stringify({ event, ...fields }));
    } catch {
      resolve("");
    }
  });
}

const MAX_REMEMBERED_PROMPTS = 500;

async function setupV2(ctx) {
  const cwd = ctx.location.directory;
  const sessions = new Map();
  const notesByMessage = new Map();

  const trackedSession = async (sessionID) => {
    if (!sessions.has(sessionID)) {
      const info = await ctx.session.get({ sessionID }).catch(() => undefined);
      sessions.set(sessionID, { isChild: Boolean(info?.parentID), briefed: false, lastText: "" });
    }
    return sessions.get(sessionID);
  };

  await ctx.session.hook("prompt", async (event) => {
    try {
      const session = await trackedSession(event.sessionID);
      if (session.isChild) return;
      const base = { sessionId: event.sessionID, cwd };
      const outputs = [];
      if (!session.briefed) {
        session.briefed = true;
        outputs.push(parseContextText(await runHookAsync("context", "session.created", base)));
      }
      const prompt = safeString(event.prompt?.text, MAX_PART_CHARS);
      if (prompt !== "") {
        const payload = { prompt };
        outputs.push(parseContextText(await runHookAsync("context", "chat.message", { ...base, payload })));
      }
      const notes = outputs.filter((text) => text !== "").join("\n\n");
      if (notes === "") return;
      notesByMessage.set(event.messageID, notes);
      if (notesByMessage.size > MAX_REMEMBERED_PROMPTS) {
        notesByMessage.delete(notesByMessage.keys().next().value);
      }
    } catch {
    }
  });

  await ctx.session.hook("context", (event) => {
    if (!Array.isArray(event.messages)) return;
    event.messages = event.messages.map((message) => {
      const notes = notesByMessage.get(message.id);
      if (notes === undefined || message.role !== "user" || !Array.isArray(message.content)) {
        return message;
      }
      return { ...message, content: [...message.content, { type: "text", text: notes }] };
    });
  });

  await ctx.tool.hook("execute.after", async (event) => {
    const session = sessions.get(event.sessionID);
    if (!session || session.isChild || isOwnMemoryTool(event.tool)) return;
    const output = (event.result?.content || [])
      .filter((part) => part?.type === "text")
      .map((part) => part.text)
      .join("\n");
    const exitCode = event.result?.metadata?.exit;
    await runHookAsync("ingest", "tool.execute.after", {
      sessionId: event.sessionID,
      cwd,
      tool_name: event.tool,
      tool_use_id: event.id,
      tool_input: event.input,
      tool_response: { output: safeString(output, 2000), exit_code: exitCode },
    });
  });

  const controller = new AbortController();
  const listen = async () => {
    for await (const event of ctx.event.subscribe({ signal: controller.signal })) {
      const session = sessions.get(event.data?.sessionID);
      if (!session || session.isChild) continue;
      if (event.type === "session.text.ended") {
        session.lastText = safeString(event.data.text, MAX_PART_CHARS) || session.lastText;
      } else if (event.type === "session.execution.succeeded" && session.lastText !== "") {
        const message = session.lastText;
        session.lastText = "";
        await runHookAsync("ingest", event.type, {
          sessionId: event.data.sessionID,
          cwd,
          last_assistant_message: message,
        });
      }
    }
  };
  listen().catch(() => {});
  return async () => controller.abort();
}

export default { id: "agent-memory", setup: setupV2, server: serverV1 };
