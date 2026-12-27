<script setup>
import { computed, ref, watch } from "vue";
import { detectCursorVersion } from "@/services/clientApi";
import { useMessage } from "@/composables/useMessage";
import { showModal } from "@/composables/useModal";
import {
  appState,
  getCursorManualPath,
  isCursorRunningAction,
  restartCursorAction,
  saveGrokBuildProfile,
  toUserError,
} from "@/state/appState";

const props = defineProps({ disabled: Boolean, installedPath: { type: String, default: null } });
const selectedVersion = ref("");
watch(() => props.installedPath, async (path, _, onCleanup) => {
  let current = true;
  onCleanup(() => { current = false; });
  const manual = path ?? getCursorManualPath();
  selectedVersion.value = manual ? "" : appState.cursorVersion;
  // 安装目录可能在窗口打开期间变化，过期返回值不能覆盖刚选中的版本。
  const version = await detectCursorVersion(manual).catch(() => "");
  if (current) selectedVersion.value = version;
}, { immediate: true });
const message = useMessage();
const busy = ref(false);
const saveFailed = ref(false);
const locked = computed(() => props.disabled || busy.value || appState.configSaving);
const profiles = [
  { id: "account", label: "原账号", icon: "icon-[mdi--account-outline]" },
  { id: "local", label: "本地资料", icon: "icon-[mdi--laptop]" },
];

async function selectProfile(profile) {
  if (locked.value || appState.grokBuildProfile === profile) return;
  busy.value = true;
  saveFailed.value = false;
  try {
    const saved = await saveGrokBuildProfile(profile);
    if (!saved?.ok) {
      saveFailed.value = true;
      message.error(saved?.error || "切换失败");
      return;
    }
    const active = appState.grokBuildDetected && appState.serviceRunning && (await isCursorRunningAction()).running;
    if (!active) {
      message.success("资料已保存。请从助手启动 Grok Build。");
      return;
    }
    const confirmed = await showModal({
      title: "资料已保存",
      content: "模型设置已更新。重启 Grok Build 后会重新读取账号资料。重启会中断当前任务，请先保存工作。",
      confirmText: "立即重启",
      cancelText: "稍后重启",
    });
    if (!confirmed || appState.grokBuildProfile !== profile || !appState.serviceRunning) return;
    const result = await restartCursorAction(getCursorManualPath());
    if (!result.ok || !result.result?.relaunched) {
      message.error(result.error || "重启未完全成功，请检查详情。");
      return;
    }
    message.success("Grok Build 已重新启动。");
  } catch (error) {
    message.error(toUserError(error));
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <div class="flex flex-wrap items-center justify-between gap-3">
    <div class="min-w-0 flex-[1_1_260px]">
      <div class="text-sm font-medium text-white">
        Grok Build 资料
        <span v-if="selectedVersion" class="ml-1 font-mono text-xs font-normal text-[var(--text-secondary)]">v{{ selectedVersion }}</span>
      </div>
      <p
        v-if="appState.grokBuildProfile === 'local'"
        class="mt-1 text-xs leading-5 text-[#b5b5b5]"
      >
        沿用 Grok Build 官方登录。登录后显示本地名称，暂停可选的官方配套服务。
      </p>
      <p
        v-else
        class="mt-1 text-xs leading-5 text-[#b5b5b5]"
      >
        使用已登录的账号。切换本地资料不会改动登录和订阅。
      </p>
    </div>
    <div
      role="group"
      aria-label="Grok Build 资料"
      :aria-busy="busy"
      class="flex max-w-full rounded-lg border border-[#414141] bg-[#191919] p-0.5"
    >
      <button
        v-for="profile in profiles"
        :key="profile.id"
        type="button"
        :aria-pressed="appState.grokBuildProfile === profile.id"
        :disabled="locked"
        class="flex min-h-7 items-center justify-center gap-1.5 rounded-md px-2.5 text-xs transition-colors focus-visible:outline focus-visible:outline-[#44cf93] disabled:opacity-60"
        :class="appState.grokBuildProfile === profile.id ? 'bg-[#254437] text-[#8fe2b8]' : 'text-[#bbb] hover:bg-white/5 hover:text-white'"
        @click="selectProfile(profile.id)"
      >
        <span
          :class="[profile.icon, 'shrink-0 text-sm']"
          aria-hidden="true"
        />{{ profile.label }}
      </button>
    </div>
    <p
      v-if="saveFailed"
      role="alert"
      class="basis-full text-xs text-[#f2a7a7]"
    >
      资料保存失败，已保留原设置。请重试。
    </p>
  </div>
</template>
