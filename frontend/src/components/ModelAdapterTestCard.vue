<script setup>
import { computed } from "vue";
import Tooltip from "@/components/ui/Tooltip.vue";
import { formatDuration } from "@/state/appState";
import { humanizeProviderError } from "@/utils/errorHumanizer";
import { formatCompactModelAdapterTestSummary } from "@/utils/modelAdapterTestResult";

const props = defineProps({
  result: {
    type: Object,
    default: null,
  },
  stale: {
    type: Boolean,
    default: false,
  },
  compact: {
    type: Boolean,
    default: false,
  },
  showMetrics: {
    type: Boolean,
    default: false,
  },
  title: {
    type: String,
    default: "模型测试",
  },
  emptyText: {
    type: String,
    default: "尚未测试",
  },
});

const normalizedStatus = computed(() => {
  const status = String(props.result?.status || "").trim().toLowerCase();
  return ["running", "success", "error"].includes(status) ? status : "idle";
});

const summaryText = computed(() => {
  if (normalizedStatus.value === "error") {
    const source = props.result?.error || props.result?.summaryText || props.result?.rawResponse;
    return humanizeProviderError(source) || "测试失败";
  }
  if (props.compact && normalizedStatus.value === "success") {
    return formatCompactModelAdapterTestSummary(props.result);
  }
  const text = String(props.result?.summaryText || "").trim();
  if (text) {
    return text;
  }
  if (normalizedStatus.value === "running") {
    return "测试中...";
  }
  return props.emptyText;
});

const rawResponseText = computed(() => {
  const raw = String(props.result?.rawResponse || "").trim();
  if (raw) {
    return raw;
  }
  if (normalizedStatus.value === "error") {
    return String(props.result?.error || "").trim();
  }
  return "";
});

const panelClass = computed(() => {
  if (props.stale) {
    return "border-[#6b5b1e] bg-[#2c2612]";
  }
  if (normalizedStatus.value === "running") {
    return "border-[#164e63] bg-[#0b2530]";
  }
  if (normalizedStatus.value === "error") {
    return "border-[#4b1d1d] bg-[#2a1313]";
  }
  if (normalizedStatus.value === "success" && props.result?.tokensEstimated) {
    return "border-[#5a4314] bg-[#2f2612]";
  }
  if (normalizedStatus.value === "success") {
    return "border-[#14532d] bg-[#102418]";
  }
  return "border-[#343434] bg-[#232323]";
});

const summaryClass = computed(() => {
  if (props.stale) {
    return "text-[#f6d77a]";
  }
  if (normalizedStatus.value === "running") {
    return "text-[#67e8f9]";
  }
  if (normalizedStatus.value === "error") {
    return "text-[#fca5a5]";
  }
  if (normalizedStatus.value === "success" && props.result?.tokensEstimated) {
    return "text-[#fcd34d]";
  }
  if (normalizedStatus.value === "success") {
    return "text-[#86efac]";
  }
  return "text-[#a3a3a3]";
});
</script>

<template>
  <div class="border px-3 py-3" :class="panelClass">
    <div class="flex items-start justify-between gap-3">
      <div class="min-w-0 flex-1">
        <div class="flex items-center gap-1.5">
          <div
            :class="compact ? 'text-[11px] uppercase tracking-[0.08em] text-[var(--text-faint)]' : 'text-sm font-medium text-[var(--text-primary)]'"
          >
            {{ title }}
          </div>
          <div v-if="rawResponseText" class="center-row gap-1 text-[11px] text-[var(--text-secondary)]">
            <span>原始返回</span>
            <Tooltip :content="rawResponseText" copyable />
          </div>
        </div>
        <div class="mt-1 text-sm leading-relaxed" :class="summaryClass">
          {{ summaryText }}
        </div>
      </div>
      <span
        v-if="stale"
        class="shrink-0 border border-[#8a6d1a] px-2 py-1 text-xs text-[#f6d77a]"
      >
        需重测
      </span>
    </div>

    <div v-if="stale" class="mt-2 text-xs text-[#f6d77a]">
      配置已变更，请重新测试
    </div>

    <div
      v-if="showMetrics && normalizedStatus === 'success'"
      class="mt-3 grid grid-cols-2 gap-px border border-[var(--border-1)] bg-[var(--border-1)] md:grid-cols-4"
    >
      <div class="bg-[var(--bg-card)] px-3 py-2">
        <div class="text-[11px] uppercase tracking-[0.08em] text-[var(--text-faint)]">总生成 TPS</div>
        <div class="mt-1 text-sm text-[var(--text-secondary)]">{{ Math.round(result?.tokensPerSecond ?? 0) }} t/s</div>
      </div>
      <div class="bg-[var(--bg-card)] px-3 py-2">
        <div class="text-[11px] uppercase tracking-[0.08em] text-[var(--text-faint)]">正文 TPS</div>
        <div class="mt-1 text-sm text-[var(--text-secondary)]">{{ Math.round(result?.visibleTokensPerSecond ?? 0) }} t/s</div>
      </div>
      <div class="bg-[var(--bg-card)] px-3 py-2">
        <div class="text-[11px] uppercase tracking-[0.08em] text-[var(--text-faint)]">首响应</div>
        <div class="mt-1 text-sm text-[var(--text-secondary)]">{{ formatDuration(result?.firstResponseMS) }}</div>
      </div>
      <div class="bg-[var(--bg-card)] px-3 py-2">
        <div class="text-[11px] uppercase tracking-[0.08em] text-[var(--text-faint)]">首字</div>
        <div class="mt-1 text-sm text-[var(--text-secondary)]">{{ formatDuration(result?.firstTextTokenMS) }}</div>
      </div>
      <div class="bg-[var(--bg-card)] px-3 py-2">
        <div class="text-[11px] uppercase tracking-[0.08em] text-[var(--text-faint)]">总耗时</div>
        <div class="mt-1 text-sm text-[var(--text-secondary)]">{{ formatDuration(result?.totalDurationMS) }}</div>
      </div>
      <div class="bg-[var(--bg-card)] px-3 py-2">
        <div class="text-[11px] uppercase tracking-[0.08em] text-[var(--text-faint)]">输出 Token</div>
        <div class="mt-1 text-sm text-[var(--text-secondary)]">{{ result?.outputTokens ?? 0 }}</div>
      </div>
      <div class="bg-[var(--bg-card)] px-3 py-2">
        <div class="text-[11px] uppercase tracking-[0.08em] text-[var(--text-faint)]">正文 Token</div>
        <div class="mt-1 text-sm text-[var(--text-secondary)]">{{ result?.visibleOutputTokens ?? 0 }}</div>
      </div>
      <div class="bg-[var(--bg-card)] px-3 py-2">
        <div class="text-[11px] uppercase tracking-[0.08em] text-[var(--text-faint)]">推理 Token</div>
        <div class="mt-1 text-sm text-[var(--text-secondary)]">{{ result?.reasoningTokens ?? 0 }}</div>
      </div>
      <div class="bg-[var(--bg-card)] px-3 py-2">
        <div class="text-[11px] uppercase tracking-[0.08em] text-[var(--text-faint)]">实际推理强度</div>
        <div class="mt-1 text-sm text-[var(--text-secondary)]">{{ result?.effectiveThinkingEffort || '默认' }}</div>
      </div>
    </div>

    <div
      v-if="normalizedStatus === 'success' && result?.tokensEstimated"
      class="mt-2 text-xs text-[var(--text-secondary)]"
    >
      输出 Token 为估算值
    </div>
  </div>
</template>
