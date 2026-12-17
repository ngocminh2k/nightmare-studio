/**
 * Helpers cho panel LLM Trace của Mode C (D-134). Ba cột payload trong
 * `llm_call_traces` là **chuỗi JSON** như API trả về; secret đã được mask ở
 * server nên hiển thị thẳng, không cần parse lại để bỏ khoá.
 */

import type { LlmCallTrace } from "./types";

const stepLabels: Record<string, string> = {
  extract_beats: "Trích beats",
  write_script: "Viết lời",
  build_storyboard: "Chia scene",
  direct_acting: "Đạo diễn diễn xuất",
  make_art_set: "Tạo bộ ảnh",
  make_scene_specs: "Đặc tả scene",
  render_clips: "Render clip",
  assemble: "Dựng master",
};

const modalityLabels: Record<string, string> = {
  text: "Chữ",
  image: "Ảnh",
};

export function labelForTraceStep(step: string | null | undefined): string {
  if (!step) return "chưa rõ bước";
  return stepLabels[step] ?? step.replaceAll("_", " ");
}

export function labelForModality(modality: string | null | undefined): string {
  if (!modality) return "chưa rõ";
  return modalityLabels[modality] ?? modality;
}

/** Dưới 1s giữ đơn vị ms, từ 1s trở lên đổi sang giây — một quy tắc cho mọi dòng. */
export function formatDuration(ms: number | null | undefined): string {
  if (typeof ms !== "number" || !Number.isFinite(ms)) return "—";
  if (ms < 1000) return `${Math.round(ms)} ms`;
  return `${(ms / 1000).toFixed(2)} s`;
}

export type TracePayload = {
  ok: boolean;
  value: unknown;
  text: string;
};

/** Parse một cột payload. JSON hỏng hoặc rỗng ⇒ trả về text thô, không ném lỗi. */
export function parseTracePayload(raw: string | null | undefined): TracePayload {
  if (typeof raw !== "string") return { ok: false, value: null, text: "" };
  const source = raw.trim();
  if (!source) return { ok: false, value: null, text: "" };
  try {
    const value = JSON.parse(source);
    // Payload là chuỗi JSON thuần (ví dụ nội dung prompt) ⇒ in thẳng, không bọc dấu nháy.
    const text = typeof value === "string" ? value : JSON.stringify(value, null, 2);
    return { ok: true, value, text };
  } catch {
    return { ok: false, value: null, text: source };
  }
}

export function traceFailed(trace: Pick<LlmCallTrace, "error">): boolean {
  return Boolean(trace.error?.trim());
}

export function traceStatusLabel(trace: Pick<LlmCallTrace, "error">): string {
  return traceFailed(trace) ? "lỗi" : "thành công";
}
