<script setup>
import ProviderDiagnosticsPanel from "@/components/diagnostics/ProviderDiagnosticsPanel.vue";
import Button from "@/components/ui/Button.vue";
import { applyDiagnosticFixes, diagnoseModelAdapters } from "@/services/clientApi";
import { exportSessionDebugBundle, listSessionDebugFiles, readSessionDebugTail } from "@/services/runtimeControlApi";
import { toUserError } from "@/state/appState";
import { computed, ref, watch } from "vue";
import { useRoute, useRouter } from "vue-router";

// 页内模块用顶部横排 tab 切换（与控制中心一致）：三大诊断模块各自独立成屏，
// 避免一页纵向堆叠过多内容。
const TABS = [
  { id: "runtime", label: "运行状态", description: "只读查看实际渠道、协议和冷却状态。", icon: "icon-[mdi--heart-pulse]" },
  { id: "evidence", label: "会话证据", description: "按会话定位调试日志，查看尾部内容并导出证据包。", icon: "icon-[mdi--text-box-search-outline]" },
  { id: "protocol", label: "协议诊断", description: "检查已导入模型的协议配置与能力目录覆盖情况。", icon: "icon-[mdi--clipboard-check-outline]" },
];
const TAB_IDS = TABS.map((item) => item.id);

const route = useRoute();
const router = useRouter();

// 深链带 session 时默认落在会话证据；否则默认运行状态。
const activeTab = computed(() => {
  const tab = String(route.query.tab || "");
  if (TAB_IDS.includes(tab)) return tab;
  if (String(route.query.session || "").trim()) return "evidence";
  return "runtime";
});
const activeMeta = computed(() => TABS.find((item) => item.id === activeTab.value) || TABS[0]);

function selectTab(tab) {
  // 保留 session 等既有查询参数，只替换 tab。
  void router.replace({ path: "/diagnostics", query: { ...route.query, tab } });
}

const result = ref({ total: 0, issues: [] });
const loading = ref(false);
const fixing = ref(false);
const error = ref("");
// 是否存在可自动修正（provider_mismatch）的问题：catalog_uncovered 只能提示不能修正
const hasFixableIssues = computed(() =>
  result.value.issues.some((issue) => issue.category === "provider_mismatch"),
);

async function scan() {
  loading.value = true;
  error.value = "";
  try { result.value = await diagnoseModelAdapters(); } catch (err) { error.value = toUserError(err); }
  finally { loading.value = false; }
}
async function fixAll() {
  if (!result.value.issues.length) return;
  // 只修正可自动修正的类别（provider_mismatch）；catalog_uncovered 无法自动修正。
  const fixable = result.value.issues.filter((issue) => issue.category === "provider_mismatch");
  if (!fixable.length) return;
  fixing.value = true;
  error.value = "";
  try { result.value = await applyDiagnosticFixes(fixable.map((issue) => issue.channelId)); }
  catch (err) { error.value = toUserError(err); }
  finally { fixing.value = false; }
}

// --- 会话证据 ---
const sessionID = ref("");
const requestFilter = ref("");
const files = ref([]);
const filesLoading = ref(false);
const filesError = ref("");
const selectedFile = ref("");
const tail = ref("");
const tailLoading = ref(false);
const tailError = ref("");
const exporting = ref(false);
const exportResult = ref("");
const exportError = ref("");

function syncSessionFromRoute() {
  const query = String(route.query.session || "").trim();
  if (query) sessionID.value = query;
}

function resetEvidenceState() {
  files.value = [];
  selectedFile.value = "";
  tail.value = "";
  tailError.value = "";
  exportResult.value = "";
  exportError.value = "";
}

async function loadFiles() {
  if (!sessionID.value.trim()) return;
  filesLoading.value = true;
  filesError.value = "";
  files.value = [];
  selectedFile.value = "";
  tail.value = "";
  tailError.value = "";
  try {
    files.value = await listSessionDebugFiles(sessionID.value.trim());
  } catch (err) {
    filesError.value = toUserError(err);
  } finally {
    filesLoading.value = false;
  }
}

async function loadTail(name) {
  if (!name) return;
  selectedFile.value = name;
  tailLoading.value = true;
  tailError.value = "";
  tail.value = "";
  try {
    tail.value = await readSessionDebugTail(sessionID.value.trim(), name, 0);
  } catch (err) {
    tailError.value = toUserError(err);
  } finally {
    tailLoading.value = false;
  }
}

async function exportBundle() {
  if (!sessionID.value.trim()) return;
  exporting.value = true;
  exportError.value = "";
  exportResult.value = "";
  try {
    const path = await exportSessionDebugBundle(sessionID.value.trim());
    exportResult.value = path;
  } catch (err) {
    exportError.value = toUserError(err);
  } finally {
    exporting.value = false;
  }
}

// 文件是否命中 requestID 过滤：检查尾部内容里是否包含过滤值。
// 后端只暴露尾部内容，这里复用已加载的 tail 做粗筛；未加载尾部时默认展示。
function fileMatchesRequestFilter(name) {
  const filter = requestFilter.value.trim();
  if (!filter) return true;
  if (selectedFile.value === name && tail.value) {
    return tail.value.includes(filter);
  }
  return true;
}

function formatBytes(bytes) {
  const value = Number(bytes || 0);
  if (value <= 0) return "0 B";
  if (value < 1024) return `${value} B`;
  if (value < 1024 * 1024) return `${(value / 1024).toFixed(1)} KB`;
  if (value < 1024 * 1024 * 1024) return `${(value / 1024 / 1024).toFixed(1)} MB`;
  return `${(value / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

function formatModTime(unixMs) {
  const value = Number(unixMs || 0);
  if (value <= 0) return "";
  const date = new Date(value);
  const pad = (n) => String(n).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

watch(sessionID, () => {
  resetEvidenceState();
});

// 深链带 session 进入时自动切到会话证据 tab（用户显式选过的 tab 优先级更高，
// 因此只在 URL 没有 tab 参数时自动切换）。
watch(() => route.query.session, (val) => {
  const query = String(val || "").trim();
  if (!query) return;
  if (query !== sessionID.value) sessionID.value = query;
  if (!String(route.query.tab || "").trim()) {
    selectTab("evidence");
  } else if (activeTab.value === "evidence") {
    // 已经停在证据 tab：切 tab 不会触发下面的加载，这里直接刷新列表。
    void loadFiles();
  }
});

// tab 首次激活时才拉取对应数据：协议诊断扫描一次（之后用「重新扫描」手动刷新），
// 会话证据在带 session 深链时自动列出一次文件（手动改会话仍走按钮/回车）。
const protocolLoaded = ref(false);
const evidenceListed = ref(false);
function ensureTabLoaded() {
  if (activeTab.value === "protocol" && !protocolLoaded.value) {
    protocolLoaded.value = true;
    void scan();
  }
  if (activeTab.value === "evidence" && !evidenceListed.value && sessionID.value.trim()) {
    evidenceListed.value = true;
    void loadFiles();
  }
}
watch(activeTab, ensureTabLoaded);

syncSessionFromRoute();
ensureTabLoaded();
</script>

<template>
  <div class="flex h-full min-h-0 flex-col text-[var(--text-primary)]">
    <!-- 顶部横排 tab：避免与全局侧边栏形成双层侧边栏 -->
    <nav
      class="flex shrink-0 flex-wrap items-center gap-1 border-b border-[var(--border-1)] px-4 py-2"
      role="tablist"
      aria-label="诊断模块"
    >
      <button
        v-for="tab in TABS"
        :key="tab.id"
        type="button"
        role="tab"
        class="flex h-[30px] shrink-0 items-center gap-[8px] px-3 text-[13px] transition-colors"
        :class="activeTab === tab.id
          ? 'bg-[var(--active-bg)] text-[var(--active-text)]'
          : 'text-[var(--text-secondary)] hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]'"
        :aria-selected="activeTab === tab.id ? 'true' : 'false'"
        @click="selectTab(tab.id)"
      >
        <span
          :class="tab.icon"
          class="shrink-0 text-[16px]"
          aria-hidden="true"
        />
        <span class="whitespace-nowrap leading-none">{{ tab.label }}</span>
      </button>
    </nav>

    <!-- 内容区：限宽居中，避免超宽屏拉伸 -->
    <main class="min-h-0 flex-1 overflow-y-auto">
      <div class="mx-auto flex w-full max-w-[1400px] flex-col gap-4 p-4">
        <div class="shrink-0 border-b border-[var(--border-1)] pb-3">
          <div class="center-row gap-2">
            <span
              :class="activeMeta.icon"
              class="text-[18px] text-[#6ee7a5]"
              aria-hidden="true"
            />
            <div>
              <h2 class="text-base font-medium text-[var(--text-primary)]">
                {{ activeMeta.label }}
              </h2>
              <p class="text-xs text-[var(--text-secondary)]">
                {{ activeMeta.description }}
              </p>
            </div>
          </div>
        </div>

        <ProviderDiagnosticsPanel v-if="activeTab === 'runtime'" />

        <!-- 会话证据 -->
        <section
          v-if="activeTab === 'evidence'"
          class=" border border-[var(--border-1)] bg-[var(--bg-card)] p-5"
        >
          <div class="mb-4 flex flex-wrap items-center justify-between gap-3">
            <p class="text-xs text-[var(--text-secondary)]">按会话定位调试日志，查看尾部内容并导出证据包。</p>
            <div class="flex items-center gap-2">
              <Button variant="default" :disabled="filesLoading" @click="loadFiles">
                {{ filesLoading ? "加载中..." : "列出调试日志" }}
              </Button>
              <Button variant="primary" :disabled="exporting || !sessionID.trim()" @click="exportBundle">
                {{ exporting ? "导出中..." : "导出证据包" }}
              </Button>
            </div>
          </div>

          <div class="mb-3 flex flex-wrap items-center gap-2">
            <input
              v-model="sessionID"
              type="text"
              placeholder="会话 ID（UUID）"
              class="min-w-0 flex-1 border border-[var(--border-1)] bg-[var(--bg-app)] px-3 py-1.5 text-sm text-[var(--text-primary)] outline-none focus:border-[#10AD5D]/60"
              @keydown.enter="loadFiles"
            />
            <input
              v-model="requestFilter"
              type="text"
              placeholder="按 requestID 过滤"
              class="min-w-0 w-40 border border-[var(--border-1)] bg-[var(--bg-app)] px-3 py-1.5 text-sm text-[var(--text-primary)] outline-none focus:border-[#10AD5D]/60"
            />
          </div>

          <div v-if="filesError" class="mb-3 flex flex-wrap items-center justify-between gap-2 border border-[#4b1d1d] bg-[#2a1313] px-3 py-2 text-sm text-[#fca5a5]">
            <span class="min-w-0">{{ filesError }}</span>
            <Button variant="default" :disabled="filesLoading" @click="loadFiles">
              {{ filesLoading ? "重试中..." : "重试" }}
            </Button>
          </div>

          <div v-if="exportError" class="mb-3 flex flex-wrap items-center justify-between gap-2 border border-[#4b1d1d] bg-[#2a1313] px-3 py-2 text-sm text-[#fca5a5]">
            <span class="min-w-0">{{ exportError }}</span>
            <Button variant="default" :disabled="exporting" @click="exportBundle">
              {{ exporting ? "重试中..." : "重试" }}
            </Button>
          </div>

          <div v-if="exportResult" class="mb-3 border border-emerald-900 bg-emerald-950/30 px-3 py-2 text-sm text-emerald-300">
            证据包已导出：{{ exportResult }}
          </div>

          <div v-if="filesLoading" class="py-4 text-center text-sm text-[var(--text-secondary)]">加载调试日志...</div>
          <div v-else-if="!filesError && files.length === 0 && sessionID.trim()" class=" border border-[var(--border-1)] bg-[var(--bg-card)] px-4 py-6 text-center text-sm text-[var(--text-secondary)]">
            该会话没有调试日志
          </div>
          <div v-else-if="files.length > 0" class="space-y-2">
            <div
              v-for="file in files.filter((f) => fileMatchesRequestFilter(f.name))"
              :key="file.name"
              class=" border bg-[var(--bg-card)] px-3 py-2"
              :class="selectedFile === file.name ? 'border-[#10AD5D]/50' : 'border-[var(--border-1)]'"
            >
              <div class="flex items-center justify-between gap-3">
                <button type="button" class="min-w-0 flex-1 text-left text-sm text-[var(--text-primary)] hover:underline" @click="loadTail(file.name)">
                  {{ file.name }}
                </button>
                <span class="shrink-0 text-[11px] tabular-nums text-[var(--text-secondary)]">{{ formatBytes(file.sizeBytes) }} · {{ formatModTime(file.modTimeUnixMs) }}</span>
              </div>
              <div v-if="selectedFile === file.name" class="mt-2">
                <div v-if="tailLoading" class="text-xs text-[var(--text-secondary)]">读取尾部...</div>
                <div v-else-if="tailError" class="flex flex-wrap items-center justify-between gap-2 border border-[#4b1d1d] bg-[#2a1313] px-2 py-1.5 text-xs text-[#fca5a5]">
                  <span class="min-w-0">{{ tailError }}</span>
                  <Button variant="default" :disabled="tailLoading" @click="loadTail(file.name)">
                    {{ tailLoading ? "重试中..." : "重试" }}
                  </Button>
                </div>
                <pre v-else class="max-h-72 overflow-auto bg-[var(--bg-app)] p-2 text-[11px] leading-relaxed text-[var(--text-secondary)]">{{ tail || "(空)" }}</pre>
              </div>
            </div>
          </div>
        </section>

        <!-- 模型协议诊断 -->
        <section v-if="activeTab === 'protocol'">
          <div class="mb-4 flex items-center justify-between gap-4">
            <p class="text-xs text-[var(--text-secondary)]">检查已导入模型的协议配置与能力目录覆盖情况。</p>
            <div class="flex gap-2">
              <Button variant="default" :disabled="loading" @click="scan">重新扫描</Button>
              <Button variant="primary" :disabled="fixing || !hasFixableIssues" @click="fixAll">一键修正协议</Button>
            </div>
          </div>
          <div v-if="error" class="mb-4 flex flex-wrap items-center justify-between gap-2 border border-[#4b1d1d] bg-[#2a1313] px-3 py-2 text-sm text-[#fca5a5]">
            <span class="min-w-0">{{ error }}</span>
            <Button variant="default" :disabled="loading" @click="scan">
              {{ loading ? "重试中..." : "重试" }}
            </Button>
          </div>
          <div class="mb-4 text-sm text-[var(--text-secondary)]">已检查 {{ result.total }} 个模型，发现 {{ result.issues.length }} 个问题。</div>
          <div v-if="!result.issues.length && !loading" class="border border-emerald-900 bg-emerald-950/30 p-5 text-emerald-300">未发现问题。</div>
          <div v-else class="space-y-3">
            <article v-for="issue in result.issues" :key="issue.channelId + issue.modelID + issue.category" class="border p-4" :class="issue.category === 'catalog_uncovered' ? 'border-amber-900/50 bg-amber-950/20' : 'border-zinc-800 bg-zinc-900/60'">
              <div class="flex items-start justify-between gap-4">
                <div><h3 class="font-medium">{{ issue.displayName || issue.modelID }}</h3><p class="mt-1 text-xs text-[var(--text-faint)]">{{ issue.modelID }} · {{ issue.groupName || "未分组" }}</p></div>
                <span v-if="issue.category === 'catalog_uncovered'" class="shrink-0 text-xs text-amber-300">目录未覆盖</span>
                <span v-else class="shrink-0 text-xs text-amber-300">{{ issue.currentValue }} -> {{ issue.suggestedValue }}</span>
              </div>
              <p class="mt-3 text-sm text-[var(--text-secondary)]">{{ issue.message }}</p>
            </article>
          </div>
        </section>
      </div>
    </main>
  </div>
</template>
