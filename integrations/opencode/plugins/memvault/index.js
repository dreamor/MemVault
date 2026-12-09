// MemVault plugin for OpenCode 2.x — shared memory for AI agents.
//
// OpenCode V2 loads plugins from a directory and calls the default export's
// `setup(ctx)` once. Memory is injected through the `context` session hook;
// idle-time extraction subscribes to the host event stream. Everything is
// best-effort: if the backend is down, the chat keeps working.
//
// Configure in your project's opencode.json (see README.md). Tunables:
//   MEMVAULT_HTTP_URL   REST base, default http://127.0.0.1:3777
//   MEMVAULT_AGENT_ID   agent identity, default "opencode"
//   MEMVAULT_HOOK_EXTRACT  "1" = enable idle-time extraction (default off)
//   MEMVAULT_API_KEY    sent as `x-memvault-api-key`; required by
//                       deployments that register agent API keys (without
//                       it every call 401s — surfaced on stderr, not
//                       swallowed like transport errors)

const BASE = process.env.MEMVAULT_HTTP_URL || "http://127.0.0.1:3777";
const AGENT = process.env.MEMVAULT_AGENT_ID || "opencode";
const EXTRACT = process.env.MEMVAULT_HOOK_EXTRACT === "1";
const TIMEOUT_MS = 5000;

function requestHeaders() {
  const headers = {
    "content-type": "application/json",
    "x-memvault-agent-id": AGENT,
  };
  // Read lazily so a key provisioned after startup still takes effect.
  const apiKey = process.env.MEMVAULT_API_KEY || "";
  if (apiKey) headers["x-memvault-api-key"] = apiKey;
  return headers;
}

async function call(path, body) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), TIMEOUT_MS);
  try {
    const res = await fetch(`${BASE}${path}`, {
      method: "POST",
      headers: requestHeaders(),
      body: JSON.stringify(body),
      signal: controller.signal,
    });
    if (!res.ok) {
      if (res.status === 401) {
        console.warn(
          `[memvault] ${path} rejected with 401 — the backend requires an API key; ` +
            "set MEMVAULT_API_KEY for this deployment",
        );
      }
      return null;
    }
    return await res.text();
  } catch {
    return null;
  } finally {
    clearTimeout(timer);
  }
}

// JSON helper for endpoints that wrap their payload in { ok, data, error }.
// Returns the unwrapped data, or null on any transport/HTTP/parse failure —
// callers stay best-effort but can still tell "nothing saved" from "saved".
async function postJson(path, body) {
  const text = await call(path, body);
  if (!text) return null;
  try {
    const parsed = JSON.parse(text);
    if (parsed && typeof parsed === "object" && "ok" in parsed) {
      return parsed.ok ? parsed.data : null;
    }
    return parsed;
  } catch {
    return null;
  }
}

// Plain-text recall (POST /api/session?output=plain) — an empty string means
// "nothing to say", and the context hook must not push an empty chunk.
async function recall(contextHint) {
  const text = await call("/api/session?output=plain", {
    agent_id: AGENT,
    context_hint: contextHint || undefined,
  });
  return text && text.trim() ? text.trim() : null;
}

// V2 context messages are typed records: user/system/synthetic carry `text`,
// assistant messages carry a `content` array. Accept both shapes plus the
// older `parts` shape so a host-side format change degrades to "no text"
// instead of throwing inside the extraction loop.
function messageText(message) {
  if (typeof message?.text === "string" && message.text.trim()) {
    return message.text;
  }
  const parts = [];
  if (Array.isArray(message?.content)) parts.push(...message.content);
  if (Array.isArray(message?.parts)) parts.push(...message.parts);
  return parts
    .filter((part) => part?.type === "text" && typeof part.text === "string")
    .map((part) => part.text)
    .join("\n");
}

function contextHint(event) {
  if (typeof event?.contextHint === "string" && event.contextHint.trim()) {
    return event.contextHint;
  }
  const messages = Array.isArray(event?.messages) ? event.messages : [];
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    const text = messageText(messages[i]);
    if (text.trim()) return text;
  }
  return "";
}

function transcript(messages) {
  return messages
    .map((message) => {
      const text = messageText(message).trim();
      return text ? `turn: ${text}` : "";
    })
    .filter(Boolean)
    .join("\n");
}

async function extractSession(ctx, sessionID, extractedCounts) {
  // Pull the context straight from the host so no transcript parsing happens
  // in shell/JS — the REST extractor does the rules.
  const messages = (await ctx.session.context({ sessionID })) ?? [];
  const alreadyExtracted = extractedCounts.get(sessionID) ?? 0;
  if (messages.length <= alreadyExtracted) return;

  const text = transcript(messages.slice(alreadyExtracted));
  if (!text) return;

  // Extracted drafts are always unreviewed on the server side — the review
  // inbox is the trust boundary, same as every other source. `auto_save` is
  // what actually persists them (the endpoint defaults to extract-only), and
  // `source_id` — not `agent_id` — is the field the server records as the
  // saved memory's provenance.
  const result = await postJson("/api/extract", {
    text: text.slice(-200_000),
    agent_id: AGENT,
    source_id: AGENT,
    auto_save: true,
    context_hint: sessionID,
  });

  // Advance the watermark only on a successful call — a failed POST leaves
  // the tail unextracted so the next idle retries it.
  if (result) extractedCounts.set(sessionID, messages.length);

  // A contract regression must be visible instead of looking like a
  // successful extraction that silently fed nothing into the inbox.
  const candidates = result?.memories?.length ?? 0;
  const saved = result?.saved_ids?.length ?? 0;
  if (!result || result.warning || (candidates > 0 && saved === 0)) {
    console.warn(
      `[memvault] extraction returned ${candidates} candidate(s) but persisted ${saved}`,
      result?.warning ?? (result ? "" : "request failed"),
    );
  }
}

export default {
  id: "memvault",

  async setup(ctx) {
    // Idle-extraction watermark: `session.idle` fires every time a session
    // goes quiet — without a watermark each firing re-sent the whole
    // transcript and filled the review inbox with duplicates. Track how many
    // messages were already extracted per session and only send the tail.
    const extractedCounts = new Map();
    const cleanups = [];

    const registration = await ctx.session.hook("context", async (event) => {
      try {
        const memories = await recall(contextHint(event));
        if (memories) event.system.push({ type: "text", text: memories });
      } catch {
        // Never let memory break the chat turn.
      }
    });
    cleanups.push(() => registration.dispose());

    if (EXTRACT) {
      const controller = new AbortController();
      cleanups.push(() => controller.abort());
      void (async () => {
        try {
          for await (const event of ctx.event.subscribe({ signal: controller.signal })) {
            if (controller.signal.aborted) break;
            if (event?.type !== "session.idle") continue;
            const sessionID = event?.data?.sessionID;
            if (!sessionID) continue;
            try {
              await extractSession(ctx, sessionID, extractedCounts);
            } catch {
              // Extraction is best-effort; the review inbox is fed later.
            }
          }
        } catch (error) {
          if (!controller.signal.aborted) {
            console.warn("[memvault] event subscription stopped", error);
          }
        }
      })();
    }

    return () => {
      for (const cleanup of cleanups.reverse()) {
        try {
          void cleanup();
        } catch {
          // A host that already tore the session down must not fail shutdown.
        }
      }
    };
  },
};
