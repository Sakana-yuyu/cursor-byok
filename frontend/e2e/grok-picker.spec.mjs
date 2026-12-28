import { expect, test } from "@playwright/test";

const models = ["gpt-6.1-sol", "gpt-6.2-sol", "deepseek-v4.1-flash-1017"].map((name, i) => ({
  name,
  detail: i === 2 ? "DeepSeek" : "OpenAI",
  effort: i === 2 ? "High" : "Medium",
  levels: ["Disabled", "Low", "Medium", "High", "Extra High", "Turbo", "Max"],
}));
const data = { token: "test-1", left: false, dark: false, above: false, chat: true, current: -1, models };

test("输入框入口在副屏实测尺寸内显示有效模型，点击后可以搜索并选择", async ({ page }) => {
  await prepare(page, "zh-CN", 183, 24);
  await page.evaluate((detail) => window.dispatchEvent(new CustomEvent("grok-picker:open", { detail })), {
    ...data, trigger: true, defaultName: models[1].name,
  });
  const button = page.getByRole("button", { name: "Grok Build 本地模型" });
  await expect(button).toHaveText(models[1].name);
  await expect(button).toBeVisible();
  expect(await button.boundingBox()).toEqual({ x: 0, y: 0, width: 183, height: 24 });
  await button.click();
  await expectAction(page, "open");
  await page.setViewportSize({ width: 496, height: 362 });
  await open(page, { token: "after-click", left: true, dark: true, showModels: true });
  await expect(page.getByRole("textbox")).toBeFocused();
  await expect(page.getByRole("menuitemradio")).toHaveCount(4);
  await page.getByRole("textbox").fill("deepseek");
  await page.getByRole("textbox").press("Enter");
  await expectAction(page, "model", 2, -1, "after-click");
});

async function open(page, options = {}) {
  await page.evaluate((detail) => window.dispatchEvent(new CustomEvent("grok-picker:open", { detail })), { ...data, ...options });
  await expect(page.locator(".primary")).toBeVisible();
}
async function prepare(page, locale = "zh-CN", width = 493, height = 290) {
  await page.setViewportSize({ width, height });
  await page.addInitScript((value) => {
    localStorage.setItem("cursor-client:locale:v1", value);
    localStorage.setItem("cursor-client:locale-source:v1", "manual");
    window.actions = [];
    window.addEventListener("grok-picker:action", (e) => { window.actions.push(JSON.parse(e.detail)); });
  }, locale);
  await page.goto("/grok-picker.html");
  await expect.poll(() => page.evaluate(() => window.actions[0]?.kind), { timeout: 8000 }).toBe("ready");
}
const latest = (page) => page.evaluate(() => window.actions.at(-1));
const expectAction = async (page, kind, index = -1, level = -1, token = "test-1") => {
  await expect(page.locator(".picker")).toHaveCount(0);
  expect(await latest(page)).toEqual({ token, kind, index, level });
};

test("双层菜单与参考图位置一致，按名称搜索后保留真实模型序号", async ({ page }, info) => {
  await prepare(page, "en-US");
  await open(page);
  await expect(page.getByRole("menuitem", { name: /Model.*Auto/ })).toBeVisible();
  await page.locator(".primary [data-item]").first().hover();
  const left = await page.locator(".primary").boundingBox();
  const right = await page.locator(".secondary").boundingBox();
  expect(left.width).toBe(228);
  expect(right.x).toBeGreaterThan(left.x + left.width - 5);
  expect(right.y).toBeCloseTo(left.y + 15, 0);
  expect(right.y + right.height).toBeLessThanOrEqual(290);
  await expect(page.getByRole("menuitemradio", { name: "Auto" })).toHaveAttribute("aria-checked", "true");
  await expect(page.getByText("More Models", { exact: true })).toBeVisible();
  await expect(page.getByText("Medium")).toHaveCount(2);
  expect(await page.locator(".scroll").evaluate((el) => el.scrollHeight - el.clientHeight)).toBe(0);
  await page.screenshot({ path: info.outputPath("auto.png") });
  const search = page.getByRole("textbox", { name: "Search models" });
  await search.fill("NOT_A_MODEL");
  await expect(page.getByRole("status")).toHaveText("No matching models");
  await search.fill("DeEp");
  await expect(page.getByRole("menuitemradio")).toHaveCount(1);
  await page.getByRole("menuitemradio").click();
  await expectAction(page, "model", 2);
});

test("当前模型、推理强度和 Auto 逐项生效", async ({ page }, info) => {
  await prepare(page);
  await open(page, { current: 2, above: true });
  await page.getByRole("menuitem", { name: /模型.*deepseek/ }).click();
  await expect(page.getByRole("menuitemradio", { name: /deepseek/ })).toHaveAttribute("aria-checked", "true");
  await expect(page.getByRole("textbox")).toBeFocused();
  await page.screenshot({ path: info.outputPath("current.png") });
  await page.getByRole("menuitem", { name: /推理强度/ }).hover();
  await expect(page.getByRole("menuitemradio", { name: "High", exact: true })).toHaveAttribute("aria-checked", "true");
  await page.getByRole("menuitemradio", { name: "Turbo" }).click();
  await expectAction(page, "level", 2, 5);
  await open(page, { token: "other", current: 1, chat: false });
  await page.getByRole("menuitem", { name: /模型.*gpt/ }).hover();
  await page.getByRole("menuitemradio", { name: "Auto" }).click();
  await expectAction(page, "auto", -1, -1, "other");
});

test("键盘支持搜索、方向键、回退、关闭和重新打开", async ({ page }) => {
  await prepare(page);
  await open(page);
  await page.keyboard.press("ArrowRight");
  await expect(page.getByRole("textbox")).toBeFocused();
  await page.keyboard.type("6.2");
  await page.keyboard.press("Enter");
  await expectAction(page, "model", 1);
  await open(page, { token: "next" });
  await page.keyboard.press("ArrowRight");
  await page.getByRole("textbox").fill("xyz");
  await page.keyboard.press("Escape");
  await expect(page.getByRole("textbox")).toHaveValue("");
  await page.keyboard.press("Escape");
  await expect(page.getByRole("textbox")).toHaveCount(0);
  await page.keyboard.press("Escape");
  await expectAction(page, "dismiss", -1, -1, "next");
  await open(page);
  await page.keyboard.press("ArrowRight");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Enter");
  await expectAction(page, "model", 0);
});

test("边缘向左上翻，深色和很长的名称不遮挡操作", async ({ page }, info) => {
  await prepare(page, "zh-CN", 493, 322);
  await page.addStyleTag({ content: "body { background: #171717 }" });
  await open(page, {
    dark: true, left: true, above: true, current: 1, chat: false,
    models: [...models, { ...models[0], name: "很长的模型名".repeat(10) }],
  });
  await page.locator(".primary [data-item]").first().hover();
  const root = await page.locator(".primary").boundingBox();
  const sub = await page.locator(".secondary").boundingBox();
  expect(sub.x).toBeLessThan(root.x);
  expect(sub.y).toBeGreaterThanOrEqual(0);
  expect(sub.y + sub.height).toBeLessThan(root.y + root.height);
  expect(await page.locator(".scroll").evaluate((el) => el.scrollWidth === el.clientWidth)).toBeTruthy();
  expect(await page.locator(".scroll").evaluate((el) => el.scrollHeight - el.clientHeight)).toBe(0);
  const longRow = page.getByRole("menuitemradio", { name: /很长的模型名/ });
  expect(await longRow.locator(".effort span").evaluate((el) => el.scrollWidth === el.clientWidth)).toBeTruthy();
  await expect(longRow).toHaveAttribute("title", /很长的模型名.*Medium/);
  await page.screenshot({ path: info.outputPath("dark.png") });
  await page.getByRole("menuitem", { name: "更多模型" }).click();
  await expectAction(page, "more");
});

test("窄屏有返回键时也能完整显示前三个模型", async ({ page }) => {
  await prepare(page, "zh-CN", 340, 307);
  await open(page);
  await page.locator(".primary [data-item]").first().click();
  expect(await page.locator(".scroll").evaluate((el) => el.scrollHeight - el.clientHeight)).toBe(0);
  await page.getByRole("menuitemradio", { name: /deepseek/ }).click();
  await expectAction(page, "model", 2);
});

test("窄屏菜单可返回，并能选中列表末尾的渠道", async ({ page }) => {
  await prepare(page, "zh-CN", 308, 262);
  const list = Array.from({ length: 60 }, (_, index) => ({ ...models[0], name: "渠道 " + index }));
  await open(page, { models: list });
  await page.locator(".primary [data-item]").first().click();
  await expect(page.locator(".primary")).toBeHidden();
  await page.getByRole("button", { name: "返回模型菜单" }).click();
  await expect(page.locator(".primary")).toBeVisible();
  await page.locator(".primary [data-item]").first().click();
  await page.getByRole("menuitemradio", { name: /渠道 59/ }).click();
  await expectAction(page, "model", 59);
});
