import { expect, test } from "@playwright/test";
import { basePreviewConfig, seedPreviewTestPlan } from "./helpers.mjs";

const button = (page, name) => page.getByRole("button", { name, exact: true });
const routing = (page) => page.evaluate(async () => {
  const { LoadUserConfig } = await import("/src/services/browserBindings.js");
  return (await LoadUserConfig()).routing;
});

function originalConfig() {
  return {
    ...basePreviewConfig(),
    routing: {
      mode: "local",
      grokBuildMode: "connected",
      grokBuildChatPicker: false,
      grokBuildModelID: "preview-demo-gemini",
    },
  };
}

test("原账号和本地资料保留各自的模型，首页与设置同步", async ({ page }) => {
  await seedPreviewTestPlan(page, { grokBuildDetected: true }, originalConfig());
  await page.goto("/");
  const model = button(page, "Grok Build 本地模型");
  const account = button(page, "原账号");
  const local = button(page, "本地资料");
  await expect(account).toHaveAttribute("aria-pressed", "true");
  await expect(model).toContainText("Demo Gemini");
  await local.click();
  await expect(local).toHaveAttribute("aria-pressed", "true");
  await expect(button(page, "助手选模")).toHaveCount(0);
  await expect(model).toContainText("Demo Gemini");
  await model.click();
  await page.getByRole("option", { name: /Demo GPT/ }).click();
  await expect(model).toContainText("Demo GPT");
  await expect.poll(() => routing(page)).toMatchObject({
    ...originalConfig().routing, grokBuildProfile: "local", grokBuildLocalModelID: "preview-demo-openai",
  });
  await button(page, "设置").first().click();
  await page.getByRole("button", { name: /服务与模型/ }).press("Enter");
  await page.getByRole("menuitem", { name: /Cursor 与服务/ }).press("Enter");
  await expect(local).toHaveAttribute("aria-pressed", "true");
  await expect(model).toContainText("Demo GPT");
  await expect(button(page, "Grok Build 接入方式")).toHaveCount(0);
  await account.click();
  await expect(account).toHaveAttribute("aria-pressed", "true");
  await expect(button(page, "Grok Build 接入方式")).toHaveText("本地模型 + 官方服务");
  await expect(button(page, "助手选模")).toHaveAttribute("aria-pressed", "true");
  await expect(model).toContainText("Demo Gemini");
  await expect.poll(() => routing(page)).toMatchObject({
    ...originalConfig().routing, grokBuildProfile: "account", grokBuildLocalModelID: "preview-demo-openai",
  });
  await local.click();
  await expect(model).toContainText("Demo GPT");
});

test("客户端运行时停止服务先提醒登录依赖，取消后可以继续使用", async ({ page }) => {
  await seedPreviewTestPlan(page, { grokBuildDetected: true, grokBuildRunning: true }, originalConfig());
  await page.goto("/");
  const toggle = page.locator('[data-tour-target="home-service-toggle"]');
  await expect(toggle).toContainText("关闭服务");
  await toggle.click();
  await expect(page.getByText(/关闭服务后.*登录/)).toBeVisible({ timeout: 3000 });
  await button(page.getByRole("dialog"), "取消").click();
  await expect(toggle).toContainText("关闭服务");
  await toggle.click();
  await button(page, "仍然关闭").click();
  await expect(toggle).toContainText("启动服务");
});

test("已登录的客户端仍在运行时，启动按钮提供正常重启接入并允许取消", async ({ page }) => {
  await seedPreviewTestPlan(page, { grokBuildDetected: true, grokBuildRunning: true }, originalConfig());
  await page.goto("/");
  await button(page, "启动 Grok Build").click();
  await expect(button(page, "重启")).toBeVisible({ timeout: 3000 });
  await button(page.getByRole("dialog"), "取消").click();
  await expect(button(page, "启动 Grok Build")).toBeEnabled();
  await button(page, "启动 Grok Build").click();
  await button(page, "重启").click();
  await expect(page.getByText("重启完成", { exact: true })).toBeVisible();
  await expect(button(page, "原账号")).toHaveAttribute("aria-pressed", "true");
});

test("资料保存失败时保留原账号和已选模型", async ({ page }) => {
  await seedPreviewTestPlan(page, { grokBuildDetected: true, saveConfigFailure: true }, originalConfig());
  await page.goto("/");
  await button(page, "本地资料").click();
  await expect(page.getByRole("alert").filter({ hasText: "资料保存失败" })).toBeVisible();
  await expect(button(page, "原账号")).toHaveAttribute("aria-pressed", "true");
  await expect(button(page, "Grok Build 本地模型")).toContainText("Demo Gemini");
  await expect.poll(() => routing(page)).toMatchObject(originalConfig().routing);
});

test("客户端运行时允许稍后重启，切回原账号仍可确认重启", async ({ page }) => {
  await seedPreviewTestPlan(page, { grokBuildDetected: true, grokBuildRunning: true }, originalConfig());
  await page.goto("/");
  await button(page, "本地资料").click();
  await expect(button(page, "立即重启")).toBeVisible();
  await button(page, "稍后重启").click();
  await expect(button(page, "本地资料")).toHaveAttribute("aria-pressed", "true");
  await button(page, "原账号").click();
  await button(page, "立即重启").click();
  await expect(page.getByText("Grok Build 已重新启动。").first()).toBeVisible();
  await expect(button(page, "原账号")).toHaveAttribute("aria-pressed", "true");
});

test("资料选择和长模型名在宽窄窗口都可见", async ({ page }, info) => {
  const config = originalConfig();
  const name = "deepseek-v4.1-flash-1017";
  config.modelAdapters[0].displayName = name;
  config.modelAdapters[0].groupName = "用于测试长名称的本地渠道";
  config.routing.grokBuildProfile = "local";
  config.routing.grokBuildLocalModelID = config.modelAdapters[0].id;
  await seedPreviewTestPlan(page, { grokBuildDetected: true }, config);
  await page.goto("/");
  const model = button(page, "Grok Build 本地模型");
  const group = page.getByRole("group", { name: "Grok Build 资料" });
  const card = group.locator("../../..");
  for (const width of [1160, 780]) {
    await page.setViewportSize({ width, height: 800 });
    await expect(model).toContainText(name);
    await expect(button(page, "本地资料")).toHaveAttribute("aria-pressed", "true");
    await expect(button(page, "原账号")).toBeInViewport();
    await expect(model).toBeInViewport();
    await card.screenshot({ path: info.outputPath("profile-" + width + ".png"), animations: "disabled" });
    const label = model.getByText(name, { exact: true });
    await expect(label).toHaveCount(1);
    expect(await label.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
    expect(await card.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
  }
});

test("同名模型按渠道区分，切回时保留原账号模型", async ({ page }) => {
  const config = originalConfig();
  for (const [i, adapter] of config.modelAdapters.entries()) {
    adapter.displayName = "DeepSeek";
    adapter.groupName = i === 0 ? "渠道一" : "渠道二";
  }
  await seedPreviewTestPlan(page, { grokBuildDetected: true }, config);
  await page.goto("/");
  const model = button(page, "Grok Build 本地模型");
  await button(page, "本地资料").click();
  await expect(model).toContainText("DeepSeek · 渠道二");
  await model.click();
  await page.getByRole("option", { name: "DeepSeek · 渠道一" }).click();
  await expect(model).toContainText("DeepSeek · 渠道一");
  await button(page, "原账号").click();
  await expect(model).toContainText("DeepSeek · 渠道二");
});
