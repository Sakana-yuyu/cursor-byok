<script setup>
import ProviderUsageWindows from "@/components/provider/ProviderUsageWindows.vue";
import Card from "@/components/ui/Card.vue";
import StationSpendClearButton from "@/components/StationSpendClearButton.vue";
import { useStationSpend } from "@/composables/useStationSpend";
import { queryAllProviderBalances } from "@/services/clientApi";
import {
  SUPPLIER_GROUP_MODE_CONNECTION,
  SUPPLIER_GROUP_MODE_NAME,
  loadSupplierGroupMode,
  normalizeSupplierBaseURL,
} from "@/utils/supplierGrouping";
import { computed, ref, watch, onBeforeUnmount, onMounted } from "vue";
import { usePolling } from "@/composables/usePolling";
import { appState } from "@/state/appState";
import { onAccountSync } from "@/utils/accountSync";

const { rows, loading, error, canClear, load, clear } = useStationSpend();
const stationCount = computed(() => new Set(rows.value.map((row) => row.station)).size);

// 已配置余额查询的模型通道余额，供首页查看余额消耗。
const balances = ref([]);
const balancesLoading = ref(false);
const balancesError = ref("");

// 余额分组展示模式：复用模型配置供应商的分组语义（名称分组 / 连接分组）。
const balanceGroupMode = ref(loadSupplierGroupMode());
function toggleBalanceGroupMode() {
  balanceGroupMode.value =
    balanceGroupMode.value === SUPPLIER_GROUP_MODE_NAME
      ? SUPPLIER_GROUP_MODE_CONNECTION
      : SUPPLIER_GROUP_MODE_NAME;
}

// 站点余额面板展示开关：默认关闭，偏好持久化到 localStorage。
const BALANCE_VISIBLE_STORAGE_KEY = "cursor-byok.showStationBalance";
const balanceVisible = ref(loadBalanceVisible());
function loadBalanceVisible() {
  try {
    return localStorage.getItem(BALANCE_VISIBLE_STORAGE_KEY) === "1";
  } catch {
    return false;
  }
}
function toggleBalanceVisible() {
  balanceVisible.value = !balanceVisible.value;
  try {
    localStorage.setItem(BALANCE_VISIBLE_STORAGE_KEY, balanceVisible.value ? "1" : "0");
  } catch {
    /* ignore */
  }
}

// 计费查询全局开关（设置中可关）：关闭后不再向上游查询余额/计费接口。
// 配置未加载完成前视为开启（与后端默认值一致）。
const billingQueryEnabled = computed(() => appState.billingQuery?.enabled !== false);
// 余额面板只在「面板可见 且 计费查询开启」时渲染并拉取数据。
const showBalancePanel = computed(() => balanceVisible.value && billingQueryEnabled.value);

// supplierHost 从 baseURL 提取 host，用于连接分组标题。
function supplierHost(baseURL) {
  const url = String(baseURL || "").trim();
  if (!url) return "";
  try {
    const host = new URL(url).hostname.toLowerCase();
    return host.replace(/^www\./, "");
  } catch {
    return url;
  }
}

// balanceGroups 按当前分组模式聚合余额条目：
// 名称分组按 groupName 聚合，连接分组按规范化 baseURL 聚合。
const balanceGroups = computed(() => {
  const mode = balanceGroupMode.value;
  const map = new Map();
  for (const item of balances.value) {
    if (!item?.balance?.supported && !item?.balance?.message) continue;
    const baseURL = normalizeSupplierBaseURL(item.baseURL);
    const groupName = String(item.groupName || "").trim();
    const key = mode === SUPPLIER_GROUP_MODE_NAME ? `name::${groupName}` : `connection::${baseURL}`;
    if (!map.has(key)) {
      map.set(key, {
        key,
        mode,
        baseURL,
        groupName,
        host: supplierHost(item.baseURL),
        items: [],
      });
    }
    map.get(key).items.push(item);
  }
  return Array.from(map.values());
});

// balanceGroupTitle 分组标题：名称分组显示分组名，连接分组显示 host。
function balanceGroupTitle(group) {
  if (group.mode === SUPPLIER_GROUP_MODE_NAME) {
    return group.groupName || group.host || "默认分组";
  }
  return group.host || group.baseURL || "未设置 URL";
}

function balanceGroupMain(group) {
  return group.items.find((item) => item.balance.supported && item.balance.windows?.length)
    || group.items.find((item) => item.balance.supported)
    || group.items[0]
    || null;
}

// balanceGroupSubText 分组副文本：主条目余额摘要 + 组内模型数量。
function balanceGroupSubText(group) {
  const main = balanceGroupMain(group);
  const parts = [];
  if (main) {
    const text = balanceSubText(main);
    if (text) parts.push(text);
  }
  if (group.items.length > 1) parts.push(`${group.items.length} 个模型`);
  return parts.join(" · ") || "余额不可用";
}

// balanceGroupRemaining 分组剩余额度：取组内首个有余额的主条目。
function balanceGroupRemaining(group) {
  const main = balanceGroupMain(group);
  if (!main?.balance?.supported) return "—";
  const balance = main.balance;
  if (balance.unlimited) return "不限额度";
  if (Number.isFinite(Number(balance.remaining))) {
    return `${balance.currency} ${formatBalanceAmount(balance.remaining, balance.currency)}`;
  }
  return "—";
}

// 未配置价格的渠道返回 null，转换成数字前要与明确返回的零价分开。
function hasEstimate(value) {
  return value != null && String(value).trim() !== "" && Number.isFinite(Number(value));
}

const currencyTotals = computed(() => {
  const totals = new Map();
  for (const row of rows.value) {
    if (!hasEstimate(row?.estimatedCostUsd)) continue;
    const cost = Number(row?.estimatedCostUsd);
    const currency = String(row?.currency || "").trim();
    if (!currency) continue;
    totals.set(currency, (totals.get(currency) || 0) + cost);
  }
  return [...totals.entries()].map(([currency, total]) => ({ currency, total }));
});
const hasCost = computed(() => currencyTotals.value.length > 0);

function formatNumber(value) {
  return Number(value || 0).toLocaleString();
}
function formatCost(value) {
  if (!hasEstimate(value)) return "未计价";
  const cost = Number(value);
  if (cost === 0) return "0";
  // 避免极小花费被截断为 0，自适应精度
  const decimals = cost >= 1 ? 2 : cost >= 0.01 ? 4 : 6;
  return cost.toFixed(decimals);
}
function formatTotalCost(value) {
  const cost = Number(value);
  if (!Number.isFinite(cost)) return "—";
  // 零值不能走科学计数法，否则会显示为 0.00e+0。
  if (cost === 0) return "0.00";
  return Math.abs(cost) < 0.000001 ? cost.toExponential(2) : cost.toFixed(2);
}
function pricingSourceLabel(source) {
  const labels = { official: "官方价", catalog: "中转站探测价", configured: "手动配置", average: "均价估算" };
  return labels[String(source || "").trim()] || "";
}

// formatBalanceAmount 按币种格式化余额数值；% 币种不带小数。
function formatBalanceAmount(value, currency) {
  const amount = Number(value);
  if (!Number.isFinite(amount)) return "—";
  if (String(currency || "").trim() === "%") return String(Math.round(amount));
  return formatTotalCost(amount);
}

// balanceSubText 生成余额条目的辅助说明：套餐名 / 已用与总额。
function balanceSubText(item) {
  const balance = item?.balance || {};
  if (!balance.supported) return balance.message || "余额不可用";
  const parts = [];
  if (balance.planName) parts.push(balance.planName);
  if (balance.unlimited) {
    parts.push("不限额度");
    return parts.join(" · ");
  }
  if (Number.isFinite(Number(balance.used))) {
    parts.push(`已用 ${balance.currency} ${formatBalanceAmount(balance.used, balance.currency)}`);
    if (Number.isFinite(Number(balance.total))) {
      parts.push(`总 ${balance.currency} ${formatBalanceAmount(balance.total, balance.currency)}`);
    }
  } else if (Number.isFinite(Number(balance.total))) {
    parts.push(`总额 ${balance.currency} ${formatBalanceAmount(balance.total, balance.currency)}`);
  }
  return parts.join(" · ");
}

async function loadBalances() {
  balancesLoading.value = true;
  balancesError.value = "";
  try {
    balances.value = (await queryAllProviderBalances()) || [];
  } catch (cause) {
    balancesError.value = String(cause?.message || cause || "读取站点余额失败");
  } finally {
    balancesLoading.value = false;
  }
}

// 每分钟刷新一次，与首页其余统计节奏一致。
// 站点消耗是本地聚合，始终轮询；余额查询会打上游接口，仅面板可见且全局开关开启时轮询。
const REFRESH_INTERVAL_MS = 60_000;
usePolling(
  () => {
    const tasks = [load()];
    if (showBalancePanel.value) tasks.push(loadBalances());
    return Promise.allSettled(tasks);
  },
  { intervalMs: REFRESH_INTERVAL_MS },
);

// 面板展开或开关开启时立即查一次余额；关闭时清空旧数据，避免展示过期余额。
watch(showBalancePanel, (active) => {
  if (active) {
    loadBalances();
  } else {
    balances.value = [];
    balancesError.value = "";
  }
});

defineExpose({ refresh: load, refreshBalances: loadBalances });

let stopAccountSync = () => {};
onMounted(() => {
  stopAccountSync = onAccountSync(() => {
    void loadBalances();
  });
});
onBeforeUnmount(() => {
  stopAccountSync();
});
</script>

<template>
  <section class="border border-[var(--border-1)] bg-[var(--bg-card)]">
    <div class="flex h-[280px] min-h-0 min-w-0 flex-col max-h-[calc(100vh-260px)]">
      <div class="flex items-center justify-between gap-3 border-b border-[var(--border-1)] px-[14px] py-[10px]">
        <div class="min-w-0">
          <h2 class="font-[family-name:var(--font-num)] text-[12px] uppercase tracking-[0.16em] text-[var(--text-secondary)]">
            <span class="text-[var(--text-faint)]">SEC.03</span> 站点消耗
          </h2>
          <div class="mt-1 text-[12px] text-[var(--text-faint)]">
            按站点汇总用量与预估花费，清除后重新累计
          </div>
        </div>
        <div class="flex shrink-0 items-center gap-3">
          <button
            v-if="billingQueryEnabled"
            type="button"
            class="flex items-center gap-1.5 border px-2 py-1 font-[family-name:var(--font-num)] text-[12px] tracking-[0.06em] transition-colors"
            :class="balanceVisible
              ? 'border-[#10AD5D]/40 bg-[var(--active-bg)] text-[#6ee7a5]'
              : 'border-[var(--border-1)] text-[var(--text-secondary)] hover:border-[var(--border-2)] hover:text-[var(--text-primary)]'"
            :title="balanceVisible ? '已显示站点余额，点击隐藏' : '已隐藏站点余额，点击显示'"
            @click="toggleBalanceVisible"
          >
            <span class="icon-[mdi--wallet-outline] text-[13px]" />
            {{ balanceVisible ? "余额：开" : "余额：关" }}
          </button>
          <div class="text-right">
            <div class="font-[family-name:var(--font-num)] text-[12px] uppercase tracking-[0.1em] text-[var(--text-faint)]">合计花费</div>
            <div class="text-[14px] font-semibold text-[#6ee7a5] tabular-nums" style="font-family: var(--font-num)">
              <template v-if="hasCost">
                <span v-for="item in currencyTotals" :key="item.currency" class="ml-2 first:ml-0">
                  {{ item.currency }} {{ formatTotalCost(item.total) }}
                </span>
              </template>
              <span v-else>—</span>
            </div>
          </div>
        </div>
      </div>

      <div
        v-if="error"
        class="border-b border-[var(--border-1)] bg-[#2a1313] px-[14px] py-[10px] text-[12px] text-[#f0b0a8]"
      >
        {{ error }}
      </div>

      <div
        class="grid min-h-0 flex-1 overflow-hidden"
        :class="showBalancePanel ? 'grid-cols-1 grid-rows-2 md:grid-cols-2 md:grid-rows-1' : 'grid-cols-1 grid-rows-1'"
      >
        <section v-if="showBalancePanel" class="flex min-h-0 min-w-0 flex-col overflow-hidden border-b border-[var(--border-1)] md:border-b-0 md:border-r p-[10px]">
          <div class="mb-2 flex shrink-0 items-center justify-between gap-2">
            <div class="flex items-center gap-2">
              <div class="font-[family-name:var(--font-num)] text-[12px] uppercase tracking-[0.1em] text-[var(--text-faint)]">站点余额</div>
              <button
                type="button"
                class="border border-[var(--border-1)] px-1.5 py-0.5 font-[family-name:var(--font-num)] text-[12px] text-[var(--text-secondary)] transition-colors hover:border-[var(--border-2)] hover:text-[var(--text-primary)]"
                :title="balanceGroupMode === SUPPLIER_GROUP_MODE_CONNECTION ? '当前按连接分组，点击切换为名称分组' : '当前按名称分组，点击切换为连接分组'"
                @click="toggleBalanceGroupMode"
              >
                <span class="icon-[mdi--link-variant] text-[12px] align-[-2px]" v-if="balanceGroupMode === SUPPLIER_GROUP_MODE_CONNECTION" />
                <span class="icon-[mdi--tag-outline] text-[12px] align-[-2px]" v-else />
                {{ balanceGroupMode === SUPPLIER_GROUP_MODE_CONNECTION ? "连接" : "名称" }}
              </button>
            </div>
            <div v-if="balanceGroups.length" class="font-[family-name:var(--font-num)] text-[12px] text-[var(--text-faint)]">{{ balanceGroups.length }} 个站点</div>
          </div>
          <div class="min-h-0 flex-1 overflow-y-auto overscroll-contain pr-1">
        <div v-if="balancesLoading && !balanceGroups.length" class="py-4 text-center text-[12px] text-[var(--text-faint)]">
          正在读取站点余额…
        </div>
        <div v-else-if="balancesError && !balanceGroups.length" class="text-[12px] text-[#f0b0a8]">
          {{ balancesError }}
        </div>
        <div v-else-if="balanceGroups.length" class="grid grid-cols-1 gap-px sm:grid-cols-2 bg-[var(--border-1)]">
          <div
            v-for="group in balanceGroups"
            :key="group.key"
            class="min-h-[50px] min-w-0 bg-[var(--bg-card)] px-[10px] py-[8px] transition-colors hover:bg-[var(--bg-hover)]"
          >
            <div class="flex min-w-0 items-center gap-2">
              <span class="size-2 shrink-0 rounded-full" :class="group.items.some((item) => item.balance.supported) ? 'bg-[#6ee7a5]' : 'bg-[#f0b0a8]'" />
              <div class="min-w-0 flex-1">
                <div class="truncate text-[13px] text-[var(--text-primary)]" :title="balanceGroupTitle(group)">
                  {{ balanceGroupTitle(group) }}
                </div>
                <div class="mt-0.5 truncate text-[12px] text-[var(--text-faint)]" :title="balanceGroupSubText(group)">
                  {{ balanceGroupSubText(group) }}
                </div>
              </div>
              <div class="shrink-0 text-right tabular-nums" style="font-family: var(--font-num)">
                <template v-if="group.items.some((item) => item.balance.supported)">
                  <div class="text-[14px] font-semibold text-[#6ee7a5]">
                    {{ balanceGroupRemaining(group) }}
                  </div>
                  <div class="mt-0.5 text-[12px] text-[var(--text-faint)]">剩余</div>
                </template>
                <div v-else class="text-[12px] text-[#f0b0a8]">不可用</div>
              </div>
            </div>
            <ProviderUsageWindows
              v-if="balanceGroupMain(group)?.balance?.windows?.length"
              :windows="balanceGroupMain(group).balance.windows"
              :max-items="2"
            />
          </div>
        </div>
          </div>
        </section>

        <section class="flex min-h-0 min-w-0 flex-col overflow-hidden p-[10px]">
          <div class="mb-2 flex shrink-0 items-center gap-2">
            <div class="font-[family-name:var(--font-num)] text-[12px] uppercase tracking-[0.1em] text-[var(--text-faint)]">站点消耗</div>
            <div v-if="rows.length" class="mr-auto font-[family-name:var(--font-num)] text-[12px] text-[var(--text-faint)]">{{ stationCount }} 个站点</div>
            <StationSpendClearButton all-stations :disabled="!canClear" @clear="clear" />
          </div>
          <div class="min-h-0 flex-1 overflow-y-auto overscroll-contain pr-1">
        <div v-if="loading && !rows.length" class="py-4 text-center text-[12px] text-[var(--text-faint)]">
          正在读取站点消耗…
        </div>
        <div v-else-if="!rows.length" class="py-4 text-center text-[12px] text-[var(--text-faint)]">
          暂无站点消耗数据
        </div>
        <div v-else class="grid grid-cols-1 gap-px bg-[var(--border-1)]" :class="{ 'sm:grid-cols-2': !showBalancePanel }">
          <div
            v-for="(row, index) in rows"
            :key="`${row.station || ''}-${row.provider || ''}-${index}`"
            class="flex min-h-[50px] min-w-0 items-center gap-2 bg-[var(--bg-card)] px-[10px] py-[8px] transition-colors last:odd:col-span-full hover:bg-[var(--bg-hover)]"
          >
            <span class="size-2 shrink-0 rounded-full bg-[var(--text-faint)]" />
            <div class="min-w-0 flex-1">
              <div class="truncate text-[13px] text-[var(--text-primary)]" :title="row.station || '未知站点'">
                {{ row.station || "未知站点" }}
              </div>
              <div class="mt-0.5 truncate font-[family-name:var(--font-num)] text-[12px] text-[var(--text-faint)]" :title="`${row.provider || '—'} · ${formatNumber(row.providerCalls)} 次 · ${formatNumber(row.totalTokens)} tokens`">
                {{ row.provider || "—" }} · {{ formatNumber(row.providerCalls) }} 次 · {{ formatNumber(row.totalTokens) }} tokens
              </div>
            </div>
            <div class="shrink-0 text-right tabular-nums" style="font-family: var(--font-num)">
              <div :class="hasEstimate(row.estimatedCostUsd) ? 'text-[14px] font-semibold text-[#6ee7a5]' : 'text-[12px] text-[var(--text-faint)]'">
                {{ row.currency && hasEstimate(row.estimatedCostUsd) ? `${row.currency} ${formatCost(row.estimatedCostUsd)}` : formatCost(row.estimatedCostUsd) }}
              </div>
              <div v-if="row.pricingSource" class="mt-0.5 text-[12px] text-[var(--text-faint)]">
                {{ pricingSourceLabel(row.pricingSource) }}
              </div>
            </div>
            <StationSpendClearButton :station="row.station" :disabled="!canClear" @clear="clear" />
          </div>
        </div>
          </div>
        </section>
      </div>
    </div>
  </section>
</template>
