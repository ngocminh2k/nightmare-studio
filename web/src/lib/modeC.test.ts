import { describe, expect, it } from "vitest";

import {
  MODE_C_ENDPOINT,
  MODE_C_PRODUCTION_MODE,
  buildModeCPayload,
  describeModeCStart,
  validateModeCInput,
} from "./modeC";

const validInput = {
  title: "I Found an Abandoned Tunnel In Rural Appalachia",
  sourceUrl: "https://www.reddit.com/r/nosleep/comments/abc/",
  sourceText: "The tunnel was there before the map was drawn.",
  approveAll: true,
};

describe("nút bắt đầu Mode C", () => {
  it("gọi đúng endpoint của backend và giữ tên mode theo DB", () => {
    expect(MODE_C_ENDPOINT).toBe("episodes/mode-c");
    expect(MODE_C_PRODUCTION_MODE).toBe("gemini");
  });

  it("chuyển form thành đúng body API (snake_case) và cắt khoảng trắng thừa", () => {
    expect(
      buildModeCPayload({
        ...validInput,
        title: "  Tunnel  ",
        sourceUrl: " https://example.test/x ",
      }),
    ).toEqual({
      title: "Tunnel",
      source_url: "https://example.test/x",
      source_text: validInput.sourceText,
      approve_all: true,
    });
  });

  it("giữ cờ tự duyệt cổng khi người vận hành bỏ chọn", () => {
    expect(buildModeCPayload({ ...validInput, approveAll: false }).approve_all).toBe(false);
  });

  it("chặn trước khi gọi API khi thiếu tiêu đề hoặc thiếu nội dung truyện", () => {
    expect(validateModeCInput({ ...validInput, title: "   " })).toMatch(/tiêu đề/i);
    expect(validateModeCInput({ ...validInput, sourceText: "  " })).toMatch(/nội dung truyện/i);
    expect(validateModeCInput(validInput)).toBe("");
  });

  it("thông báo sau khi bấm nút phải nêu tên tập và id", () => {
    const message = describeModeCStart({ id: "ep-1", title: "Tunnel", status: "selected" });
    expect(message).toContain("Tunnel");
    expect(message).toContain("ep-1");
    expect(message).toMatch(/nền/i);
  });
});
