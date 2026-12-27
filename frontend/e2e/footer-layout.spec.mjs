import { expect, test } from "@playwright/test";
import { seedPreviewTestPlan } from "./helpers.mjs";

test("切换语言时同步更新辅助名称与提示，不用重启窗口", async ({ page }) => {
  await seedPreviewTestPlan(page, { grokBuildDetected: true });
  await page.goto("/");
  await page.getByRole("button", { name: "界面语言", exact: true }).click();
  await page.getByRole("option", { name: "English", exact: true }).click();
  const footer = page.locator("footer");
  await expect(footer.locator('button[aria-haspopup="listbox"]')).toHaveText("English");
  const buttons = page.locator("button[aria-label]");
  const labels = await buttons.evaluateAll((items) => items.map((item) => item.getAttribute("aria-label")));
  expect(labels).toEqual(expect.arrayContaining([
    "Interface Language", "Settings", "Collapse sidebar", "Close Window", "Grok Build local model",
  ]));
  await expect(footer.getByRole("button", { name: /Check for Updates/ })).toHaveAttribute("title", "Check for Updates");
  await expect(footer.getByRole("button", { name: "User Guide" })).toHaveAttribute("title", "User Guide");
  const gateway = footer.locator('[aria-live="polite"]').first();
  await expect(gateway).toHaveAttribute("title", (await gateway.innerText()).trim());
  const settings = page.getByRole("button", { name: "Settings", exact: true }).first();
  await expect(settings).not.toHaveAttribute("title");
  await page.getByRole("button", { name: "Collapse sidebar" }).click();
  await expect(settings).toHaveAttribute("title", "Settings");
  await footer.getByRole("button", { name: "Interface Language" }).click();
  await page.getByRole("option", { name: "简体中文", exact: true }).click();
  await expect(page.getByRole("button", { name: "设置", exact: true }).first()).toHaveAttribute("title", "设置");
  await expect(page.getByRole("button", { name: "Grok Build 本地模型" })).toBeVisible();
});

async function setFooterState(page, downloading) {
  await page.evaluate(async (active) => {
    const { appState } = await import("/src/state/appState.js");
    Object.assign(appState, {
      appVersion: "1.23.456",
      serviceRunning: false,
      servicePartiallyRunning: true,
      netProxyUsingSystem: true,
      updateState: active ? "downloading" : "idle",
      updateProgressPercent: active ? 100 : 0,
    });
    await document.fonts.ready;
  }, downloading);
}

async function checkFooter(footer, description) {
  const result = await footer.evaluate((bar) => {
    const bounds = bar.getBoundingClientRect();
    const buttons = [...bar.querySelectorAll("button")];
    // WebView 的辅助功能树能找到已被裁切的控件。再核对完整边界和实际点击命中对象。
    const blocked = buttons.filter((button) => {
      const rect = button.getBoundingClientRect();
      const target = document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2);
      return rect.left < bounds.left - 1 || rect.right > bounds.right + 1
        || rect.top < bounds.top || rect.bottom > bounds.bottom + 1
        || rect.width < 28 || !button.contains(target);
    });
    return {
      clipped: bar.scrollWidth > bar.clientWidth + 1 || bar.scrollHeight > bar.clientHeight + 1,
      truncated: [...bar.querySelectorAll(".status-text")].some((label) =>
        label.scrollHeight > label.clientHeight + 1 || label.scrollWidth > label.clientWidth + 1),
      blocked: blocked.map((b) => b.getAttribute("aria-label") || b.textContent.trim()),
    };
  });
  expect(result, description).toEqual({ clipped: false, truncated: false, blocked: [] });
}

for (const language of ["简体中文", "English", "日本語", "Русский"]) {
  test(`首页底栏的语言、更新和帮助入口在不同桌面宽度均可用 · ${language}`, async ({ page }) => {
    await seedPreviewTestPlan(page, { grokBuildDetected: true });
    await page.goto("/");
    const footer = page.locator("footer");
    const locale = footer.locator('button[aria-haspopup="listbox"]');
    await expect(locale).toHaveText("简体中文");
    // 先按正常入口切换语言，再缩到 Tauri 和 Wails 的最小主窗口尺寸。
    await locale.click();
    await page.getByRole("option", { name: language, exact: true }).click();
    await expect(locale).toHaveText(language);
    for (const [width, height] of [[900, 620], [960, 640], [1120, 760], [1600, 900]]) {
      await page.setViewportSize({ width, height });
      for (const downloading of [false, true]) {
        await setFooterState(page, downloading);
        await expect(footer.getByText("v1.23.456", { exact: true })).toBeInViewport({ ratio: 0.99 });
        if (downloading) await expect(footer.getByText("100%", { exact: true })).toBeInViewport({ ratio: 0.99 });
        await checkFooter(footer, `${language} ${width} × ${height} ${downloading ? "下载中" : "待检查"}`);
        await expect(footer.getByRole("button", { name: "GitHub" })).toBeInViewport({ ratio: 0.99 });
        await expect(locale).toBeInViewport({ ratio: 0.99 });
      }
    }
    await page.setViewportSize({ width: 900, height: 620 });
    await locale.click();
    await page.getByRole("option", { name: "简体中文", exact: true }).click();
    await expect(footer.getByRole("button", { name: "界面语言" })).toHaveText("简体中文");
    await setFooterState(page, false);
    await expect(footer.getByRole("button", { name: /检查更新/ })).toBeInViewport({ ratio: 0.99 });
    await expect(footer.getByRole("button", { name: "使用教程" })).toBeInViewport({ ratio: 0.99 });
  });
}
