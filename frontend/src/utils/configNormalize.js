import { asArray, asBoolean, asPositiveInteger, asString } from "@/utils/valueCast";
import { dedupeModelAdapters } from "@/utils/modelAdapter";
import { normalizeDelegationExecutorPolicy } from "./delegationExecutorConfig.js";

const SUPPORTED_ROUTE_MODES = new Set(["local", "upstream"]);
const DEFAULT_MIRROR_CAPTURE_HOSTS = [
  "api.openai.com",
  "api.anthropic.com",
  "generativelanguage.googleapis.com",
];
export function normalizeRouteMode(value) {
  const normalized = asString(value).toLowerCase();
  return SUPPORTED_ROUTE_MODES.has(normalized) ? normalized : "local";
}

export function normalizeGrokBuildMode(value) {
  const mode = asString(value).trim().toLowerCase();
  return mode === "connected" || mode === "compat" ? mode : "native";
}

const SUPPORTED_COMPUTER_USE_MODES = new Set(["desktop", "browser"]);
export function normalizeComputerUseMode(value) {
  const normalized = asString(value).toLowerCase();
  return SUPPORTED_COMPUTER_USE_MODES.has(normalized) ? normalized : "desktop";
}

// normalizeComputerUse 归一化 ComputerUse 执行模式配置（与后端 ComputerUseConfig 对齐）。
export function normalizeComputerUse(source) {
  const raw = source && typeof source === "object" ? source : {};
  const browserStartURL = asString(raw.browserStartURL || raw.browserStartUrl).trim();
  return {
    mode: normalizeComputerUseMode(raw.mode),
    browserStartURL: browserStartURL || "about:blank",
  };
}

export function validateConfigPayload(payload) {
  const mode = payload?.routing?.mode;
  if (!SUPPORTED_ROUTE_MODES.has(mode)) {
    return "运行模式仅支持 local 或 upstream";
  }
  if (payload?.externalApi?.enabled && !asString(payload.externalApi.apiKey).trim()) {
    return "启用 External API 前请先填写本机 API Key";
  }
  return "";
}

export function normalizeLocalResponseCache(source) {
  const raw = source && typeof source === "object" ? source : {};
  return {
    enabled: asBoolean(raw.enabled),
    ttlSeconds: asPositiveInteger(raw.ttlSeconds),
    maxEntries: asPositiveInteger(raw.maxEntries),
    persist: asBoolean(raw.persist, true),
  };
}

// 本机 External API 配置：API Key 只存在后端配置，不写入前端 localStorage 快照。
export function normalizeExternalAPI(source) {
  const raw = source && typeof source === "object" ? source : {};
  return {
    enabled: asBoolean(raw.enabled),
    apiKey: asString(raw.apiKey).trim(),
  };
}

export function normalizeMirrorCapture(source) {
  const raw = source && typeof source === "object" ? source : {};
  const hosts = [...new Set(asArray(raw.hosts).map((value) => asString(value).trim()).filter(Boolean))];
  return {
    enabled: asBoolean(raw.enabled),
    protocolFidelity: asBoolean(raw.protocolFidelity),
    hosts: hosts.length > 0 ? hosts : [...DEFAULT_MIRROR_CAPTURE_HOSTS],
  };
}

export function normalizeDelegation(source) {
  const raw = source && typeof source === "object" ? source : {};
  const executorPolicy = normalizeDelegationExecutorPolicy(raw);
  const groups = asArray(raw.groups).map((item, index) => {
    const group = item && typeof item === "object" ? item : {};
    const modelIDs = [...new Set(asArray(group.modelIDs || group.modelIds).map((value) => asString(value)).filter(Boolean))];
    const defaultModelID = asString(group.defaultModelID || group.defaultModelId);
    return {
      id: asString(group.id) || `delegation-group-${index + 1}`,
      name: asString(group.name) || String(`委派模型组 ${index + 1}`),
      enabled: asBoolean(group.enabled, true),
      modelIDs,
      defaultModelID: modelIDs.includes(defaultModelID) ? defaultModelID : (modelIDs[0] || ""),
      executionMode: ["auto", "cursor", "local"].includes(asString(group.executionMode).toLowerCase())
        ? asString(group.executionMode).toLowerCase()
        : "auto",
      toolPermissions: group.toolPermissions && typeof group.toolPermissions === "object" ? { ...group.toolPermissions } : {},
    };
  });
  const maxConcurrency = asPositiveInteger(raw.maxConcurrency);
  const supervisionRaw = raw.supervision && typeof raw.supervision === "object" ? raw.supervision : {};
  const visionRaw = raw.visionDelegation && typeof raw.visionDelegation === "object" ? raw.visionDelegation : {};
  const subagentProfileRows = normalizeSubagentProfiles(raw.subagentProfiles);
  const positiveOrDefault = (value, fallback) => {
    const parsed = asPositiveInteger(value);
    return parsed > 0 ? parsed : fallback;
  };
  const visionMode = asString(visionRaw.mode).toLowerCase();
  const visionModelID = asString(visionRaw.visionModelID || visionRaw.visionModelId);
  return {
    enabled: asBoolean(raw.enabled, true),
    maxConcurrency: maxConcurrency > 0 ? maxConcurrency : 4,
    groups,
    supervision: {
      enabled: asBoolean(supervisionRaw.enabled),
      supervisorModelID: asString(supervisionRaw.supervisorModelID || supervisionRaw.supervisorModelId),
      reviewerModelID: asString(supervisionRaw.reviewerModelID || supervisionRaw.reviewerModelId),
      workerGroupID: asString(supervisionRaw.workerGroupID || supervisionRaw.workerGroupId),
      maxCorrections: positiveOrDefault(supervisionRaw.maxCorrections, 2),
      maxRetries: positiveOrDefault(supervisionRaw.maxRetries, 1),
      maxRounds: positiveOrDefault(supervisionRaw.maxRounds, 8),
      allowReassign: asBoolean(supervisionRaw.allowReassign),
      allowEscalate: asBoolean(supervisionRaw.allowEscalate),
      strictUnavailable: asBoolean(supervisionRaw.strictUnavailable),
    },
    visionDelegation: {
      enabled: visionModelID !== "" && asBoolean(visionRaw.enabled),
      visionModelID,
      mode: ["auto", "describe", "ocr"].includes(visionMode) ? visionMode : "auto",
    },
    subagentProfiles: subagentProfileRows,
    ...executorPolicy,
  };
}

// normalizeSubagentProfiles 归一子代理角色覆盖（subagentType → 角色片段），丢弃空类型。
export function normalizeSubagentProfiles(input) {
  return asArray(input)
    .map((item) => ({
      subagentType: asString(item?.subagentType).trim(),
      promptFragment: asString(item?.promptFragment).trim(),
    }))
    .filter((item) => item.subagentType !== "");
}

export function normalizeDelegationForAdapters(source, adapters) {
  const delegation = normalizeDelegation(source);
  const availableModelIDs = new Set(
    asArray(adapters).map((adapter) => asString(adapter?.id)).filter(Boolean),
  );
  const groups = delegation.groups.map((group) => {
    const modelIDs = group.modelIDs.filter((modelID) => availableModelIDs.has(modelID));
    const defaultModelID = modelIDs.includes(group.defaultModelID)
      ? group.defaultModelID
      : (modelIDs[0] || "");
    return {
      ...group,
      enabled: modelIDs.length > 0 && group.enabled,
      modelIDs,
      defaultModelID,
    };
  });
  const availableGroupIDs = new Set(groups.map((group) => group.id));
  const supervision = { ...delegation.supervision };
  if (supervision.workerGroupID && !availableGroupIDs.has(supervision.workerGroupID)) {
    supervision.workerGroupID = "";
  }
  if (supervision.supervisorModelID && !availableModelIDs.has(supervision.supervisorModelID)) {
    supervision.supervisorModelID = "";
  }
  if (supervision.reviewerModelID && !availableModelIDs.has(supervision.reviewerModelID)) {
    supervision.reviewerModelID = "";
  }
  const visionDelegation = { ...delegation.visionDelegation };
  if (visionDelegation.visionModelID && !availableModelIDs.has(visionDelegation.visionModelID)) {
    visionDelegation.visionModelID = "";
    visionDelegation.enabled = false;
  }
  return {
    ...delegation,
    supervision,
    visionDelegation,
    groups,
  };
}

export function normalizeConfig(source) {
  const raw = source && typeof source === "object" ? source : {};
  const routing = raw.routing && typeof raw.routing === "object" ? raw.routing : {};
  const homeMetrics = raw.homeMetrics && typeof raw.homeMetrics === "object" ? raw.homeMetrics : {};
  const billingQuery = raw.billingQuery && typeof raw.billingQuery === "object" ? raw.billingQuery : {};
  return {
    log: asBoolean(raw.log),
    providerStreamIdleTimeout: asPositiveInteger(raw.providerStreamIdleTimeout),
    turnStaleTimeout: asPositiveInteger(raw.turnStaleTimeout),
    nativeDelegationProgressTimeout: asPositiveInteger(raw.nativeDelegationProgressTimeout),
    autoMatchContextWindow: asBoolean(raw.autoMatchContextWindow),
    backendListenAddr: asString(raw.configBackendListenAddr) || asString(raw.backendListenAddr),
    proxyListenAddr: asString(raw.configProxyListenAddr) || asString(raw.proxyListenAddr),
    modelAdapters: dedupeModelAdapters(raw.modelAdapters),
    autoDisableFailedModels: raw.autoDisableFailedModels === undefined
      ? false
      : asBoolean(raw.autoDisableFailedModels),
    routing: {
      mode: normalizeRouteMode(routing.mode ?? raw.routingMode),
      grokBuildMode: normalizeGrokBuildMode(routing.grokBuildMode ?? raw.grokBuildMode),
      grokBuildProfile: asString(routing.grokBuildProfile).trim().toLowerCase() === "local" ? "local" : "account",
      grokBuildLocalModelID: asString(routing.grokBuildLocalModelID).trim(),
      grokBuildEffort: asString(routing.grokBuildEffort).trim(),
      grokBuildLocalEffort: asString(routing.grokBuildLocalEffort).trim(),
      grokBuildLocalAuto: asBoolean(routing.grokBuildLocalAuto),
      grokBuildModelID: asString(routing.grokBuildModelID).trim(),
      grokBuildChatPicker: asBoolean(routing.grokBuildChatPicker),
      ...(routing.policy ? { policy: routing.policy } : {}),
    },
    homeMetrics: {
      includeCacheWriteInHitRate: asBoolean(homeMetrics.includeCacheWriteInHitRate),
    },
    // 计费查询全局开关：保留在归一化白名单中，避免任何一次配置保存把它清空回默认值。
    // 字段缺失时按默认开启处理，与后端 config.Load 的键缺失回退语义一致。
    billingQuery: {
      enabled: billingQuery.enabled === undefined ? true : asBoolean(billingQuery.enabled),
    },
    externalAPI: normalizeExternalAPI(raw.externalAPI || raw.externalApi),
    // 本地响应缓存配置：保留在归一化白名单中，避免任何一次配置保存把它清空回默认值
    localResponseCache: normalizeLocalResponseCache(raw.localResponseCache),
    mirrorCapture: normalizeMirrorCapture(raw.mirrorCapture),
    delegation: normalizeDelegation(raw.delegation),
    computerUse: normalizeComputerUse(raw.computerUse),
    lastAgentModelHash: asString(raw.lastAgentModelHash),
  };
}

export function asNullableRate(value) {
  if (typeof value === "number" && Number.isFinite(value)) {
    return value;
  }
  return null;
}

export function normalizeHomeMetrics(source) {
  const raw = source && typeof source === "object" ? source : {};
  const turnsTotal = asPositiveInteger(raw.turnsTotal);
  const validTurnsTotal = asPositiveInteger(raw.validTurnsTotal);
  const invalidTurnsTotal = asPositiveInteger(raw.invalidTurnsTotal);
  return {
    turnsTotal,
    validTurnsTotal,
    invalidTurnsTotal,
    requestTokensTotal: asPositiveInteger(raw.requestTokensTotal),
    promptTokensTotal: asPositiveInteger(raw.promptTokensTotal),
    cacheReadTokens: asPositiveInteger(raw.cacheReadTokens),
    cacheWriteTokens: asPositiveInteger(raw.cacheWriteTokens),
    cacheHitRate: asNullableRate(raw.cacheHitRate),
  };
}
