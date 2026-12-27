<script setup>
import { isBrowserPreview, isTauriRuntime, runtimeBrowser, runtimeWindow } from "@/services/runtimeAdapter";
import LocaleSelect from "@/components/LocaleSelect.vue";
import { useMessage } from "@/composables/useMessage";
import { showModal } from "@/composables/useModal";
import {
  getFooterAuthorInfo,
  isCursorRunning,
  openFooterAuthorHome,
} from "@/services/clientApi";
import {
  appState,
  checkForAppUpdates,
  getStatsOverlayPreferences,
  refreshDebugLogUsage,
  syncProxyState,
  updateViewState,
} from "@/state/appState";
import { closeApplication as closeApplicationNative } from "@/services/clientApi";
import { isWindows } from "@/utils/isWindows";
import { isMacOS } from "@/utils/isMacOS";
import { safeErrorLogAttributes } from "@/utils/errorContract";
import { computed, onMounted, onUnmounted, ref } from "vue";
import { useRoute } from "vue-router";
import { usePolling } from "@/composables/usePolling";
import AppSidebar from "@/components/layout/AppSidebar.vue";

const route = useRoute();
const message = useMessage();
const directlyClose = computed(() => isTauriRuntime ? runtimeWindow.label !== "main" : route.meta.directlyClose === true);
const mainCloseAction = computed(() => appState.statsOverlayPreferences.closeAction === "quit" ? "quit" : "tray");
const showFooter = computed(() => route.path === "/");
const footerAuthorInfo = ref(null);

const localizedAuthorInfo = computed(() => {
  if (!footerAuthorInfo.value) return null;
  // 后端返回中文源文本；这里提供与后端一致的本地化文案，由静态扫描器收录并翻译，
  // 不再按 locale 分支硬编码多语言。
  return {
    buttonText: "作者",
    dialogTitle: "作者寄语",
    dialogContent:
      "本软件是纯免费软件，如果你被收费，那大概率就是被骗了。\n欢迎点击访问作者主页 https://space.bilibili.com/311706663/upload/video\n查看更多更新动态、使用分享和后续内容。",
    dialogConfirmText: "访问主页",
    dialogCancelText: "关闭",
  };
});
const usageDocsURL = "https://docs.leokun.cn";
const githubRepoURL = "https://github.com/Sakana-yuyu/cursor-byok";
const proxyStatePollIntervalMs = 10000;
const netProxyEndpoint = computed(
  () => appState.netProxyHttps || appState.netProxyHttp || "",
);
const proxyBadgeText = computed(() => {
  if (appState.netProxyUsingSystem) {
    return "已识别系统代理";
  }
  return "";
});
const proxyBadgeTitle = computed(() => {
  if (appState.netProxyUsingSystem) {
    return netProxyEndpoint.value
      ? `当前出站请求使用系统代理：${netProxyEndpoint.value}`
      : "当前出站请求使用系统代理";
  }
  if (appState.netProxyUsingEnv) {
    return netProxyEndpoint.value
      ? `当前出站请求使用环境变量代理：${netProxyEndpoint.value}`
      : "当前出站请求使用环境变量代理";
  }
  if (appState.netProxyPacIgnored) {
    return "检测到系统 PAC/自动代理，当前版本按直连处理";
  }
  return "当前出站请求未使用系统代理";
});

const isMaximised = ref(false);

const SIDEBAR_COLLAPSED_KEY = "cursor-byok.sidebarCollapsed";
const sidebarCollapsed = ref(localStorage.getItem(SIDEBAR_COLLAPSED_KEY) === "1");
function toggleSidebar() {
  sidebarCollapsed.value = !sidebarCollapsed.value;
  localStorage.setItem(SIDEBAR_COLLAPSED_KEY, sidebarCollapsed.value ? "1" : "0");
}
const sidebarWidthClass = computed(() => (sidebarCollapsed.value ? "left-[52px]" : "left-[204px]"));

async function syncMaximiseState() {
  try {
    isMaximised.value = Boolean(await runtimeWindow.IsMaximised());
  } catch {
    // ignore
  }
}

async function minimizeWindow() {
  await runtimeWindow.Minimise();
}

async function startWindowDragging() {
  if (typeof runtimeWindow.StartDragging === "function") {
    await runtimeWindow.StartDragging();
  }
}

async function toggleMaximiseWindow() {
  await runtimeWindow.ToggleMaximise();
  await syncMaximiseState();
}

async function closeWindow() {
  if (directlyClose.value) {
    await runtimeWindow.Close();
    return;
  }
  if (mainCloseAction.value === "quit") {
    await closeApplicationNative();
    return;
  }
  await runtimeWindow.Hide();
}

async function handleCheckForUpdates() {
  if (updateViewState.footerBusy || updateViewState.footerDownloading) {
    return;
  }
  const loadingMessageID = message.loading("检查更新中...");
  try {
    const result = await checkForAppUpdates();
    if (isTauriRuntime) {
      if (result.status === "available") {
        const open = await showModal({
          title: "发现新版本",
          content: `${result.latestVersion}\n\n${result.releaseNotes}`,
          confirmText: "打开下载页",
          cancelText: "稍后",
        });
        if (open) await runtimeBrowser.OpenURL("https://github.com/Sakana-yuyu/cursor-byok/releases/latest");
      } else if (result.status === "up_to_date") {
        message.success(`当前已是最新版本（v${result.currentVersion}）。`);
      } else {
        await showActionError("更新失败", result.error);
      }
    }
  } catch (error) {
    await showActionError("更新失败", error);
  } finally {
    if (loadingMessageID) {
      message.remove(loadingMessageID);
    }
  }
}

async function loadFooterAuthorInfo() {
  try {
    footerAuthorInfo.value = await getFooterAuthorInfo();
  } catch (error) {
    console.error("[MainLayout] 加载作者信息失败", safeErrorLogAttributes(error, { operation: "mainLayout.loadFooterAuthorInfo" }));
  }
}

async function showActionError(title, error) {
  await showModal({
    title,
    content: String(error || "操作失败").trim() || "操作失败",
    confirmText: "确定",
    showCancel: false,
  });
}

async function handleOpenAuthorHome() {
  if (!localizedAuthorInfo.value) {
    return;
  }
  const confirmed = await showModal({
    title: localizedAuthorInfo.value.dialogTitle,
    content: localizedAuthorInfo.value.dialogContent,
    confirmText: localizedAuthorInfo.value.dialogConfirmText,
    cancelText: localizedAuthorInfo.value.dialogCancelText,
    showCancel: true,
  });
  if (!confirmed) {
    return;
  }
  try {
    await openFooterAuthorHome();
  } catch (error) {
    await showActionError("打开主页失败", error);
  }
}

async function handleOpenUsageDocs() {
  try {
    await runtimeBrowser.OpenURL(usageDocsURL);
  } catch (error) {
    await showActionError("打开使用教程失败", error);
  }
}

async function handleOpenGitHubRepo() {
  try {
    await runtimeBrowser.OpenURL(githubRepoURL);
  } catch (error) {
    await showActionError("打开 GitHub 失败", error);
  }
}

onMounted(() => {
  Object.assign(appState.statsOverlayPreferences, getStatsOverlayPreferences());
  void loadFooterAuthorInfo();
  void syncMaximiseState();
});
// 首页轮询：代理状态 10s（另有 proxy:state 推送兜底）；磁盘占用统计变化慢，60s 才刷一次
usePolling(
  () => {
    if (showFooter.value) {
      return syncProxyState().catch(() => {});
    }
    return undefined;
  },
  { intervalMs: proxyStatePollIntervalMs },
);
usePolling(
  () => {
    if (showFooter.value) {
      return refreshDebugLogUsage().catch(() => {});
    }
    return undefined;
  },
  { intervalMs: 60000 },
);

// --- 底部状态栏：Cursor 运行态 + 时钟 ---
// 运行态 15s 轮询一次（页面隐藏时暂停，见 isCursorRunningTask 内守卫）；
// 时钟每秒推进一次，仅作用于 footer 文本，开销可忽略。
const cursorRunning = ref(false);
const cursorRunningKnown = ref(false);
async function isCursorRunningTask() {
  if (document.hidden) return undefined;
  try {
    cursorRunning.value = Boolean(await isCursorRunning());
    cursorRunningKnown.value = true;
  } catch {
    // 桥接不可用（浏览器预览等）保持未知态，不误报「未运行」。
    cursorRunningKnown.value = false;
  }
  return undefined;
}
usePolling(isCursorRunningTask, { intervalMs: 15000, immediate: true });

const clockText = ref("");
let clockTimer = 0;
function updateClock() {
  const d = new Date();
  const pad = (n) => String(n).padStart(2, "0");
  clockText.value = `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}
onMounted(() => {
  updateClock();
  clockTimer = window.setInterval(updateClock, 1000);
});
onUnmounted(() => {
  if (clockTimer) window.clearInterval(clockTimer);
});

const gatewayStatusText = computed(() => {
  if (appState.serviceRunning) return "网关运行中";
  if (appState.servicePartiallyRunning) return "网关部分运行";
  return "网关已停止";
});
const gatewayStatusColor = computed(() => {
  if (appState.serviceRunning) return "#10AD5D";
  if (appState.servicePartiallyRunning) return "#e0b341";
  return "#b23b3b";
});
const gatewayStatusCode = computed(() => {
  if (appState.serviceRunning) return "RUNNING";
  if (appState.servicePartiallyRunning) return "PARTIAL";
  return "STOPPED";
});
const routePathLabel = computed(() =>
  route.path === "/" ? "HOME" : route.path.slice(1).toUpperCase(),
);
const cursorStatusText = computed(() => {
  if (appState.grokBuildDetected) {
    if (!cursorRunningKnown.value) return "Grok Build 状态未知";
    return cursorRunning.value ? "Grok Build 运行中" : "Grok Build 未运行";
  }
  if (!cursorRunningKnown.value) return "Cursor 状态未知";
  return cursorRunning.value ? "Cursor 运行中" : "Cursor 未运行";
});
</script>

<template>
  <div class="flex h-screen w-screen overflow-hidden">
    <div
      class="fixed top-0 h-[40px] z-9999"
      :class="sidebarWidthClass"
      style="--wails-draggable: drag"
      @mousedown.left.self="startWindowDragging"
    />

    <AppSidebar
      :collapsed="sidebarCollapsed"
      @toggle="toggleSidebar"
    />

    <div class="flex h-full min-w-0 flex-1 flex-col overflow-hidden">
      <header
        class="relative flex h-[40px] min-h-0 w-full shrink-0 items-center justify-between px-[16px]"
        style="--wails-draggable: drag"
        :class="{ '!justify-center': !isWindows, 'px-[76px] pr-[52px]': isMacOS }"
        @mousedown.left.self="startWindowDragging"
      >
        <div
          class="pointer-events-none absolute inset-x-0 top-0 flex h-full items-center justify-center font-[family-name:var(--font-num)] text-[12px] tracking-[0.14em] text-[var(--text-faint)]"
        >
          <span class="hidden lg:inline">
            GW:{{ gatewayStatusCode }} · {{ routePathLabel }} · BYOK-PROXY
          </span>
        </div>
        <div
          v-if="isWindows || (isBrowserPreview && !isMacOS)"
          class="absolute right-0 top-0 z-99999 flex h-full items-stretch border-l border-[var(--border-1)]"
          style="--wails-draggable: no-drag"
        >
          <button
            type="button"
            aria-label="最小化窗口"
            title="最小化"
            class="flex w-[44px] cursor-pointer items-center justify-center border-l border-[var(--border-1)] text-[var(--text-secondary)] transition-colors duration-150 hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
            @click="minimizeWindow"
          >
            <svg
              class="h-[13px] w-[13px]"
              viewBox="0 0 16 16"
              aria-hidden="true"
              fill="none"
            >
              <path
                d="M3.5 8H12.5"
                stroke="currentColor"
                stroke-width="1.4"
                stroke-linecap="round"
              />
            </svg>
          </button>
          <button
            type="button"
            aria-label="最大化窗口"
            :title="isMaximised ? '还原' : '最大化'"
            class="flex w-[44px] cursor-pointer items-center justify-center border-l border-[var(--border-1)] text-[var(--text-secondary)] transition-colors duration-150 hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
            @click="toggleMaximiseWindow"
          >
            <svg
              v-if="!isMaximised"
              class="h-[12px] w-[12px]"
              viewBox="0 0 16 16"
              aria-hidden="true"
              fill="none"
            >
              <rect
                x="3.5"
                y="3.5"
                width="9"
                height="9"
                rx="1.6"
                stroke="currentColor"
                stroke-width="1.4"
              />
            </svg>
            <svg
              v-else
              class="h-[12px] w-[12px]"
              viewBox="0 0 16 16"
              aria-hidden="true"
              fill="none"
            >
              <rect
                x="5"
                y="5"
                width="7.5"
                height="7.5"
                rx="1.4"
                stroke="currentColor"
                stroke-width="1.4"
              />
              <path
                d="M4 10.5V4.5C4 3.95 4.45 3.5 5 3.5H11"
                stroke="currentColor"
                stroke-width="1.4"
                stroke-linecap="round"
              />
            </svg>
          </button>
          <button
            type="button"
            aria-label="关闭窗口"
            :title="directlyClose || mainCloseAction === 'quit' ? '关闭' : '隐藏到托盘'"
            class="flex w-[44px] cursor-pointer items-center justify-center border-l border-[var(--border-1)] text-[var(--text-secondary)] transition-colors duration-150 hover:bg-[var(--text-primary)] hover:text-[var(--bg-app)]"
            @click="closeWindow"
          >
            <svg
              class="h-[13px] w-[13px]"
              viewBox="0 0 16 16"
              aria-hidden="true"
              fill="none"
            >
              <path
                d="M4 4L12 12M12 4L4 12"
                stroke="currentColor"
                stroke-width="1.4"
                stroke-linecap="round"
              />
            </svg>
          </button>
        </div>
      </header>

      <main class="flex-1 min-h-0 overflow-hidden flex flex-col w-full">
        <router-view />
      </main>

      <footer
        v-if="showFooter"
        class="status-bar flex h-[40px] shrink-0 items-stretch border-t border-[var(--border-1)] bg-[var(--bg-app)] font-[family-name:var(--font-num)] text-[12px] text-[var(--text-secondary)]"
      >
        <div
          class="flex min-w-0 items-center gap-[8px] border-r border-[var(--border-1)] px-[14px]"
          :title="gatewayStatusText"
          aria-live="polite"
        >
          <i
            class="size-[7px] shrink-0 rounded-full"
            :style="{ backgroundColor: gatewayStatusColor }"
          />
          <span class="status-text">{{ gatewayStatusText }}</span>
        </div>
        <div
          class="flex min-w-0 items-center gap-[8px] border-r border-[var(--border-1)] px-[14px]"
          :title="[cursorStatusText, appState.cursorVersion].filter(Boolean).join(' · ')"
          aria-live="polite"
        >
          <i
            class="size-[7px] shrink-0 rounded-full"
            :style="{ backgroundColor: cursorRunningKnown ? (cursorRunning ? '#10AD5D' : '#5f5f5f') : '#5f5f5f' }"
          />
          <span class="status-text">{{ cursorStatusText }}</span>
        </div>
        <div
          v-if="proxyBadgeText"
          class="flex shrink-0 items-center gap-[6px] border-r border-[var(--border-1)] px-[14px]"
          :title="proxyBadgeTitle"
          aria-live="polite"
        >
          <span class="icon-[mdi--wifi] text-[14px]" />
          <span class="proxy-label">{{ proxyBadgeText }}</span>
        </div>
        <button
          v-if="!updateViewState.footerDownloading"
          type="button"
          title="检查更新"
          class="flex shrink-0 cursor-pointer items-center gap-[6px] border-r border-[var(--border-1)] px-[14px] transition-colors duration-150 hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)] disabled:opacity-50"
          :disabled="updateViewState.footerBusy"
          @click="handleCheckForUpdates"
        >
          <span>{{ updateViewState.footerVersionLabel }}</span>
          <span class="update-label text-[var(--text-faint)]">检查更新</span>
          <span
            class="update-icon icon-[mdi--update] hidden text-[15px]"
            aria-hidden="true"
          />
        </button>
        <div
          v-else
          class="update-progress flex shrink-0 items-center gap-[10px] border-r border-[var(--border-1)] px-[14px]"
        >
          <span class="shrink-0">{{ updateViewState.footerVersionLabel }}</span>
          <div class="center-row min-w-0 gap-[8px]">
            <div
              class="progress-track h-[6px] w-[120px] overflow-hidden bg-[var(--bg-hover)]"
            >
              <div
                class="h-full bg-[var(--brand)]"
                :style="updateViewState.footerProgressStyle"
              />
            </div>
            <span class="shrink-0 text-[var(--text-primary)]">{{
              updateViewState.footerProgressText
            }}</span>
          </div>
        </div>
        <div class="footer-links flex min-w-[108px] flex-1 items-stretch">
          <button
            type="button"
            title="使用教程"
            @click="handleOpenUsageDocs"
          >
            <span class="icon-[mdi--file-document-outline] text-[14px]" />
            <span class="guide-label">使用教程</span>
          </button>
          <button
            v-if="localizedAuthorInfo"
            type="button"
            :title="localizedAuthorInfo.buttonText"
            @click="handleOpenAuthorHome"
          >
            <span class="icon-[ant-design--bilibili-outlined] text-[13px]" />
            <span class="link-label">{{ localizedAuthorInfo.buttonText }}</span>
          </button>
          <button
            type="button"
            title="GitHub"
            @click="handleOpenGitHubRepo"
          >
            <span class="icon-[mdi--github] text-[14px]" />
            <span class="link-label">GitHub</span>
          </button>
        </div>
        <div class="flex shrink-0 items-stretch">
          <span
            class="flex items-center border-l border-[var(--border-1)] px-[14px] tabular-nums tracking-[0.08em] text-[var(--text-secondary)]"
            :title="'当前时间'"
          >{{ clockText }}</span>
          <LocaleSelect
            :border="false"
            aria-label="界面语言"
            wrapper-class="flex w-auto items-center border-l border-[var(--border-1)]"
            button-class="h-full bg-transparent px-[10px] text-[12px] !text-[var(--text-secondary)] !hover:text-[var(--text-primary)]"
            menu-class="text-[12px]"
          />
        </div>
      </footer>
    </div>
  </div>
</template>

<style scoped>
/* 侧栏宽度、代理和语言都会影响可用空间，依据容器而非屏幕宽度收起文字。 */
.status-bar {
  container: status-bar / inline-size;
}

.status-text {
  @apply line-clamp-2 leading-[16px] tracking-[0.08em];
}

.footer-links {
  container: footer-links / inline-size;
}

.footer-links button {
  @apply flex min-w-[36px] shrink-0 cursor-pointer items-center justify-center gap-[6px] border-r border-[var(--border-1)] px-[10px] transition-colors duration-150 hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)];
}

/* 图标模式保留原有键盘操作、辅助功能名称和悬停提示。 */
@container footer-links (max-width: 380px) {
  .link-label { @apply sr-only; }
}

@container footer-links (max-width: 288px) {
  .guide-label { @apply sr-only; }
}

@container status-bar (max-width: 1320px) {
  .status-bar > :is(button, [aria-live], .update-progress) { padding-inline: 9px; }
  .status-text { letter-spacing: normal; }
  .proxy-label { @apply sr-only; }
}

@container status-bar (max-width: 900px) {
  .update-label { @apply sr-only; }
  .update-icon { display: inline-block; }
  .update-progress {
    position: relative;
    gap: 6px;
    padding-bottom: 4px;
  }
  .progress-track {
    position: absolute;
    inset-inline: 9px;
    bottom: 4px;
    width: auto;
    height: 3px;
  }
}
</style>
