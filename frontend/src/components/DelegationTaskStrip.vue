<script setup>
import Button from "@/components/ui/Button.vue";
import FullScreenModal from "@/components/ui/FullScreenModal.vue";
import { useMessage } from "@/composables/useMessage";
import { usePolling } from "@/composables/usePolling";
import { cancelDelegationTask, getDelegationTaskSnapshots } from "@/services/runtimeControlApi";
import { toUserError } from "@/state/appState";
import { computed, reactive, ref } from "vue";

const state = reactive({ items: [], error: "", canceling: {} });
const message = useMessage();
let refreshBusy = false;
let generation = 0;
const activeTaskPollIntervalMs = 1500;
const idleTaskPollIntervalMs = 15000;

// 平铺展示：最多保留 4 条，按可取消优先、新任务在前排序。
const visibleItems = computed(() =>
  [...state.items]
    .sort((left, right) => {
      if (Boolean(left.cancelable) !== Boolean(right.cancelable)) return left.cancelable ? -1 : 1;
      return Number(right.queuedAtUnixMs || 0) - Number(left.queuedAtUnixMs || 0);
    })
    .slice(0, 4),
);
// 「运行中」只统计真正在执行的任务；queued 只是排队等待槽位，不算运行，
// 否则一次批量派发会把排队任务全部显示成“运行中”，误导用户以为并发失控。
const runningCount = computed(() => state.items.filter((item) => item?.status === "running").length);
const queuedCount = computed(() => state.items.filter((item) => item?.status === "queued").length);
const activeCount = computed(() => state.items.filter((item) => item.cancelable).length);
const detailVisible = ref(false);
const detailItem = ref(null);

function openDetail(item) {
  detailItem.value = item;
  detailVisible.value = true;
}
function closeDetail() {
  detailVisible.value = false;
  detailItem.value = null;
}

const statusLabels = {
  queued: "等待中",
  running: "运行中",
  completed: "已完成",
  failed: "失败",
  canceled: "已取消",
  timed_out: "超时",
};

function taskStateLabel(item) {
  if (item?.cancelable || item?.status === "queued" || item?.status === "running") {
    return statusLabels[item?.status] || item?.status;
  }
  return item?.supervisionPhase || statusLabels[item?.status] || item?.status;
}

function taskStateClass(item) {
  if (item?.cancelable || item?.status === "queued" || item?.status === "running") {
    return "text-[#facc15]";
  }
  const phase = item?.supervisionPhase;
  if (phase === "completed") return "text-[#6ee7a5]";
  if (phase === "failed" || phase === "canceled" || phase === "circuit_open") return "text-[#fca5a5]";
  if (["reviewing", "correcting", "retrying", "reassigning", "checkpointing", "running", "escalated"].includes(phase)) {
    return "text-[#facc15]";
  }
  return "text-[#a3a3a3]";
}

// 卡片左侧状态竖条与徽章圆点的状态色。
function statusAccentClass(item) {
  if (item?.cancelable || item?.status === "queued" || item?.status === "running") return "bg-[#facc15]";
  const phase = item?.supervisionPhase;
  if (phase === "completed" || item?.status === "completed") return "bg-[#4ade80]";
  if (phase === "failed" || phase === "canceled" || phase === "circuit_open" || item?.status === "failed" || item?.status === "timed_out") return "bg-[#f87171]";
  return "bg-[#525252]";
}

// 状态徽章的边框与底色。
function statusPillClass(item) {
  if (item?.cancelable || item?.status === "queued" || item?.status === "running") return "border-[#4b3a14] bg-[#2a2313] text-[#facc15]";
  const phase = item?.supervisionPhase;
  if (phase === "completed" || item?.status === "completed") return "border-[#14432c] bg-[#12291d] text-[#6ee7a5]";
  if (phase === "failed" || phase === "canceled" || phase === "circuit_open" || item?.status === "failed" || item?.status === "timed_out") return "border-[#4b1d1d] bg-[#2a1313] text-[#fca5a5]";
  return "border-[var(--border-1)] bg-[var(--bg-hover)] text-[var(--text-secondary)]";
}

function supervisionParts(item) {
  const parts = [];
  if (item?.workerRole) parts.push(item.workerRole);
  if (item?.supervisionRound) parts.push(`r${item.supervisionRound}`);
  if (Number.isFinite(item?.correctionCount)) parts.push(`c${item.correctionCount}`);
  if (Number.isFinite(item?.retryCount)) parts.push(`rt${item.retryCount}`);
  if (Number.isFinite(item?.reassignCount)) parts.push(`ra${item.reassignCount}`);
  if (Number.isFinite(item?.escalateCount)) parts.push(`e${item.escalateCount}`);
  return parts;
}

function compactSupervision(item) {
  return supervisionParts(item).join(" · ");
}

function taskDescription(item) {
  return item?.description || item?.progressSummary || item?.issueCategory || "委派任务";
}

function taskModel(item) {
  return item?.modelName || item?.modelId || "模型";
}

function executionModeLabel(item) {
  if (item?.executionMode === "cursor") return "Cursor 子会话";
  if (item?.executionMode === "vision") return "视觉委派";
  return "本地子代理";
}

function executionModeIcon(item) {
  if (item?.executionMode === "cursor") return "icon-[mdi--cursor-default-outline]";
  if (item?.executionMode === "vision") return "icon-[mdi--eye-outline]";
  return "icon-[mdi--account-outline]";
}

function formatDuration(ms) {
  const value = Number(ms);
  if (!Number.isFinite(value) || value <= 0) return "—";
  if (value < 1000) return `${value}ms`;
  const seconds = Math.floor(value / 1000);
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ${seconds % 60}s`;
  return `${Math.floor(minutes / 60)}h ${minutes % 60}m`;
}

async function refresh() {
  if (refreshBusy) return;
  const currentGeneration = generation;
  refreshBusy = true;
  try {
    const items = await getDelegationTaskSnapshots();
    if (currentGeneration !== generation) return;
    state.items = Array.isArray(items) ? items : [];
    state.error = "";
    return state.items.some((item) => item?.cancelable);
  } catch (error) {
    state.error = toUserError(error);
    return false;
  } finally {
    refreshBusy = false;
  }
}

async function handleCancel(item) {
  if (!item?.id || state.canceling[item.id]) return;
  state.canceling[item.id] = true;
  generation += 1;
  try {
    const canceled = await cancelDelegationTask(item.id);
    if (!canceled) throw new Error("任务已结束或不存在");
    message.success("已取消");
    generation += 1;
    await refresh();
  } catch (error) {
    state.error = toUserError(error);
  } finally {
    delete state.canceling[item.id];
  }
}

usePolling(refresh, {
  intervalMs: (hasActiveTasks) => hasActiveTasks ? activeTaskPollIntervalMs : idleTaskPollIntervalMs,
});
</script>

<template>
  <section
    v-if="visibleItems.length || state.error"
    class="border border-[var(--border-1)] bg-[var(--bg-card)]"
  >
    <div class="flex min-w-0 flex-col">
      <div class="flex items-center justify-between gap-3 border-b border-[var(--border-1)] px-[14px] py-[10px]">
        <h2 class="font-[family-name:var(--font-num)] text-[12px] uppercase tracking-[0.16em] text-[var(--text-secondary)]">
          <span class="text-[var(--text-faint)]">SEC.04</span> 委派任务
        </h2>
        <span
          class="center-row shrink-0 gap-1.5 border border-[var(--border-1)] px-2.5 py-1 font-[family-name:var(--font-num)] text-[12px] tracking-[0.06em] text-[var(--text-secondary)]"
          :title="queuedCount ? `执行中 ${runningCount} · 排队 ${queuedCount}` : '当前没有运行中的任务'"
        >
          <span class="size-1.5 rounded-full transition-colors" :class="runningCount ? 'animate-pulse bg-[#22c55e]' : 'bg-[#525252]'" />
          {{ runningCount }} 运行中<template v-if="queuedCount"> · {{ queuedCount }} 排队</template>
        </span>
      </div>
      <div v-if="state.error" class="break-words border-b border-[var(--border-1)] bg-[#2a1313] px-[14px] py-[10px] text-[12px] text-[#f0b0a8]">{{ state.error }}</div>
      <div v-if="visibleItems.length" class="grid grid-cols-1 lg:grid-cols-2">
        <div
          v-for="(item, idx) in visibleItems"
          :key="item.id"
          class="task-strip-in group relative flex min-w-0 cursor-pointer flex-col border-b border-[var(--border-1)] p-3 pl-[16px] transition-colors hover:bg-[var(--bg-hover)]"
          :class="{ 'lg:border-b-0': idx >= visibleItems.length - 2, 'lg:border-r': idx % 2 === 0 }"
          @click="openDetail(item)"
          :title="'点击查看任务详情'"
        >
          <span class="absolute inset-y-0 left-0 w-[3px]" :class="statusAccentClass(item)" aria-hidden="true" />
          <div class="flex min-w-0 items-center gap-2">
            <div class="min-w-0 flex-1 truncate text-[13px] text-[var(--text-primary)]" :title="taskDescription(item)">
              {{ taskDescription(item) }}
            </div>
            <span
              class="center-row hidden shrink-0 gap-1 border border-[var(--border-1)] px-1.5 py-0.5 font-[family-name:var(--font-num)] text-[12px] text-[var(--text-secondary)] sm:flex"
              :title="taskModel(item)"
            >
              <span class="icon-[mdi--robot-outline] text-[12px] text-[var(--text-faint)]" aria-hidden="true" />
              <span class="max-w-[140px] truncate">{{ taskModel(item) }}</span>
            </span>
            <span
              class="center-row shrink-0 gap-1.5 border px-2 py-[2px] font-[family-name:var(--font-num)] text-[12px] tracking-[0.06em]"
              :class="statusPillClass(item)"
              :title="taskStateLabel(item)"
            >
              <span class="size-1.5 rounded-full" :class="statusAccentClass(item)" aria-hidden="true" />
              {{ taskStateLabel(item) }}
            </span>
            <Button
              v-if="item.cancelable"
              variant="text"
              class="!text-[12px]"
              :disabled="Boolean(state.canceling[item.id])"
              @click.stop="handleCancel(item)"
            >
              {{ state.canceling[item.id] ? "取消中..." : "取消" }}
            </Button>
          </div>
          <div class="mt-1.5 flex min-w-0 items-center gap-2 font-[family-name:var(--font-num)] text-[12px] text-[var(--text-faint)]">
            <span class="center-row shrink-0 gap-1" :title="executionModeLabel(item)">
              <span :class="executionModeIcon(item)" class="text-[12px]" aria-hidden="true" />
              {{ executionModeLabel(item) }}
            </span>
            <template v-if="item.isSupervised">
              <span
                v-for="part in supervisionParts(item)"
                :key="part"
                class="shrink-0 border border-[var(--border-1)] px-1.5 py-[2px] text-[var(--text-faint)]"
              >
                {{ part }}
              </span>
            </template>
            <span v-if="item.progressSummary" class="min-w-0 flex-1 truncate text-[var(--text-secondary)]" :title="item.progressSummary">
              {{ item.progressSummary }}
            </span>
          </div>
        </div>
      </div>
      <div v-if="state.items.length > visibleItems.length" class="border-t border-[var(--border-1)] px-[14px] py-[8px] text-center font-[family-name:var(--font-num)] text-[12px] text-[var(--text-faint)]">
        还有 {{ state.items.length - visibleItems.length }} 个任务未显示
      </div>
    </div>
  </section>

  <FullScreenModal
    :visible="detailVisible"
    title="委派任务详情"
    max-width="640px"
    @close="closeDetail"
  >
    <div v-if="detailItem" class="flex flex-col gap-4 p-5">
      <div>
        <div class="text-[12px] uppercase tracking-wide text-[var(--text-muted)]">任务描述</div>
        <div class="mt-1 text-sm text-[var(--text-primary)]">{{ taskDescription(detailItem) }}</div>
      </div>
      <div class="grid grid-cols-2 gap-3 text-xs sm:grid-cols-3">
        <div class="border border-[var(--border-1)] bg-[var(--bg-app)] p-2.5">
          <div class="text-[12px] uppercase tracking-wide text-[var(--text-muted)]">状态</div>
          <div class="mt-1 font-medium" :class="taskStateClass(detailItem)">{{ taskStateLabel(detailItem) }}</div>
        </div>
        <div class="border border-[var(--border-1)] bg-[var(--bg-app)] p-2.5">
          <div class="text-[12px] uppercase tracking-wide text-[var(--text-muted)]">执行模型</div>
          <div class="mt-1 break-words text-[var(--text-secondary)]">{{ taskModel(detailItem) }}</div>
        </div>
        <div class="border border-[var(--border-1)] bg-[var(--bg-app)] p-2.5">
          <div class="text-[12px] uppercase tracking-wide text-[var(--text-muted)]">执行方式</div>
          <div class="mt-1 text-[var(--text-secondary)]">{{ executionModeLabel(detailItem) }}</div>
        </div>
        <div class="border border-[var(--border-1)] bg-[var(--bg-app)] p-2.5">
          <div class="text-[12px] uppercase tracking-wide text-[var(--text-muted)]">耗时</div>
          <div class="mt-1 text-[var(--text-secondary)]">{{ formatDuration(detailItem.durationMs) }}</div>
        </div>
        <div class="border border-[var(--border-1)] bg-[var(--bg-app)] p-2.5">
          <div class="text-[12px] uppercase tracking-wide text-[var(--text-muted)]">工具调用</div>
          <div class="mt-1 text-[var(--text-secondary)]">{{ detailItem.toolCallCount || 0 }} 次</div>
        </div>
        <div class="border border-[var(--border-1)] bg-[var(--bg-app)] p-2.5">
          <div class="text-[12px] uppercase tracking-wide text-[var(--text-muted)]">任务 ID</div>
          <div class="mt-1 break-all font-[family-name:var(--font-num)] text-[12px] text-[var(--text-secondary)]">{{ detailItem.id }}</div>
        </div>
      </div>
      <div v-if="detailItem.isSupervised" class="border border-[var(--border-1)] bg-[var(--bg-app)] p-2.5 text-xs">
        <div class="text-[12px] uppercase tracking-wide text-[var(--text-muted)]">监督信息</div>
        <div class="mt-1 break-words text-[var(--text-secondary)]">{{ compactSupervision(detailItem) }}</div>
      </div>
      <div v-if="detailItem.issueCategory" class="border border-[#4b3a14] bg-[#2a2313] p-2.5 text-xs">
        <div class="text-[12px] uppercase tracking-wide text-[#facc15]">问题分类</div>
        <div class="mt-1 break-words text-[#facc15]">{{ detailItem.issueCategory }}</div>
      </div>
      <div v-if="detailItem.progressSummary" class="border border-[var(--border-1)] bg-[var(--bg-app)] p-2.5 text-xs">
        <div class="text-[12px] uppercase tracking-wide text-[var(--text-muted)]">进度</div>
        <div class="mt-1 whitespace-pre-wrap break-words text-[var(--text-secondary)]">{{ detailItem.progressSummary }}</div>
      </div>
      <div v-if="detailItem.error" class="border border-[#4b1d1d] bg-[#2a1313] p-2.5 text-xs">
        <div class="text-[12px] uppercase tracking-wide text-[#f0b0a8]">错误</div>
        <div class="mt-1 whitespace-pre-wrap break-words text-[#fca5a5]">{{ detailItem.error }}</div>
      </div>
      <div class="flex justify-end gap-2">
        <Button v-if="detailItem.cancelable" variant="default" :disabled="Boolean(state.canceling[detailItem.id])" @click="handleCancel(detailItem)">
          {{ state.canceling[detailItem.id] ? "取消中..." : "取消任务" }}
        </Button>
        <Button variant="primary" @click="closeDetail">关闭</Button>
      </div>
    </div>
  </FullScreenModal>
</template>

<style scoped>
@keyframes task-strip-in {
  from {
    opacity: 0;
    transform: translateY(4px);
  }
  to {
    opacity: 1;
    transform: translateY(0);
  }
}
.task-strip-in {
  animation: task-strip-in 0.22s ease-out;
}
</style>
