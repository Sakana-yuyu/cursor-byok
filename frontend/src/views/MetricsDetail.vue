<script setup>
import Button from "@/components/ui/Button.vue";
import UsageHeatmapCalendar from "@/components/charts/UsageHeatmapCalendar.vue";
import StationSpendClearButton from "@/components/StationSpendClearButton.vue";
import { useStationSpend } from "@/composables/useStationSpend";
import { fetchProviderEvents } from "@/services/clientApi";
import { formatCompactInteger } from "@/utils/numberFormat";
import { computed, onMounted, onUnmounted, ref, watch } from "vue";
import { useRouter } from "vue-router";
import * as echarts from "echarts/core";
import { LineChart } from "echarts/charts";
import {
  GridComponent,
  LegendComponent,
  TitleComponent,
  TooltipComponent,
  DataZoomComponent,
} from "echarts/components";
import { CanvasRenderer } from "echarts/renderers";

echarts.use([
  LineChart,
  GridComponent,
  LegendComponent,
  TitleComponent,
  TooltipComponent,
  DataZoomComponent,
  CanvasRenderer,
]);

const router = useRouter();

// turn_finalized 会携带与 provider_call 重复的 token，只能用于轮次，不能进入 token 图
function isProviderCallEvent(ev) {
  const kind = String(ev?.kind || "").trim();
  return !kind || kind === "provider_call";
}

// --- 数据加载 ---
const allEvents = ref([]);
const loading = ref(false);
const error = ref("");

// 请求序号守卫：切换时间范围产生并发在飞请求时，后返回的旧响应不得覆盖新数据。
let loadEventsSeq = 0;

async function loadEvents() {
  const seq = ++loadEventsSeq;
  rangeNow.value = Date.now();
  loading.value = true;
  error.value = "";
  try {
    const data = await fetchProviderEvents(rangeStart.value, rangeEnd.value, "");
    if (seq !== loadEventsSeq) return;
    const rows = Array.isArray(data) ? data : [];
    allEvents.value = rows.filter(isProviderCallEvent);
  } catch (e) {
    if (seq !== loadEventsSeq) return;
    error.value = String(e?.message || e || "加载失败");
  } finally {
    if (seq === loadEventsSeq) loading.value = false;
  }
}

function formatSpend(row) {
  const cost = row?.estimatedCostUsd;
  if (cost == null || !Number.isFinite(Number(cost))) return "未计价";
  const value = Number(cost);
  const currency = String(row?.currency || "USD").trim() || "USD";
  const decimals = value !== 0 && Math.abs(value) < 0.01 ? 4 : 2;
  return `${currency} ${value.toFixed(decimals)}`;
}

function pricingSourceLabel(source) {
  const labels = { official: "官方价", catalog: "中转站探测价", configured: "手动配置", average: "均价估算" };
  return labels[String(source || "").trim()] || "";
}

// --- 年度热力图（独立于页面时间范围：固定拉最近 365 天） ---
const heatmapEvents = ref([]);
async function loadHeatmapEvents() {
  try {
    const end = Date.now();
    const start = end - 365 * 86400_000;
    const data = await fetchProviderEvents(start, end, "");
    heatmapEvents.value = (Array.isArray(data) ? data : []).filter(isProviderCallEvent);
  } catch {
    heatmapEvents.value = [];
  }
}

// --- 时间范围 ---
const timeRanges = [
  { key: "today", label: "当日" },
  { key: "24h", label: "近24小时" },
  { key: "3d", label: "近3天" },
  { key: "7d", label: "近7天" },
  { key: "30d", label: "近30天" },
  { key: "all", label: "全部" },
  { key: "custom", label: "自定义" },
];
const selectedRange = ref("24h");
const customStart = ref("");
const customEnd = ref("");
// 自然语言解析出的精确毫秒区间（优先于日期输入框；手动改日期时自动失效）。
const customStartExact = ref(null);
const customEndExact = ref(null);

// --- 自然语言时间范围 ---
// 支持的输入（中文 + 常见格式，回车应用）：
//   近3小时 / 最近2天 / 半小时            —— 相对现在
//   1小时前 / 30分钟前到现在               —— 同上
//   今天 / 今天9点 / 昨天 / 本周 / 本月 / 上周 / 上月 —— 自然日/周/月
//   8月23日 / 8/23 / 2026-08-23           —— 某一整天
//   8月23日 9:00 至现在 / 2026-08-23 09:00 ~ 2026-08-25 —— 显式区间
const nlRangeInput = ref("");
const nlRangeError = ref("");

const NL_UNITS = { 分钟: 60_000, 小时: 3600_000, 天: 86400_000, 日: 86400_000, 周: 7 * 86400_000, 月: 30 * 86400_000 };

function parseNaturalPoint(text) {
  const s = String(text || "").trim();
  if (!s) return null;
  if (/^(现在|now)$/i.test(s)) return { ms: Date.now() };
  // 近N单位 / 最近N单位 / N分钟(小)时(天)(周)(月)前(到现在) / 半小时 / 1个半小时
  let m = s.match(/^(?:近|最近)?\s*半\s*(个)?\s*(分钟|小时)$/);
  if (m) return { ms: Date.now() - Math.floor(NL_UNITS[m[2]] / 2) };
  m = s.match(/^(?:近|最近)?\s*(\d+)\s*个\s*半\s*(分钟|小时|天|日|周)\s*前?$/);
  if (m) return { ms: Date.now() - Math.floor((parseInt(m[1], 10) + 0.5) * NL_UNITS[m[2]]) };
  m = s.match(/^(?:近|最近)\s*(\d+(?:\.\d+)?)\s*(个)?\s*(分钟|小时|天|日|周|月)$/);
  if (m) return { ms: Date.now() - Math.round(parseFloat(m[1]) * NL_UNITS[m[3]]) };
  m = s.match(/^(\d+(?:\.\d+)?)\s*(个)?\s*(分钟|小时|天|日|周|月)\s*前?(?:\s*(?:到|至)\s*(?:现在|now))?$/);
  if (m) return { ms: Date.now() - Math.round(parseFloat(m[1]) * NL_UNITS[m[3]]) };
  // 今天/昨天/本周/本月/上周/上月（含可选 N点 / N:MM）
  const startOfDay = (d) => { const x = new Date(d); x.setHours(0, 0, 0, 0); return x; };
  const parseClock = (rest, base) => {
    // N点半 / N点一刻 / N点三刻 → 分钟；N点M / N:M 原样。无时刻时按当天 0 点。
    const halfMatch = rest.match(/^\s*(\d{1,2})\s*[点时]\s*(半|一刻|三刻)\s*$/);
    if (halfMatch) {
      const h = parseInt(halfMatch[1], 10);
      const min = { "半": 30, "一刻": 15, "三刻": 45 }[halfMatch[2]];
      if (h > 23) return null;
      const x = new Date(base); x.setHours(h, min, 0, 0); return x;
    }
    const c = rest.match(/^(?:\s*(\d{1,2})[点时:：](\d{1,2})?)?/);
    const h = c && c[1] ? parseInt(c[1], 10) : 0;
    const min = c && c[2] ? parseInt(c[2], 10) : 0;
    if (!Number.isFinite(h) || h > 23 || min > 59) return null;
    const x = new Date(base); x.setHours(h, min, 0, 0); return x;
  };
  m = s.match(/^(今天|今日)(.*)$/);
  if (m) { const b = parseClock(m[2], startOfDay(new Date())); return b ? { ms: b.getTime() } : null; }
  if (/^(昨天|昨日)$/.test(s)) {
    const d = startOfDay(new Date()); d.setDate(d.getDate() - 1);
    return { ms: d.getTime(), endExclusive: d.getTime() + 86400_000 };
  }
  if (/^本周$/.test(s)) { const d = startOfDay(new Date()); return { ms: d.getTime() - ((d.getDay() + 6) % 7) * 86400_000 }; }
  if (/^本月$/.test(s)) { const d = new Date(); return { ms: new Date(d.getFullYear(), d.getMonth(), 1).getTime() }; }
  if (/^上周$/.test(s)) {
    const d = startOfDay(new Date());
    const thisMonday = d.getTime() - ((d.getDay() + 6) % 7) * 86400_000;
    return { ms: thisMonday - 7 * 86400_000, endExclusive: thisMonday };
  }
  if (/^上月$/.test(s)) {
    const d = new Date();
    return { ms: new Date(d.getFullYear(), d.getMonth() - 1, 1).getTime(), endExclusive: new Date(d.getFullYear(), d.getMonth(), 1).getTime() };
  }
  // 绝对日期：2026-08-23 / 8月23日 / 8/23（默认当年），可带 N点 / N:MM，可带 结尾"整天/至今"
  m = s.match(/^(?:(\d{4})[-/.])?(\d{1,2})[月/.-](\d{1,2})[日号]?(.*)$/);
  if (m) {
    const year = m[1] ? parseInt(m[1], 10) : new Date().getFullYear();
    const base = new Date(year, parseInt(m[2], 10) - 1, parseInt(m[3], 10));
    if (base.getDate() !== parseInt(m[3], 10)) return null; // 2月30日 之类的非法日期
    const rest = String(m[4] || "").trim();
    if (rest === "" || /^(至今|到现在)$/.test(rest)) {
      const p = parseClock(rest.replace(/^(至今|到现在)$/, ""), base);
      // 非法时刻（如 25点）返回 null，不能直接 p.getTime() 崩掉解析。
      if (!p) return null;
      return { ms: p.getTime(), endExclusive: rest ? null : base.getTime() + 86400_000 };
    }
    const p = parseClock(rest, base);
    return p ? { ms: p.getTime() } : null;
  }
  return null;
}

function parseNaturalTimeRange(input) {
  const s = String(input || "").trim();
  if (!s) return null;
  // 区间：A 到/至/~ B（B 侧只有日期时取当天末尾，包含全天数据）
  const m = s.match(/^(.+?)\s*(?:到|至|~|—|–)\s*(.+)$/);
  if (m) {
    const a = parseNaturalPoint(m[1]);
    const b = parseNaturalPoint(m[2]);
    if (a && b && b.ms > a.ms) {
      return { start: a.ms, end: b.endExclusive ?? b.ms };
    }
    return null;
  }
  const p = parseNaturalPoint(s);
  if (!p) return null;
  if (p.endExclusive) return { start: p.ms, end: p.endExclusive };
  return { start: p.ms, end: Date.now() };
}

function applyNaturalRange() {
  nlRangeError.value = "";
  const parsed = parseNaturalTimeRange(nlRangeInput.value);
  if (!parsed) {
    nlRangeError.value = "无法识别，试试：近3小时 / 昨天到今天 / 8月23日 9点 至现在";
    return;
  }
  customStartExact.value = parsed.start;
  customEndExact.value = parsed.end;
  customStart.value = "";
  customEnd.value = "";
  selectedRange.value = "custom";
}

const customRangeSummary = computed(() => {
  if (selectedRange.value !== "custom" || customStartExact.value == null) return "";
  const fmt = (ms) => {
    const d = new Date(ms);
    const pad = (n) => String(n).padStart(2, "0");
    return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
  };
  const end = customEndExact.value != null ? customEndExact.value : Date.now();
  return `${fmt(customStartExact.value)} ~ ${fmt(end)}`;
});

// 手动修改日期输入时解除自然语言精确区间的覆盖。
watch([customStart, customEnd], () => {
  if (customStart.value || customEnd.value) {
    customStartExact.value = null;
    customEndExact.value = null;
  }
});

// dir-1「仪器面板」：直角 chip；激活态用 active-bg/active-text + 40% 绿框
// （品牌绿实底配白字对比度约 2.9:1，达不到 4.5:1 底线）
const chipBaseClass =
  "px-3 py-1.5 text-xs transition-colors border";
const chipActiveClass = "border-[#10AD5D]/40 bg-[var(--active-bg)] text-[var(--active-text)]";
const chipIdleClass =
  "border-[var(--border-2)] bg-[var(--bg-card)] text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]";

// 相对时间范围（当日/近N小时等）的“现在”锚点：每次加载数据前刷新，
// 避免 computed 缓存导致停留在页面打开时刻的冻结窗口。
const rangeNow = ref(Date.now());

const rangeStart = computed(() => {
  const now = new Date(rangeNow.value);
  switch (selectedRange.value) {
    case "today": {
      const d = new Date(now.getFullYear(), now.getMonth(), now.getDate());
      return d.getTime();
    }
    case "24h":
      return rangeNow.value - 24 * 3600_000;
    case "3d":
      return rangeNow.value - 3 * 86400_000;
    case "7d":
      return rangeNow.value - 7 * 86400_000;
    case "30d":
      return rangeNow.value - 30 * 86400_000;
    case "all":
      return 0;
    case "custom":
      if (customStartExact.value != null) return customStartExact.value;
      return customStart.value ? new Date(`${customStart.value}T00:00:00`).getTime() : 0;
    default:
      return 0;
  }
});
const rangeEnd = computed(() => {
  if (selectedRange.value === "custom") {
    // 自然语言精确区间优先（毫秒级，不追加整天余量）。
    if (customEndExact.value != null) return customEndExact.value;
    if (customEnd.value) {
      const day = new Date(`${customEnd.value}T00:00:00`);
      return day.setDate(day.getDate() + 1);
    }
  }
  return rangeNow.value;
});

// 自定义日期可以只填一端查看，清除时必须明确两端，避免把空日期当作全部历史。
const invalidSpendRange = computed(() => selectedRange.value === "custom" && (
  (!customStart.value && customStartExact.value == null) ||
  (!customEnd.value && customEndExact.value == null) ||
  !(rangeStart.value >= 0 && rangeEnd.value > rangeStart.value)
));
const {
  rows: spendRows,
  loading: spendLoading,
  error: spendError,
  canClear: canClearSpend,
  clear: clearSpend,
  load: loadSpend,
} = useStationSpend(() => {
  rangeNow.value = Date.now();
  return { startUnixMs: rangeStart.value, endUnixMs: rangeEnd.value };
});
// 站点消耗默认收起以压缩首屏信息量；加载失败时自动展开，避免错误被折叠隐藏。
const spendExpanded = ref(false);
watch(spendError, (val) => {
  if (val) spendExpanded.value = true;
});

const spendClearDisabled = computed(() => !canClearSpend.value || invalidSpendRange.value);

// --- 模型筛选 ---
const selectedModel = ref(""); // "" = 全部
const modelList = computed(() => {
  const set = new Set();
  for (const ev of allEvents.value) {
    const m = String(ev.model || "").trim();
    if (m) set.add(m);
  }
  return Array.from(set).sort();
});

// --- 过滤后的事件（已在加载时去掉 turn_finalized） ---
const filteredEvents = computed(() => {
  const start = rangeStart.value;
  const end = rangeEnd.value;
  const model = selectedModel.value;
  return allEvents.value.filter((ev) => {
    const ts = new Date(ev.at).getTime();
    if (!Number.isFinite(ts) || ts < start || ts >= end) return false;
    if (model && String(ev.model || "").trim() !== model) return false;
    return true;
  });
});

// --- 汇总数字 ---
const summary = computed(() => {
  let input = 0, output = 0, cacheRead = 0, cacheWrite = 0, total = 0, count = 0;
  for (const ev of filteredEvents.value) {
    input += ev.inputTokens || 0;
    output += ev.outputTokens || 0;
    cacheRead += ev.cacheReadTokens || 0;
    cacheWrite += ev.cacheWriteTokens || 0;
    total += ev.totalTokens || 0;
    count++;
  }
  const cacheRate = input + cacheRead > 0 ? cacheRead / (input + cacheRead) : null;
  return { input, output, cacheRead, cacheWrite, total, count, cacheRate };
});

// --- 按小时分桶 ---
const bucketSizeHours = computed(() => {
  const span = rangeEnd.value - rangeStart.value;
  if (span <= 48 * 3600_000) return 1;   // ≤48h → 每小时
  if (span <= 7 * 86400_000) return 6;   // ≤7d → 每6小时
  if (span <= 30 * 86400_000) return 24; // ≤30d → 每天
  return 24;
});

const chartData = computed(() => {
  const bucketMs = bucketSizeHours.value * 3600_000;
  const start = Math.floor(rangeStart.value / bucketMs) * bucketMs;
  const end = rangeEnd.value;
  const buckets = new Map();
  for (let ts = start; ts < end; ts += bucketMs) {
    buckets.set(ts, { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0, count: 0 });
  }
  for (const ev of filteredEvents.value) {
    const ts = Math.floor(new Date(ev.at).getTime() / bucketMs) * bucketMs;
    const b = buckets.get(ts);
    if (!b) continue;
    b.input += ev.inputTokens || 0;
    b.output += ev.outputTokens || 0;
    b.cacheRead += ev.cacheReadTokens || 0;
    b.cacheWrite += ev.cacheWriteTokens || 0;
    b.total += ev.totalTokens || 0;
    b.count++;
  }
  const sorted = Array.from(buckets.entries()).sort((a, b) => a[0] - b[0]);
  return {
    timestamps: sorted.map(([ts]) => ts),
    input: sorted.map(([, v]) => v.input),
    output: sorted.map(([, v]) => v.output),
    cacheRead: sorted.map(([, v]) => v.cacheRead),
    cacheWrite: sorted.map(([, v]) => v.cacheWrite),
    total: sorted.map(([, v]) => v.total),
    cacheRate: sorted.map(([, v]) => {
      const denom = v.input + v.cacheRead;
      return denom > 0 ? +(v.cacheRead / denom * 100).toFixed(2) : 0;
    }),
  };
});

function formatBucketLabel(ts) {
  const d = new Date(ts);
  const pad = (n) => String(n).padStart(2, "0");
  if (bucketSizeHours.value >= 24) {
    return `${d.getMonth() + 1}/${d.getDate()}`;
  }
  return `${d.getMonth() + 1}/${d.getDate()} ${pad(d.getHours())}:00`;
}

// --- ECharts ---
const chartContainer = ref(null);
let chartInstance = null;

function buildChartOption() {
  const cd = chartData.value;
  const xLabels = cd.timestamps.map(formatBucketLabel);
  // 图表图例与曲线用同一组字符串，避免图表库将响应式翻译对象识别为配置对象。
  const labels = ["输入", "输出", "缓存读取", "缓存写入", "总消耗", "缓存率(%)"].map(String);
  return {
    backgroundColor: "transparent",
    tooltip: {
      trigger: "axis",
      backgroundColor: "#1e1e1e",
      borderColor: "#3a3a3a",
      textStyle: { color: "#e0e0e0", fontSize: 12 },
    },
    legend: {
      data: labels,
      textStyle: { color: "#a0a0a0", fontSize: 11 },
      top: 0,
    },
    grid: { left: 60, right: 60, top: 52, bottom: 60 },
    xAxis: {
      type: "category",
      data: xLabels,
      axisLabel: { color: "#999", fontSize: 10, hideOverlap: true, interval: "auto" },
      axisLine: { lineStyle: { color: "#3a3a3a" } },
    },
    yAxis: [
      {
        type: "value",
        name: "Tokens",
        minInterval: 1,
        nameTextStyle: { color: "#888", fontSize: 10 },
        axisLabel: {
          color: "#888",
          fontSize: 10,
          formatter: (val) => formatCompactInteger(val),
        },
        splitLine: { lineStyle: { color: "#2a2a2a" } },
      },
      {
        type: "value",
        name: labels[5],
        nameTextStyle: { color: "#888", fontSize: 10 },
        min: 0,
        max: 100,
        axisLabel: { color: "#888", fontSize: 10, formatter: "{value}%" },
        splitLine: { show: false },
      },
    ],
    dataZoom: [
      { type: "inside", start: 0, end: 100 },
      { type: "slider", start: 0, end: 100, height: 16, bottom: 8, borderColor: "#333", fillerColor: "rgba(16,173,93,0.1)" },
    ],
    series: [
      { name: labels[0], type: "line", smooth: true, symbol: "none", itemStyle: { color: "#60a5fa" }, data: cd.input },
      { name: labels[1], type: "line", smooth: true, symbol: "none", itemStyle: { color: "#34d399" }, data: cd.output },
      { name: labels[2], type: "line", smooth: true, symbol: "none", itemStyle: { color: "#fbbf24" }, data: cd.cacheRead },
      { name: labels[3], type: "line", smooth: true, symbol: "none", itemStyle: { color: "#f87171" }, data: cd.cacheWrite },
      { name: labels[4], type: "line", smooth: true, symbol: "none", itemStyle: { color: "#a78bfa" }, data: cd.total },
      { name: labels[5], type: "line", smooth: true, symbol: "none", yAxisIndex: 1, itemStyle: { color: "#22d3ee" }, areaStyle: { opacity: 0.08 }, data: cd.cacheRate },
    ],
  };
}

function renderChart() {
  if (!chartContainer.value) return;
  if (!chartInstance) {
    chartInstance = echarts.init(chartContainer.value, null, { renderer: "canvas" });
  }
  chartInstance.setOption(buildChartOption(), true);
}

function resizeChart() {
  chartInstance?.resize();
}

watch([chartData, selectedModel, selectedRange], () => {
  renderChart();
});

// 站点消耗与事件图表复用相同时间范围；watch 原始输入而非派生的 rangeStart/rangeEnd，
// 否则 loadEvents 内更新 rangeNow 会让 watch 再次触发形成加载循环。
watch([selectedRange, customStart, customEnd, customStartExact, customEndExact], () => {
  loadSpend();
  loadEvents();
});

onMounted(async () => {
  window.addEventListener("resize", resizeChart);
  await Promise.all([loadEvents(), loadSpend(), loadHeatmapEvents()]);
  renderChart();
});
onUnmounted(() => {
  window.removeEventListener("resize", resizeChart);
  chartInstance?.dispose();
  chartInstance = null;
});

function formatRate(v) {
  if (v == null) return "-";
  return `${(v * 100).toFixed(2)}%`;
}
</script>

<template>
  <div class="flex h-full min-h-0 flex-col overflow-hidden p-4 pt-0 text-[var(--text-primary)]">
    <div class="min-h-0 flex-1 overflow-y-auto pr-1">
      <div class="flex flex-col gap-4 pb-2">
        <!-- 顶部：返回 + 标题 -->
        <div class="flex items-center justify-end gap-3 border-b border-[var(--border-1)] pb-3">
          <Button variant="default" :disabled="loading" @click="() => { loadEvents(); loadSpend(); loadHeatmapEvents(); }">{{ loading ? "刷新中..." : "刷新数据" }}</Button>
        </div>

        <div v-if="error" class="border border-[#4b1d1d] bg-[#2a1313] px-3 py-2 text-sm text-[#fca5a5]">{{ error }}</div>

        <!-- 时间范围选择 + 模型筛选 -->
        <div class="flex flex-wrap items-center gap-3">
          <div class="flex flex-wrap gap-1">
            <button
              v-for="r in timeRanges"
              :key="r.key"
              type="button"
              :class="[chipBaseClass, selectedRange === r.key ? chipActiveClass : chipIdleClass]"
              @click="selectedRange = r.key"
            >{{ r.label }}</button>
          </div>
          <div v-if="selectedRange === 'custom'" class="flex items-center gap-1 text-xs text-[var(--text-secondary)]">
            <input v-model="customStart" type="date" class="h-8 border border-[var(--border-2)] bg-[var(--bg-card)] px-2 text-xs text-[var(--text-primary)] outline-none focus:border-[#10AD5D]" />
            <span>~</span>
            <input v-model="customEnd" type="date" class="h-8 border border-[var(--border-2)] bg-[var(--bg-card)] px-2 text-xs text-[var(--text-primary)] outline-none focus:border-[#10AD5D]" />
          </div>
          <div
            class="ml-auto flex items-center gap-2"
            :title="'支持：近3小时 / 昨天 / 8月23日 9点 至现在 / 2026-08-23 09:00 至 2026-08-25'"
          >
            <input
              v-model="nlRangeInput"
              type="text"
              placeholder="自然语言时间范围，如：近3小时"
              class="h-8 w-[220px] border border-[var(--border-2)] bg-[var(--bg-card)] px-2 text-xs text-[var(--text-primary)] outline-none focus:border-[#10AD5D]"
              @keydown.enter.prevent="applyNaturalRange"
            />
            <Button variant="default" @click="applyNaturalRange">应用</Button>
          </div>
          <div v-if="selectedRange === 'custom' && customRangeSummary" class="w-full text-xs text-[#10AD5D]">
            当前区间：{{ customRangeSummary }}（自然语言解析）
          </div>
          <div v-if="nlRangeError" class="w-full text-xs text-[#fca5a5]">{{ nlRangeError }}</div>
          <select v-model="selectedModel" class="h-8 border border-[var(--border-2)] bg-[var(--bg-card)] px-2 text-xs text-[var(--text-primary)] outline-none focus:border-[#10AD5D]">
            <option value="">全部模型</option>
            <option v-for="m in modelList" :key="m" :value="m">{{ m }}</option>
          </select>
        </div>

        <!-- 汇总卡片 -->
        <div class="grid grid-cols-3 gap-px border border-[var(--border-1)] bg-[var(--border-1)] md:grid-cols-6">
          <div class="bg-[var(--bg-card)] px-3 py-2.5">
            <div class="text-[11px] uppercase tracking-wider text-[var(--text-faint)]">输入</div>
            <div class="mt-1 text-lg text-[var(--text-primary)]" style="font-family: var(--font-num)">{{ formatCompactInteger(summary.input) }}</div>
          </div>
          <div class="bg-[var(--bg-card)] px-3 py-2.5">
            <div class="text-[11px] uppercase tracking-wider text-[var(--text-faint)]">输出</div>
            <div class="mt-1 text-lg text-[var(--text-primary)]" style="font-family: var(--font-num)">{{ formatCompactInteger(summary.output) }}</div>
          </div>
          <div class="bg-[var(--bg-card)] px-3 py-2.5">
            <div class="text-[11px] uppercase tracking-wider text-[var(--text-faint)]">缓存读取</div>
            <div class="mt-1 text-lg text-[var(--text-primary)]" style="font-family: var(--font-num)">{{ formatCompactInteger(summary.cacheRead) }}</div>
          </div>
          <div class="bg-[var(--bg-card)] px-3 py-2.5">
            <div class="text-[11px] uppercase tracking-wider text-[var(--text-faint)]">缓存写入</div>
            <div class="mt-1 text-lg text-[var(--text-primary)]" style="font-family: var(--font-num)">{{ formatCompactInteger(summary.cacheWrite) }}</div>
          </div>
          <div class="bg-[var(--bg-card)] px-3 py-2.5">
            <div class="text-[11px] uppercase tracking-wider text-[var(--text-faint)]">总消耗</div>
            <div class="mt-1 text-lg text-[var(--text-primary)]" style="font-family: var(--font-num)">{{ formatCompactInteger(summary.total) }}</div>
          </div>
          <div class="bg-[var(--bg-card)] px-3 py-2.5">
            <div class="text-[11px] uppercase tracking-wider text-[var(--text-faint)]">缓存率</div>
            <div class="mt-1 text-lg" :class="summary.cacheRate != null && summary.cacheRate > 0.3 ? 'text-[#6ee7a5]' : 'text-[var(--text-primary)]'" style="font-family: var(--font-num)">{{ formatRate(summary.cacheRate) }}</div>
          </div>
        </div>

        <!-- ECharts 折线图：图例说明并入卡片底部，减少一张独立卡片 -->
        <div class=" border border-[var(--border-1)] bg-[var(--bg-card)] p-3">
          <div ref="chartContainer" class="h-[340px] w-full"></div>
          <div class="mt-2 flex flex-wrap items-center gap-x-4 gap-y-1 border-t border-[var(--border-1)] px-1 pt-2 text-[11px] text-[var(--text-primary)]">
            <span class="center-row gap-1.5" title="用户发送的内容"><i class="size-2 rounded-full bg-[#60a5fa]" />输入</span>
            <span class="center-row gap-1.5" title="模型生成的内容"><i class="size-2 rounded-full bg-[#34d399]" />输出</span>
            <span class="center-row gap-1.5" title="从缓存复用的内容"><i class="size-2 rounded-full bg-[#fbbf24]" />缓存读取</span>
            <span class="center-row gap-1.5" title="写入缓存的内容"><i class="size-2 rounded-full bg-[#f87171]" />缓存写入</span>
            <span class="center-row gap-1.5" title="以上四项之和"><i class="size-2 rounded-full bg-[#a78bfa]" />总消耗</span>
            <span class="center-row gap-1.5" title="缓存读取占输入比例"><i class="size-2 rounded-full bg-[#22d3ee]" />缓存率</span>
          </div>
        </div>

        <!-- 年度使用热力图（固定最近一年，不随时间范围筛选）：默认收起压缩首屏，
             汇总数字仍展示在标题行 -->
        <UsageHeatmapCalendar :events="heatmapEvents" collapsible :default-expanded="false" />

        <!-- 站点消耗（按中转站聚合）：默认收起，出错时自动展开提示 -->
        <div class=" border border-[var(--border-1)] bg-[var(--bg-card)] px-4 py-3">
          <div class="flex items-center gap-2">
          <button
            type="button"
            class="flex min-w-0 flex-1 items-center justify-between gap-2 text-left"
            :aria-expanded="spendExpanded"
            @click="spendExpanded = !spendExpanded"
          >
            <div class="center-row gap-3">
              <div class="text-sm font-medium text-[var(--text-primary)]">站点消耗</div>
              <div class="text-xs text-[var(--text-secondary)]">{{ spendLoading ? "加载中..." : `${spendRows.length} 个站点` }}</div>
            </div>
            <span
              class="icon-[mdi--chevron-down] shrink-0 text-[16px] text-[var(--text-secondary)] transition-transform"
              :class="spendExpanded ? 'rotate-180' : ''"
              aria-hidden="true"
            />
          </button>
              <span
                v-if="invalidSpendRange"
                class="text-xs text-[var(--text-secondary)]"
              >
                清除前请选择有效的起止日期
              </span>
              <StationSpendClearButton
                all-stations
                current-range
                :disabled="spendClearDisabled"
                @clear="clearSpend"
              />
          </div>
          <div v-show="spendExpanded" class="mt-3">
            <div v-if="spendError" class="border border-[#4b1d1d] bg-[#2a1313] px-3 py-2 text-sm text-[#fca5a5]">{{ spendError }}</div>
            <div v-else-if="spendRows.length === 0" class="py-6 text-center text-xs text-[var(--text-secondary)]">暂无站点消耗数据</div>
            <table v-else class="w-full text-xs">
              <thead>
                <tr class="border-b border-[var(--border-1)] text-left text-[11px] uppercase tracking-wider text-[var(--text-faint)]">
                  <th class="py-2 pr-3 font-normal">站点</th>
                  <th class="py-2 pr-3 font-normal">渠道</th>
                  <th class="py-2 pr-3 text-right font-normal">请求数</th>
                  <th class="py-2 pr-3 text-right font-normal">总 tokens</th>
                  <th class="py-2 text-right font-normal">花费</th>
                  <th class="w-12 py-2 text-right font-normal">
                    操作
                  </th>
                </tr>
              </thead>
              <tbody>
                <tr v-for="(row, i) in spendRows" :key="i" class="border-b border-[var(--border-1)] text-[var(--text-secondary)] last:border-0">
                  <td class="py-2 pr-3 text-[var(--text-primary)]">{{ row.station || "-" }}</td>
                  <td class="py-2 pr-3 text-[var(--text-secondary)]">{{ row.provider || "-" }}</td>
                  <td class="py-2 pr-3 text-right" style="font-family: var(--font-num)">{{ formatCompactInteger(row.providerCalls || 0) }}</td>
                  <td class="py-2 pr-3 text-right" style="font-family: var(--font-num)">{{ formatCompactInteger(row.totalTokens || 0) }}</td>
                  <td class="py-2 text-right" :class="row.estimatedCostUsd == null ? 'text-[var(--text-secondary)]' : 'text-[#6ee7a5]'" style="font-family: var(--font-num)">
                    <div>{{ formatSpend(row) }}</div>
                    <div v-if="row.pricingSource" class="mt-0.5 text-[10px] text-[var(--text-secondary)]">{{ pricingSourceLabel(row.pricingSource) }}</div>
                  </td>
                  <td class="py-2 text-right">
                    <StationSpendClearButton
                      :station="row.station"
                      :disabled="spendClearDisabled"
                      @clear="clearSpend"
                    />
                  </td>
                </tr>
              </tbody>
            </table>
          </div>
        </div>

        <!-- 请求明细数 -->
        <div class="text-xs text-[var(--text-secondary)]">
          范围内 {{ summary.count }} 次请求 · 分桶粒度 {{ bucketSizeHours }} 小时/桶
        </div>
      </div>
    </div>
  </div>
</template>
