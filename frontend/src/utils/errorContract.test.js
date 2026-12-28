import test from "node:test";
import assert from "node:assert/strict";

import {
  normalizeClientError,
  serviceErrorMessage,
  safeErrorLogAttributes,
  summarizePayload,
} from "./errorContract.js";

test("启动和重启客户端时，保留可操作的本地服务提示", () => {
  for (const operation of ["LaunchCursor", "RestartCursor"]) {
    const error = normalizeClientError("请先启动本地服务，再从助手启动客户端", { operation });
    assert.equal(error.code, "local_service_required");
    assert.equal(error.disposition, "blocked");
    assert.equal(error.userMessage, "请先启动本地服务，再从助手启动客户端。");
    assert.equal(normalizeClientError(error).userMessage, error.userMessage);
  }
});

test("启动错误区分无效路径、退出未完成和代理配置，且不回显系统详情", () => {
  const cases = [
    ["指定的 Cursor 路径无效，请检查安装位置", "client_path_invalid", /安装路径/],
    ["未检测到 Cursor 安装路径，请在设置中选择客户端", "client_path_invalid", /安装路径/],
    ["未检测到安装路径，请在设置中指定 Cursor.exe", "client_path_invalid", /安装路径/],
    ["指定的 Cursor 路径无效：C:\\private\\401\\Cursor.exe", "client_path_invalid", /安装路径/],
    ["客户端仍在运行，请保存工作并完全退出后再启动。", "client_still_running", /保存工作/],
    ["Grok Build 未能在 15s 内退出，请检查未保存的工作并手动退出后重试", "client_still_running", /保存工作/],
    ["启动客户端需要可用的本地代理端口和证书", "local_proxy_invalid", /证书/],
  ];
  for (const [cause, code, hint] of cases) {
    const error = normalizeClientError(new Error(cause), { operation: "RestartCursor" });
    assert.equal(error.code, code);
    assert.equal(error.statusCode, 0);
    assert.equal(error.disposition, "blocked");
    assert.match(error.userMessage, hint);
    assert.doesNotMatch(error.userMessage, /private|401/);
  }
});

test("客户端启动提示不匹配其他操作，也不透传未知的底层错误", () => {
  const other = normalizeClientError("请先启动本地服务，再从助手启动客户端", { operation: "TestModel" });
  const unknown = normalizeClientError(new Error("启动客户端失败：C:\\private\\app token=local-secret"), { operation: "LaunchCursor" });
  assert.equal(other.code, "internal_error");
  assert.equal(unknown.code, "internal_error");
  assert.doesNotMatch(unknown.userMessage, /private|local-secret/);
  assert.doesNotMatch(unknown.technicalMessage, /local-secret/);
});

test("启动本地服务时识别两端的端口冲突，不把地址或端口当作 HTTP 状态", () => {
  for (const addr of ["127.0.0.1:401", "[::1]:8899", "localhost:9123"]) {
    const message = `本地监听地址 ${addr} 已被占用。`;
    for (const raw of [message, `${message}请检查系统托盘，退出重复运行的助手或释放该端口后重试。`]) {
      const err = normalizeClientError(new Error(raw), { operation: "StartProxy" });
      assert.equal(err.code, "local_address_in_use");
      assert.equal(err.statusCode, 0);
      assert.equal(err.disposition, "blocked");
      assert.ok(err.userMessage.includes(addr));
      assert.match(err.userMessage, /释放.*端口/);
      assert.equal(serviceErrorMessage(raw), err.userMessage);
      for (const operation of ["LaunchCursor", "RestartCursor"]) {
        for (const prefix of ["", "启动 Cursor 失败: 启动本地代理失败: "]) {
          const launch = normalizeClientError(prefix + raw, { operation });
          assert.equal(launch.code, "local_address_in_use");
          assert.equal(launch.userMessage, err.userMessage);
        }
      }
      assert.notEqual(normalizeClientError(raw, { operation: "TestModel" }).code, err.code);
    }
  }
});

test("首页保留其他服务错误的排查信息并隐藏凭证", () => {
  assert.equal(serviceErrorMessage(""), "");
  assert.equal(serviceErrorMessage("证书文件损坏"), "证书文件损坏");
  assert.doesNotMatch(serviceErrorMessage("本地监听地址 token=demo-secret 已被占用。"), /demo-secret/);
});

test("classifies timeout as retryable", () => {
  const error = normalizeClientError(new Error("request timeout"), { operation: "LoadState" });

  assert.equal(error.code, "timeout");
  assert.equal(error.kind, "timeout");
  assert.equal(error.disposition, "retryable");
  assert.equal(error.operation, "LoadState");
});

test("classifies authentication failure as blocked", () => {
  const error = normalizeClientError({ statusCode: 401, message: "invalid api key" });

  assert.equal(error.code, "authentication_required");
  assert.equal(error.disposition, "blocked");
  assert.equal(error.statusCode, 401);
});

test("recognizes workspace MCP trust as a stable user action requirement", () => {
  const error = normalizeClientError(new Error(
    "mcp_workspace_trust_required: workspace MCP server requires explicit trust",
  ));

  assert.equal(error.code, "mcp_workspace_trust_required");
  assert.equal(error.kind, "authorization");
  assert.equal(error.disposition, "user_action_required");
});

test("preserves structured backend fields", () => {
  const error = normalizeClientError({
    code: "provider_rate_limited",
    kind: "rate_limit",
    disposition: "retryable",
    userMessage: "稍后重试",
    technicalMessage: "status=429",
    traceId: "req-123",
    retryAfterMs: 1200,
  });

  assert.equal(error.traceId, "req-123");
  assert.equal(error.retryAfterMs, 1200);
  assert.equal(error.technicalMessage, "status=429");
});

test("summarizes payload without leaking secrets or full prompts", () => {
  const summary = summarizePayload({
    apiKey: "sk-secret",
    nested: { authorization: "Bearer secret", model: "gpt-test" },
    prompt: "private prompt",
    items: [1, 2, 3, 4, 5, 6],
  });

  assert.equal(summary.apiKey, "[redacted]");
  assert.equal(summary.nested.authorization, "[redacted]");
  assert.equal(summary.nested.model, "gpt-test");
  assert.equal(summary.prompt, "[redacted]");
  assert.deepEqual(summary.items, { type: "array", length: 6 });
});

test("does not expose sensitive technical message to the user", () => {
  const error = normalizeClientError(new Error("Authorization: Bearer sk-secret"));

  assert.equal(error.userMessage, "服务发生异常，请重试或导出诊断信息");
  assert.doesNotMatch(error.technicalMessage, /sk-secret/);
});

test("redacts secret values from URL query parameters", () => {
  const error = normalizeClientError(new Error("request failed https://api.example.test/v1?token=secret-token&model=test"));

  assert.doesNotMatch(error.technicalMessage, /secret-token/);
  assert.match(error.technicalMessage, /token=\[redacted\]/);
  assert.match(error.technicalMessage, /model=test/);
});

test("safe log attributes exclude raw messages and causes", () => {
  const attributes = safeErrorLogAttributes(new Error("prompt=private apiKey=sk-secret"), {
    operation: "ui.render",
    traceId: "trace-safe",
  });

  assert.deepEqual(attributes, {
    operation: "ui.render",
    code: "internal_error",
    kind: "internal",
    disposition: "fatal",
    statusCode: 0,
    traceId: "trace-safe",
  });
  assert.doesNotMatch(JSON.stringify(attributes), /private|sk-secret/);
});

test("maps backend model catalog network failure to retryable network error", () => {
  const error = normalizeClientError(new Error(
    "所有模型目录候选地址均失败：模型目录网络请求失败: dial tcp 127.0.0.1:7890: connect: connection refused",
  ));

  assert.equal(error.code, "network_error");
  assert.equal(error.kind, "network");
  assert.equal(error.disposition, "retryable");
});

test("maps backend network wording in Chinese to network error", () => {
  const error = normalizeClientError(new Error("模型目录网络请求失败"));

  assert.equal(error.code, "network_error");
  assert.equal(error.disposition, "retryable");
});

test("maps backend model catalog auth failure via HTTP status in text", () => {
  const error = normalizeClientError(new Error(
    "模型列表鉴权失败（HTTP 401），请检查访问密钥是否有效、是否有模型列表权限",
  ));

  assert.equal(error.code, "authentication_required");
  assert.equal(error.kind, "authentication");
  assert.equal(error.disposition, "blocked");
  assert.equal(error.statusCode, 401);
});
