import { expect, test } from "@playwright/test";
import { seedPreviewTestPlan } from "./helpers.mjs";

test("客户端启动错误经过桌面接口和弹窗两次处理后保留当前语言的操作提示", async ({ page }) => {
  await seedPreviewTestPlan(page, { grokBuildDetected: true });
  await page.goto("/");
  const messages = await page.evaluate(async () => {
    const { invokeOperation } = await import("/src/services/clientApi.js");
    const { toUserError } = await import("/src/utils/errorHumanizer.js");
    const { setLocale } = await import("/src/i18n/runtime.js");
    const present = async (operation, cause) => {
      const error = await invokeOperation(operation, [], () => Promise.reject(cause)).catch((reason) => reason);
      return [typeof error.userMessage, toUserError(error)];
    };
    const stopped = "请先启动本地服务，再从助手启动客户端";
    await setLocale("zh-CN");
    const zh = await present("LaunchCursor", stopped);
    await setLocale("en-US");
    const en = await present("RestartCursor", stopped);
    const auth = await present("TestModelAdapter", "HTTP 401");
    return { zh, en, auth };
  });
  expect(messages.zh).toEqual(["string", "请先启动本地服务，再从助手启动客户端。"]);
  expect(messages.en).toEqual(["string", "Start the local service, then launch the client from the assistant."]);
  expect(messages.auth).toEqual(["string", "The API key is invalid or has no remaining quota. Check the provider configuration."]);
});

test("检测到 Grok Build 时首页使用新版名称和原生模型选择器", async ({ page }) => {
  await seedPreviewTestPlan(page, { grokBuildDetected: true });
  await page.goto("/");
  await expect(page.getByRole("button", { name: "启动 Grok Build", exact: true })).toBeVisible();
  await expect(page.getByRole("button", { name: "Grok Build 本地模型", exact: true })).toHaveText("跟随客户端");
  await page.getByRole("button", { name: "Grok Build 操作", exact: true }).click();
  await expect(page.getByRole("menuitem", { name: "重启 Grok Build" })).toBeVisible();
});

test("Grok Build 官方服务与本地模型可同时启用，也能退回兼容模式", async ({ page }) => {
  await seedPreviewTestPlan(page, {});
  await page.goto("/settings?category=cursor-service");
  const selector = page.getByRole("button", { name: "Grok Build 接入方式", exact: true });
  const setting = () => page.evaluate(async () => {
    const { LoadUserConfig } = await import("/src/services/browserBindings.js");
    const { mode, grokBuildMode } = (await LoadUserConfig()).routing;
    return { mode, grokBuildMode };
  });
  await expect(selector).toHaveText("本地模型");
  for (const [label, value] of [["本地模型 + 官方服务", "connected"], ["兼容模式", "compat"], ["本地模型", "native"]]) {
    await selector.click();
    await page.getByRole("option", { name: label, exact: true }).click();
    await expect.poll(setting).toEqual({ mode: "local", grokBuildMode: value });
    await expect(selector).toHaveText(label);
    const binding = page.getByRole("button", { name: "Grok Build 本地模型", exact: true });
    if (value === "compat") {
      await expect(binding).toContainText("Demo GPT");
    } else if (value === "connected") {
      await expect(binding).toHaveText("跟随客户端");
      await binding.click();
      await page.getByRole("option", { name: /Demo Gemini/ }).click();
      await expect(binding).toContainText("Demo Gemini");
      await expect.poll(() => page.evaluate(async () => {
        const { LoadUserConfig } = await import("/src/services/browserBindings.js");
        return (await LoadUserConfig()).routing.grokBuildModelID;
      })).toEqual("preview-demo-gemini");
      await page.getByRole("button", { name: "首页", exact: true }).first().click();
      await expect(page).toHaveURL(/\/$/);
      await expect(page.getByText("Grok Build 本地模型", { exact: true })).toBeVisible();
      await expect(binding).toContainText("Demo Gemini");
      await binding.click();
      await page.getByRole("option", { name: /Demo GPT/ }).click();
      await expect(binding).toContainText("Demo GPT");
      await page.getByRole("button", { name: "设置", exact: true }).first().click();
      await expect(page).toHaveURL(/\/settings/);
      await expect(page.getByRole("button", { name: /服务与模型/ })).toBeVisible();
      await page.getByRole("button", { name: /服务与模型/ }).press("Enter");
      await page.getByRole("menuitem", { name: /Cursor 与服务/ }).press("Enter");
      await expect(selector).toHaveText("本地模型 + 官方服务");
      await expect(binding).toContainText("Demo GPT");
    } else {
      await expect(binding).toContainText("Demo GPT");
      await binding.click();
      await page.getByRole("option", { name: "跟随客户端", exact: true }).click();
      await expect(binding).toHaveText("跟随客户端");
    }
  }
});
