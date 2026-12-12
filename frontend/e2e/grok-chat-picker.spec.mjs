import { expect, test } from "@playwright/test";
import { seedPreviewTestPlan } from "./helpers.mjs";

test("对话选模在首页与设置间同步，切回时保留原先固定的模型", async ({ page }) => {
  await seedPreviewTestPlan(page, { grokBuildDetected: true });
  await page.goto("/");
  const mode = (name) => page.getByRole("button", { name, exact: true });
  const select = mode("Grok Build 本地模型");
  await expect(mode("助手选模")).toHaveAttribute("aria-pressed", "true");
  await select.click();
  await page.getByRole("option", { name: /Demo Gemini/ }).click();
  await expect(select).toContainText("Demo Gemini");
  await mode("对话选模").click();
  await expect(mode("对话选模")).toHaveAttribute("aria-pressed", "true");
  const guidance = page.getByText(/点击输入框右下角的模型名/);
  await expect(guidance).toBeVisible();
  await expect(page.getByText(/菜单锁定时发送/)).toHaveCount(0);
  await expect(select).toContainText("Demo Gemini");
  const routing = () => page.evaluate(async () => {
    const { LoadUserConfig } = await import("/src/services/browserBindings.js");
    return (await LoadUserConfig()).routing;
  });
  await expect.poll(routing).toMatchObject({ grokBuildChatPicker: true, grokBuildModelID: "preview-demo-gemini" });
  await page.getByRole("button", { name: "设置", exact: true }).first().click();
  await page.getByRole("button", { name: /服务与模型/ }).press("Enter");
  await page.getByRole("menuitem", { name: /Cursor 与服务/ }).press("Enter");
  await expect(mode("对话选模")).toHaveAttribute("aria-pressed", "true");
  await expect(guidance).toBeVisible();
  await mode("助手选模").click();
  await expect(guidance).toHaveCount(0);
  await expect.poll(routing).toMatchObject({ grokBuildChatPicker: false, grokBuildModelID: "preview-demo-gemini" });
  await expect(select).toContainText("Demo Gemini");
});
