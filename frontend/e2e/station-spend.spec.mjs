import { expect, test } from "@playwright/test";
import { basePreviewConfig, seedPreviewTestPlan } from "./helpers.mjs";

const button = (page, name) => page.getByRole("button", { name, exact: true });
const spend = (station, provider, cost, minutesAgo = 10) => ({
  station, provider, providerCalls: 3, totalTokens: 800, estimatedCostUsd: cost, currency: "USD",
  atUnixMs: Date.now() - minutesAgo * 60_000,
});

async function openSpend(page, path, providerSpend, overrides = {}) {
  await seedPreviewTestPlan(page, { recordCalls: true, providerSpend, ...overrides }, basePreviewConfig());
  await page.goto(path);
}

// 会话分析页的站点消耗默认收起，断言明细前先展开。
const expandSpend = (page) => page.getByRole("button", { name: /^站点消耗/ }).click();

test("未计价渠道不显示零花费，明确的零价仍可展示", async ({ page }) => {
  await openSpend(page, "/", [spend("未定价模型", "a", null), spend("免费模型", "b", 0)]);
  await expect(page.getByText("未计价", { exact: true })).toBeVisible();
  await expect(page.getByText("USD 0", { exact: true })).toBeVisible();
  await expect(page.getByText("USD 未计价", { exact: true })).toHaveCount(0);
});

test("默认桌面宽度下请求日志可直接读到最右侧时间列", async ({ page }) => {
  await page.setViewportSize({ width: 1134, height: 768 });
  await openSpend(page, "/request-metrics", []);
  const table = page.getByRole("table");
  await expect(table.getByText("时间 / 耗时", { exact: true })).toBeVisible();
  expect(await table.evaluate((el) => el.scrollWidth <= el.parentElement.clientWidth + 1)).toBe(true);
});

function mutations(page) {
  return page.evaluate(() => JSON.parse(localStorage.getItem("cursor-byok.browser-preview.calls") || "[]")
    .filter(({ name }) => ["ClearProviderSpend", "ResetUsageMetrics"].includes(name)));
}

test("首页取消不写入，单站清除所有渠道，清空后保留余额", async ({ page }, info) => {
  await page.addInitScript(() => localStorage.setItem("cursor-byok.showStationBalance", "1"));
  await openSpend(page, "/", [spend("星河", "a", 1), spend("星河", "b", 2), spend("蓝海", "c", 4)]);
  const all = button(page, "清空站点消耗");
  await expect(all).toBeEnabled();
  await expect(page.getByText("USD 7.00", { exact: true })).toBeVisible();
  await expect(page.getByText(/CNY\s+76\.50/).first()).toBeVisible();
  await all.scrollIntoViewIfNeeded();
  await page.screenshot({ path: info.outputPath("home.png") });
  await all.click();
  await expect(page.getByText(/会话统计、请求明细和站点余额/)).toBeVisible();
  await button(page.getByRole("dialog", { name: "清空站点消耗？" }), "取消").click();
  expect(await mutations(page)).toEqual([]);
  await button(page, "清除星河的消耗").first().click();
  await expect(page.getByText("清除「星河」的消耗？")).toBeVisible();
  await page.screenshot({ path: info.outputPath("confirm.png"), animations: "disabled" });
  await button(page, "确认清除").click();
  await expect(button(page, "清除星河的消耗")).toHaveCount(0);
  await expect(button(page, "清除蓝海的消耗")).toBeEnabled();
  await expect(page.getByText("USD 4.00", { exact: true })).toHaveCount(2);
  await all.click();
  await button(page, "确认清除").click();
  await expect(page.getByText("暂无站点消耗数据")).toBeVisible();
  await expect(all).toBeDisabled();
  await expect(page.getByText(/CNY\s+76\.50/).first()).toBeVisible();
  expect(await mutations(page)).toEqual([
    { name: "ClearProviderSpend", args: [{ allStations: false, station: "星河", startUnixMs: 0, endUnixMs: 0 }] },
    { name: "ClearProviderSpend", args: [{ allStations: true, station: "", startUnixMs: 0, endUnixMs: 0 }] },
  ]);
});

test("会话分析清除近24小时后，范围外的消耗仍可查看", async ({ page }, info) => {
  await openSpend(page, "/metrics-detail", [
    spend("星河", "旧渠道", 7, 48 * 60), spend("星河", "新渠道", 2), spend("蓝海", "其他渠道", 1),
  ]);
  const all = button(page, "清空当前范围的站点消耗");
  await expandSpend(page);
  await expect(button(page, "清除星河的消耗")).toHaveCount(1);
  await expect(page.getByText("旧渠道")).toHaveCount(0);
  await all.scrollIntoViewIfNeeded();
  await page.screenshot({ path: info.outputPath("analytics.png") });
  await button(page, "清除星河的消耗").click();
  await expect(page.getByText(/当前时间范围/)).toBeVisible();
  await button(page, "确认清除").click();
  await expect(button(page, "清除星河的消耗")).toHaveCount(0);
  await expect(button(page, "清除蓝海的消耗")).toBeEnabled();
  await all.click();
  await button(page, "确认清除").click();
  await expect(page.getByText("暂无站点消耗数据")).toBeVisible();
  await button(page, "全部").click();
  await expect(page.getByText("旧渠道")).toBeVisible();
  await expect(page.getByText("新渠道")).toHaveCount(0);
  await expect(button(page, "清除蓝海的消耗")).toHaveCount(0);
  const calls = await mutations(page);
  expect(calls).toHaveLength(2);
  for (const { name, args: [scope] } of calls) {
    expect(name).toBe("ClearProviderSpend");
    expect(scope.endUnixMs - scope.startUnixMs).toBe(86_400_000);
  }
});

test("清除失败时保留站点数据，允许重试", async ({ page }) => {
  await openSpend(page, "/", [spend("星河", "a", 2)], { clearProviderSpendError: "磁盘写入失败" });
  const all = button(page, "清空站点消耗");
  await all.click();
  await button(page, "确认清除").click();
  await expect(page.getByText(/清除站点消耗失败/)).toBeVisible();
  await expect(button(page, "清除星河的消耗")).toBeEnabled();
  await expect(all).toBeEnabled();
  expect(await mutations(page)).toHaveLength(1);
});

test("自定义清除按本地自然日取值，起止日期没选全时不能误清全部", async ({ page }) => {
  const start = Date.parse("2025-09-01T00:00:00+08:00");
  const end = Date.parse("2025-09-02T00:00:00+08:00");
  await openSpend(page, "/metrics-detail", [
    { ...spend("前一天", "a", 1), atUnixMs: start - 1 },
    { ...spend("一天开始", "b", 2), atUnixMs: start },
    { ...spend("一天结束", "c", 3), atUnixMs: end - 1 },
    { ...spend("第二天", "d", 4), atUnixMs: end },
  ]);
  const all = button(page, "清空当前范围的站点消耗");
  await expandSpend(page);
  await button(page, "自定义").click();
  await expect(page.getByText("前一天", { exact: true })).toBeVisible();
  await expect(all).toBeDisabled();
  const dates = page.locator('input[type="date"]');
  await dates.first().fill("2025-09-01");
  await expect(all).toBeDisabled();
  await dates.last().fill("2025-09-01");
  await expect(all).toBeEnabled();
  await expect(button(page, "清除一天开始的消耗")).toBeVisible();
  await expect(button(page, "清除一天结束的消耗")).toBeVisible();
  await expect(button(page, "清除第二天的消耗")).toHaveCount(0);
  await all.click();
  await button(page, "确认清除").click();
  await expect(all).toBeDisabled();
  expect(await mutations(page)).toEqual([
    { name: "ClearProviderSpend", args: [{ allStations: true, station: "", startUnixMs: start, endUnixMs: end }] },
  ]);
  await button(page, "全部").click();
  await expect(button(page, "清除前一天的消耗")).toBeEnabled();
  await expect(button(page, "清除第二天的消耗")).toBeEnabled();
  await expect(button(page, "清除一天开始的消耗")).toHaveCount(0);
});

test("第九个站点也可以单独清除，其他站点继续显示", async ({ page }) => {
  await page.setViewportSize({ width: 900, height: 660 });
  await openSpend(page, "/", Array.from({ length: 9 }, (_, index) => spend("站点" + (index + 1), "a", 1)));
  await button(page, "清除站点9的消耗").click();
  await button(page, "确认清除").click();
  await expect(button(page, "清除站点9的消耗")).toHaveCount(0);
  await expect(button(page, "清除站点8的消耗")).toBeEnabled();
  await expect(page.getByText("USD 8.00", { exact: true })).toBeVisible();
});
