import { describe, expect, it } from "vitest";

import {
  formatDuration,
  labelForModality,
  labelForTraceStep,
  parseTracePayload,
  traceFailed,
  traceStatusLabel,
} from "./llmTrace";
import type { LlmCallTrace } from "./types";

function trace(overrides: Partial<LlmCallTrace> = {}): LlmCallTrace {
  return {
    id: "t-1",
    episode_id: "e-1",
    project_id: "p-1",
    step: "write_script",
    provider: "gemini",
    model: "gemini-3.8-flash",
    modality: "text",
    request_json: "",
    response_json: "",
    parsed_json: "",
    error: "",
    duration_ms: 0,
    created_at: "2026-12-17T00:00:00Z",
    ...overrides,
  };
}

describe("llm trace payload parsing", () => {
  it("parses a valid JSON request payload", () => {
    const parsed = parseTracePayload(JSON.stringify({ systemInstruction: "bạn là biên tập viên" }));
    expect(parsed.ok).toBe(true);
    expect(parsed.value).toEqual({ systemInstruction: "bạn là biên tập viên" });
    expect(parsed.text).toContain("systemInstruction");
  });

  it("falls back to the raw text when the payload is not valid JSON", () => {
    const parsed = parseTracePayload("{ không phải JSON");
    expect(parsed.ok).toBe(false);
    expect(parsed.value).toBeNull();
    expect(parsed.text).toBe("{ không phải JSON");
  });

  it("falls back to an empty payload when the column is empty or missing", () => {
    expect(parseTracePayload("")).toEqual({ ok: false, value: null, text: "" });
    expect(parseTracePayload("   ")).toEqual({ ok: false, value: null, text: "" });
    expect(parseTracePayload(undefined)).toEqual({ ok: false, value: null, text: "" });
    expect(parseTracePayload(null)).toEqual({ ok: false, value: null, text: "" });
  });

  it("unwraps a payload that is a plain JSON string", () => {
    const parsed = parseTracePayload(JSON.stringify("nội dung prompt thô"));
    expect(parsed.ok).toBe(true);
    expect(parsed.value).toBe("nội dung prompt thô");
    expect(parsed.text).toBe("nội dung prompt thô");
  });

  it("pretty-prints an object payload for the expanded row", () => {
    const parsed = parseTracePayload(JSON.stringify({ a: 1 }));
    expect(parsed.text).toBe('{\n  "a": 1\n}');
  });
});

describe("llm trace formatting", () => {
  it("formats the duration consistently", () => {
    expect(formatDuration(1234)).toBe("1.23 s");
    expect(formatDuration(999)).toBe("999 ms");
    expect(formatDuration(1000)).toBe("1.00 s");
    expect(formatDuration(0)).toBe("0 ms");
    expect(formatDuration(undefined)).toBe("—");
    expect(formatDuration(Number.NaN)).toBe("—");
  });

  it("labels the mode C steps and modalities", () => {
    expect(labelForTraceStep("write_script")).toBe("Viết lời");
    expect(labelForTraceStep("make_art_set")).toBe("Tạo bộ ảnh");
    expect(labelForTraceStep("step_bi_khong_biet")).toBe("step bi khong biet");
    expect(labelForTraceStep("")).toBe("chưa rõ bước");
    expect(labelForModality("text")).toBe("Chữ");
    expect(labelForModality("image")).toBe("Ảnh");
    expect(labelForModality("video")).toBe("video");
  });

  it("marks a trace with an error as failed", () => {
    expect(traceFailed(trace())).toBe(false);
    expect(traceStatusLabel(trace())).toBe("thành công");
    expect(traceFailed(trace({ error: "429 quota exceeded" }))).toBe(true);
    expect(traceStatusLabel(trace({ error: "429 quota exceeded" }))).toBe("lỗi");
  });
});
