// 把 Wails 的 /wails/runtime.js 作为外部脚本注入 index.html。
//
// Wails v3 的 frameless 窗口拖拽、window._wails 桥、wails:drag / wails:resize /
// wails:runtime:ready 等内部消息都由这份 runtime 提供，它由 Go 端 assetserver
// 在 /wails/runtime.js 路径 serve，不属于前端构建产物。直接写
// <script src="/wails/runtime.js"> 会让 vite 在构建期尝试解析该路径并报
// "Failed to resolve"——所以改用 transformIndexHtml 在产物 HTML 里以 tag 形式
// 注入，vite 不会对外部 URL 做静态解析。
//
// browser-preview / 纯浏览器预览下该路径 404，只是一条失败请求，不阻断应用。

export function wailsRuntimePlugin() {
  return {
    name: "wails-runtime",
    transformIndexHtml: {
      order: "post",
      handler() {
        return [
          {
            tag: "script",
            attrs: {
              type: "module",
              src: "/wails/runtime.js",
            },
            injectTo: "head",
          },
        ];
      },
    },
  };
}
