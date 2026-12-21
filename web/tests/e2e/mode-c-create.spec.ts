import { expect, test } from "@playwright/test";

const controlPayload = {
  generated_at: "2026-12-21T00:00:00Z",
  episodes: [],
  counts: { published: 0, rendered_masters: 0 },
};

test("1-click starts Mode C without a modal and announces the new episode", async ({ page }) => {
  const posts: Array<string | null> = [];
  await page.route("**/api/providers", (route) => route.fulfill({ json: {} }));
  await page.route("**/api/control", (route) => route.fulfill({ json: controlPayload }));
  await page.route("**/api/episodes/mode-c", async (route) => {
    posts.push(route.request().postData());
    await route.fulfill({
      status: 201,
      json: { id: "ep-mode-c-1", title: "The House That Hummed", status: "selected" },
    });
  });
  await page.goto("/");

  const action = page.getByRole("button", { name: "▶ Tạo video bằng Mode C", exact: true });
  await expect(action).toHaveCount(1);
  await action.click();

  const notice = page.getByRole("status").filter({ hasText: "ep-mode-c-1" });
  await expect(notice).toBeVisible();
  await expect(notice).toContainText("The House That Hummed");
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Dán truyện thủ công" })).toHaveCount(0);
  expect(posts).toEqual([null]);
});

test("discovery failure offers the manual fallback and submits the pasted story", async ({ page }) => {
  const bodies: unknown[] = [];
  await page.route("**/api/providers", (route) => route.fulfill({ json: {} }));
  await page.route("**/api/control", (route) => route.fulfill({ json: controlPayload }));
  await page.route("**/api/episodes/mode-c", async (route) => {
    const raw = route.request().postData();
    if (!raw) {
      await route.fulfill({
        status: 422,
        json: { detail: "No uncrawled r/nosleep story with extractable text was found" },
      });
      return;
    }
    bodies.push(JSON.parse(raw));
    await route.fulfill({
      status: 201,
      json: { id: "ep-manual-1", title: "The Tunnel", status: "selected" },
    });
  });
  await page.goto("/");

  await page.getByRole("button", { name: "▶ Tạo video bằng Mode C", exact: true }).click();
  await expect(
    page.getByRole("alert").filter({ hasText: "No uncrawled r/nosleep story with extractable text was found" }),
  ).toBeVisible();

  await page.getByRole("button", { name: "Dán truyện thủ công" }).click();
  const dialog = page.getByRole("dialog", { name: "Dán truyện để tạo tập Mode C" });
  await expect(dialog).toBeVisible();

  // Form trống: trình duyệt chặn `required` trước khi gọi API, modal vẫn mở.
  await dialog.getByRole("button", { name: "Bắt đầu Mode C" }).click();
  await expect(dialog).toBeVisible();
  expect(bodies).toEqual([]);

  await dialog.getByLabel("Tiêu đề tập").fill("The Tunnel");
  await dialog.getByLabel("Nội dung truyện").fill("The tunnel was there before the map was drawn.");
  await dialog.getByRole("button", { name: "Bắt đầu Mode C" }).click();

  await expect(dialog).toBeHidden();
  await expect(page.getByRole("status").filter({ hasText: "ep-manual-1" })).toBeVisible();
  expect(bodies).toEqual([
    {
      title: "The Tunnel",
      source_url: "",
      source_text: "The tunnel was there before the map was drawn.",
      approve_all: true,
    },
  ]);
});
