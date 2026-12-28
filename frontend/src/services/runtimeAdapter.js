import { Browser as WailsBrowser, Events as WailsEvents, Window as WailsWindow } from "@wailsio/runtime";

const browserPreviewFlag = String(import.meta.env?.VITE_BROWSER_PREVIEW || "").toLowerCase();

// 浏览器 mock 必须由构建模式显式开启。Wails v3 不保证暴露
// window.runtime，使用它探测会把真实桌面包误判为浏览器预览。
function detectBrowserPreview() {
  if (import.meta.env?.MODE === "browser-preview") return true;
  return browserPreviewFlag === "true" || browserPreviewFlag === "1";
}

export const isBrowserPreview = detectBrowserPreview();
export const isTauriRuntime =
  !isBrowserPreview && typeof window !== "undefined" && Boolean(window.__TAURI_INTERNALS__);

export function invokeTauriDesktop(method, args = []) {
  if (!isTauriRuntime) {
    return Promise.reject(new Error("Tauri runtime is not available"));
  }
  return window.__TAURI_INTERNALS__.invoke("invoke_desktop_method", {
    method,
    args,
  });
}

const noopUnsubscribe = () => {};
const noopEvent = {
  On: () => noopUnsubscribe,
  Off: () => {},
  Emit: () => {},
};

const tauriEvents = {
  On: (eventName, callback) => {
    let unlistenId = null;
    let active = true;
    const cbId = window.__TAURI_INTERNALS__?.transformCallback?.((ev) => {
      if (active && typeof callback === "function") {
        callback({ name: eventName, data: ev?.payload ?? ev });
      }
    });
    if (cbId != null) {
      window.__TAURI_INTERNALS__
        .invoke("plugin:event|listen", {
          event: eventName,
          target: { kind: "Any" },
          handler: cbId,
        })
        .then((id) => {
          unlistenId = id;
        })
        .catch(() => {});
    }
    return () => {
      active = false;
      if (unlistenId != null) {
        window.__TAURI_INTERNALS__
          ?.invoke("plugin:event|unlisten", { event: eventName, eventId: unlistenId })
          .catch(() => {});
      }
    };
  },
  Off: () => {},
  Emit: (eventName, payload) => {
    window.__TAURI_INTERNALS__
      ?.invoke("plugin:event|emit", { event: eventName, payload })
      .catch(() => {});
  },
};

const tauriLabel = isTauriRuntime ? window.__TAURI_INTERNALS__.metadata?.currentWindow?.label || "main" : "";
const tauriWindow = {
  label: tauriLabel,
  Minimise: () => invokeTauriDesktop("WindowMinimise"),
  Maximise: () => invokeTauriDesktop("WindowMaximise"),
  UnMaximise: () => invokeTauriDesktop("WindowUnMaximise"),
  ToggleMaximise: () => invokeTauriDesktop("WindowToggleMaximise"),
  IsMaximised: () => invokeTauriDesktop("WindowIsMaximised").then(Boolean),
  Close: () => invokeTauriDesktop("WindowClose"),
  Hide: () => invokeTauriDesktop("WindowHide"),
  StartDragging: () => invokeTauriDesktop("StartWindowDragging"),
  Name: () => Promise.resolve(tauriLabel),
};

const tauriBrowser = {
  OpenURL: (url) => invokeTauriDesktop("OpenExternalURL", [String(url || "")]),
};

export const runtimeEvents = isBrowserPreview
  ? noopEvent
  : isTauriRuntime
    ? tauriEvents
    : WailsEvents;

const noopWindow = {
  Minimise: () => Promise.resolve(),
  Maximise: () => Promise.resolve(),
  UnMaximise: () => Promise.resolve(),
  ToggleMaximise: () => Promise.resolve(),
  IsMaximised: () => Promise.resolve(false),
  Close: () => Promise.resolve(),
  Hide: () => Promise.resolve(),
  StartDragging: () => Promise.resolve(),
  Name: () => Promise.resolve("browser-preview"),
};

const noopBrowser = {
  OpenURL: (url) => {
    if (isBrowserPreview && typeof window !== "undefined" && url) {
      window.open(url, "_blank", "noopener,noreferrer");
    }
    return Promise.resolve();
  },
};

export const runtimeWindow = isBrowserPreview
  ? noopWindow
  : isTauriRuntime
    ? tauriWindow
    : WailsWindow;
export const runtimeBrowser = isBrowserPreview
  ? noopBrowser
  : isTauriRuntime
    ? tauriBrowser
    : WailsBrowser;
export const runtimeIsWindows = isBrowserPreview
  ? false
  : typeof navigator !== "undefined" && /Windows/i.test(navigator.userAgent);
export const supportsGrokChatPicker = !isTauriRuntime || runtimeIsWindows;

// 选模面板是独立的隐藏窗口，必须等监听器注册成功后再通知后台首次绘制。
export async function listenGrokPicker(callback) {
  const api = window.__TAURI_INTERNALS__;
  const handler = api.transformCallback((event) => callback(event.payload));
  await api.invoke("plugin:event|listen", {
    event: "grok-picker:open",
    target: { kind: "WebviewWindow", label: tauriLabel },
    handler,
  });
}
export const runtimeIsMacOS =
  typeof navigator !== "undefined" && /Macintosh/i.test(navigator.userAgent);

export function browserPreviewMockProxyState() {
  return {
    serviceRunning: false,
    backendRunning: false,
    proxyRunning: false,
    serviceLastError: "",
    serviceListenAddr: "127.0.0.1:8788",
    backendListenAddr: "127.0.0.1:8787",
    proxyListenAddr: "127.0.0.1:8788",
    configBackendListenAddr: "127.0.0.1:8787",
    configProxyListenAddr: "127.0.0.1:8788",
    cursorSettingsApplied: false,
    netProxySource: "",
    netProxyActive: false,
    netProxyUsingSystem: false,
    netProxyUsingEnv: false,
    netProxyHttp: "",
    netProxyHttps: "",
    netProxyPacIgnored: false,
    netProxyDescription: "浏览器预览模式",
  };
}

export function browserPreviewMockMetrics() {
  return {
    totalRequests: 0,
    successfulRequests: 0,
    failedRequests: 0,
    cacheReadTokens: 0,
    cacheWriteTokens: 0,
    inputTokens: 0,
    outputTokens: 0,
    cacheHitRate: 0,
    includeCacheWriteInHitRate: false,
  };
}
