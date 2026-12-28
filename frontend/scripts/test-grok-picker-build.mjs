// 只加载生产构建的本地文件。拦截 Wails HTTP 消息，验证真实运行时能收发 Go 端约定的菜单格式。
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { chromium } from "@playwright/test";

const base = new URL("../dist/", import.meta.url);
const origin = "https://picker.test";
const browser = await chromium.launch({ headless: true });
try {
  const page = await browser.newPage({ viewport: { width: 493, height: 290 }, locale: "zh-CN" });
  page.setDefaultTimeout(8000);
  const errors = [];
  const actions = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.addInitScript(() => {
    window.chrome ??= {};
    window.runtimeReadyCount = 0;
    window.chrome.webview = {
      postMessage(message) {
        if (message === "wails:runtime:ready") window.runtimeReadyCount++;
      },
    };
  });
  await page.route("**/*", async (route) => {
    const request = route.request();
    const { pathname, origin: source } = new URL(request.url());
    if (source !== origin) {
      errors.push("发现外部请求");
      return route.abort();
    }
    if (pathname === "/wails/runtime" && request.method() === "POST") {
      const { args } = request.postDataJSON();
      if (args?.name === "grok-picker:action") actions.push(JSON.parse(args.data));
      return route.fulfill({ json: false });
    }
    if (pathname === "/grok-picker.html" || /^\/assets\/[A-Za-z0-9_-]+\.(js|css)$/.test(pathname)) {
      return route.fulfill({ path: fileURLToPath(new URL(pathname.slice(1), base)) });
    }
    if (pathname === "/wails/runtime.js") errors.push("选模窗口加载了第二份 Wails 运行时");
    return route.fulfill({ status: 404, body: "" });
  });
  const first = page.waitForRequest((r) => r.url().endsWith("/wails/runtime") && r.postData()?.includes("grok-picker:action"));
  await page.goto(origin + "/grok-picker.html");
  await first;
  await page.waitForLoadState("networkidle");
  assert.deepEqual(actions, [{ kind: "ready" }]);
  assert.equal(await page.evaluate(() => window.runtimeReadyCount), 1);
  assert.deepEqual(errors, []);
  const open = async (token, current) => {
    await page.evaluate((data) => window._wails.dispatchWailsEvent({ name: "grok-picker:open", data }), {
      token, current, chat: true, above: true, dark: false, left: false,
      models: ["demo-1", "demo-2"].map((name) => ({ name, detail: "示例", effort: "Medium", levels: ["Low", "Medium", "High"] })),
    });
    await page.locator(".primary").waitFor();
  };
  await open("local-1", -1);
  await page.getByRole("textbox").waitFor();
  assert.equal(await page.getByRole("menuitemradio").count(), 3);
  await page.getByRole("textbox").fill("demo-2");
  await page.keyboard.press("Enter");
  await page.waitForLoadState("networkidle");
  await open("local-2", 1);
  await page.locator(".primary button").last().click();
  await page.getByRole("menuitemradio", { name: "High" }).click();
  await page.waitForLoadState("networkidle");
  assert.deepEqual(actions.slice(1), [
    { token: "local-1", kind: "model", index: 1, level: -1 },
    { token: "local-2", kind: "level", index: 1, level: 2 },
  ]);
  assert.deepEqual(errors, []);
  console.log("生产选模页面通过 Wails 收发测试，未访问外部服务");
} finally {
  await browser.close();
}
