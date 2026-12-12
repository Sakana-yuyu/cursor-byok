import { expect, test } from "@playwright/test";
import { basePreviewConfig, seedPreviewTestPlan } from "./helpers.mjs";

test.use({ timezoneId: "Asia/Shanghai" });

test("首页对话轮次展示有效和异常，全部取累计，自定义按本地自然日", async ({ page }) => {
  await seedPreviewTestPlan(page, {
    recordCalls: true,
    turnSummary: { turnsTotal: 21, validTurnsTotal: 19, invalidTurnsTotal: 2 },
  }, basePreviewConfig());
  await page.goto("/");
  const card = page.getByText("对话轮次", { exact: true }).locator("../..");
  await expect(card).toContainText(/21\s*有效\s*19\s*\/\s*异常\s*2/);
  const lastRange = () => page.evaluate(() =>
    JSON.parse(localStorage.getItem("cursor-byok.browser-preview.calls") || "[]")
      .filter((c) => c.name === "GetMetricsRangeSummary").at(-1)?.args);
  await page.getByRole("button", { name: "全部", exact: true }).first().click();
  await expect.poll(lastRange).toEqual([0, 0, ""]);
  await page.getByRole("button", { name: "自定义", exact: true }).first().click();
  const dates = page.locator('input[type="date"]');
  await dates.first().fill("2026-12-12");
  await dates.nth(1).fill("2026-12-12");
  await expect.poll(lastRange).toEqual([
    Date.parse("2026-12-12T00:00:00+08:00"), Date.parse("2026-12-13T00:00:00+08:00"), "",
  ]);
});
