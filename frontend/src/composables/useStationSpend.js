import { computed, onBeforeUnmount, onMounted, ref } from "vue";
import { useMessage } from "@/composables/useMessage";
import { showModal } from "@/composables/useModal";
import { clearProviderSpend, fetchProviderSpendSummary } from "@/services/clientApi";
import { runtimeEvents } from "@/services/runtimeAdapter";
import { safeErrorLogAttributes, toUserError } from "@/utils/errorContract";

const SPEND_CLEARED = "metrics:station-spend-cleared";

function confirmContent(allStations, { startUnixMs, endUnixMs }) {
  const impact = "会话统计、请求明细和站点余额不受影响。清除后无法撤销。";
  if (!startUnixMs && !endUnixMs) {
    const scope = allStations ? "将清空所有站点的历史消耗。" : "将清除该站点所有渠道的历史消耗。";
    return [scope, impact].join("\n");
  }
  const scope = allStations
    ? "将清除当前时间范围内所有站点的消耗，包含全部模型。"
    : "将清除该站点在当前时间范围内的消耗，包含所有渠道和模型。";
  const start = startUnixMs ? new Date(startUnixMs).toLocaleString() : "最早记录";
  const end = new Date(endUnixMs - 1).toLocaleString();
  return [scope, `${start} 至 ${end}`, impact].join("\n");
}

export function useStationSpend(getRange = () => ({ startUnixMs: 0, endUnixMs: 0 })) {
  const message = useMessage();
  const viewId = globalThis.crypto?.randomUUID?.();
  const rows = ref([]);
  const loading = ref(false);
  const error = ref("");
  const clearing = ref(false);
  const canClear = computed(() => rows.value.length > 0 && !loading.value && !clearing.value && !error.value);
  let displayedRange;
  let loadSeq = 0;

  async function load() {
    const seq = ++loadSeq;
    const range = getRange();
    loading.value = true;
    error.value = "";
    try {
      const data = await fetchProviderSpendSummary(range.startUnixMs, range.endUnixMs);
      if (seq !== loadSeq) return;
      rows.value = Array.isArray(data) ? data : [];
      displayedRange = range;
    } catch (cause) {
      if (seq !== loadSeq) return;
      error.value = toUserError(cause) || "读取站点消耗失败";
      rows.value = [];
    } finally {
      if (seq === loadSeq) loading.value = false;
    }
  }

  async function notifyOtherWindows() {
    try {
      await runtimeEvents.Emit(SPEND_CLEARED, viewId);
    } catch (cause) {
      console.warn("[StationSpend]", safeErrorLogAttributes(cause, { operation: "stationSpend.notify" }));
    }
  }

  async function clear({ allStations, station }) {
    if (!canClear.value || (!allStations && !station?.trim())) return;
    // 清除范围以用户看到的汇总为准，确认期间的自动刷新不能扩大范围。
    const scope = { ...displayedRange, allStations, station };
    clearing.value = true;
    try {
      const confirmed = await showModal({
        title: allStations ? "清空站点消耗？" : `清除「${station}」的消耗？`,
        content: confirmContent(allStations, scope),
        confirmText: "确认清除",
        cancelText: "取消",
      });
      if (!confirmed) return;
      await clearProviderSpend(scope);
      message.success("已清除站点消耗");
      void notifyOtherWindows();
      await load();
    } catch (cause) {
      message.error(`清除站点消耗失败：${toUserError(cause)}`);
    } finally {
      clearing.value = false;
    }
  }

  let unsubscribe;
  onMounted(() => {
    unsubscribe = runtimeEvents.On(SPEND_CLEARED, (event) => {
      if (!viewId || event.data !== viewId) void load();
    });
  });
  onBeforeUnmount(() => unsubscribe?.());

  return { rows, loading, error, canClear, load, clear };
}
