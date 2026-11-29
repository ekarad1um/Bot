// An agent's transcript, as the hub keeps it in `log/agents/<id>.jsonl`, as lines for its card.

import type { Step } from "./protocol.ts";

/** One thing in a transcript: a task given, words said or thought, a tool's call, a question, or a note. */
export type Line = { kind: "task" | "said" | "thought" | "tool" | "asked" | "note"; text: string; ok?: boolean };

/** A line of the file: what the hub sent the agent (`out`) or the agent sent (`in`), as far as it is read. */
type Wire = {
  out?: { prompt?: string; steer?: string; cancel?: string; result?: unknown; error?: string | null };
  in?: {
    id?: unknown;
    method?: string;
    error?: string;
    params?: {
      message?: string;
      toolCall?: { title?: string };
      update?: {
        sessionUpdate?: string;
        content?: { text?: string };
        toolCallId?: string;
        title?: string;
        status?: string;
        entries?: Step[];
      };
    };
  };
};

/**
 * Reads a transcript: its lines, and the agent's plan as it last stood. A line that is not JSON, or says
 * nothing a card shows, is passed over.
 */
export function transcript(file: string): { plan: Step[]; lines: Line[] } {
  const lines: Line[] = [];
  let plan: Step[] = [];
  const tools = new Map<string, Line>();
  const add = (kind: Line["kind"], text: string): Line => lines[lines.push({ kind, text }) - 1]!;
  for (const row of file.split("\n")) {
    let wire: Wire;
    try {
      wire = JSON.parse(row) as Wire;
    } catch {
      continue;
    }
    const [sent, got] = [wire.out, wire.in];
    const update = got?.method === "session/update" ? got.params?.update : undefined;
    const kind = { agent_message_chunk: "said", agent_thought_chunk: "thought" }[update?.sessionUpdate ?? ""];
    const tool = tools.get(update?.toolCallId ?? "");
    if (sent?.prompt ?? sent?.steer) {
      add("task", String(sent?.prompt ?? sent?.steer));
    } else if (sent?.cancel) {
      add("note", sent.cancel);
    } else if (sent && "result" in sent) {
      add("note", sent.error ?? JSON.stringify(sent.result));
    } else if (kind === "said" || kind === "thought") {
      // Words come in pieces; a piece goes on from the last when it is of the same kind.
      const [last, text] = [lines.at(-1), update?.content?.text ?? ""];
      if (last?.kind === kind) last.text += text;
      else add(kind, text);
    } else if (update?.sessionUpdate === "plan") {
      plan = update.entries ?? [];
    } else if (update?.sessionUpdate === "tool_call") {
      tools.set(update.toolCallId ?? "", add("tool", update.title ?? ""));
    } else if (update?.sessionUpdate === "tool_call_update" && tool) {
      tool.text = update.title ?? tool.text;
      if (update.status === "completed" || update.status === "failed") tool.ok = update.status === "completed";
    } else if (got?.error) {
      // Why a turn of its failed, in its own words.
      add("note", got.error);
    } else if (got && got.id != null) {
      add("asked", got.params?.message ?? got.params?.toolCall?.title ?? got.method ?? "");
    }
  }
  return { plan, lines };
}
