<script setup>
import Button from "@/components/ui/Button.vue";
import Card from "@/components/ui/Card.vue";
import { useRouter } from "vue-router";
import { appState, reloadUserConfig } from "@/state/appState";
import { providerLabel } from "@/utils/providerMeta";
import {
  SUPPLIER_GROUP_MODE_NAME,
  groupModelAdaptersAsSuppliers,
  loadSupplierGroupMode,
} from "@/utils/supplierGrouping";
import { computed, onMounted, ref } from "vue";

const router = useRouter();

// setup 时读一次（localStorage 非响应式源，放 computed 内会导致缓存失效时机错误）
const groupMode = ref(loadSupplierGroupMode());

// 与模型配置页一致的分组偏好（名称 / 连接）
const groups = computed(() => {
  const mode = groupMode.value;
  return groupModelAdaptersAsSuppliers(appState.modelAdapters, mode).map((supplier) => {
    let host = supplier.baseURL || "未设置 URL";
    try { host = new URL(host).host || host; } catch { host = String(host).replace(/^https?:\/\//, ""); }
    if (mode === SUPPLIER_GROUP_MODE_NAME) {
      const hosts = [
        ...new Set(
          (supplier.models || []).map((a) => {
            try { return new URL(String(a.baseURL || "").trim()).host; } catch { return String(a.baseURL || "").trim(); }
          }).filter(Boolean),
        ),
      ];
      host = hosts.length <= 1 ? (hosts[0] || host) : `${hosts.length} 个连接`;
    }
    return {
      key: supplier.key,
      name: mode === SUPPLIER_GROUP_MODE_NAME ? (supplier.groupName || "默认分组") : (supplier.groupName || host),
      host,
      adapters: (supplier.models || []).map((adapter) => ({
        adapter,
        index: appState.modelAdapters.indexOf(adapter),
      })),
    };
  });
});

function types(group) {
  return [...new Set(group.adapters.map(({ adapter }) => providerLabel(adapter.type)))].join(" / ");
}

async function openGroup(group) {
  await router.push({ path: "/model-config", query: { group: group.key } });
}

async function edit(index) {
  await router.push({ path: "/model-editor", query: { index: String(index) } });
}

onMounted(() => { void reloadUserConfig({ modelAdaptersOnly: true }); });
</script>

<template>
  <div class="flex h-full min-h-0 flex-col gap-4 overflow-hidden p-4 pt-0 text-[var(--text-primary)]">
    <div class="flex shrink-0 items-center justify-between gap-4">
      <div>
        <h1 class="text-lg font-semibold text-white">模型分组</h1>
        <p class="text-sm text-[var(--text-secondary)]">按用户命名或服务 URL 汇总现有模型配置，不改变原有渠道。</p>
      </div>
      <div class="center-row gap-2">
        <Button variant="default" @click="router.push('/model-config')">模型配置</Button>
        <Button variant="primary" @click="router.push('/')">返回首页</Button>
      </div>
    </div>
    <div class="min-h-0 flex-1 overflow-y-auto pr-1">
      <div v-if="groups.length === 0" class="flex min-h-[220px] items-center justify-center border border-dashed border-[var(--border-2)] bg-[var(--bg-card)] text-sm text-[var(--text-secondary)]">暂无模型配置</div>
      <div v-else class="grid gap-3 [grid-template-columns:repeat(auto-fill,minmax(280px,1fr))]">
        <Card v-for="group in groups" :key="group.key" class="cursor-pointer" @click="openGroup(group)">
          <div class="flex flex-col gap-3">
            <div class="flex items-start justify-between gap-3">
              <div class="min-w-0"><h2 class="truncate text-base font-medium text-white">{{ group.name }}</h2><p class="truncate text-xs text-[var(--text-faint)]">{{ group.host }}</p></div>
              <span class="shrink-0 border border-[var(--border-1)] px-2 py-1 text-xs text-[var(--text-secondary)]">{{ group.adapters.length }} 个模型</span>
            </div>
            <div class="grid grid-cols-2 gap-2 text-xs text-[var(--text-secondary)]"><div class="bg-[var(--bg-card)] p-2"><div class="text-[var(--text-faint)]">渠道</div><div class="mt-1 text-[var(--text-primary)]">{{ types(group) }}</div></div><div class="bg-[var(--bg-card)] p-2"><div class="text-[var(--text-faint)]">轮询</div><div class="mt-1 text-[var(--text-primary)]">{{ group.adapters.length > 1 ? '多渠道可轮询' : '单渠道' }}</div></div></div>
            <div class="flex flex-col gap-1 border-t border-[var(--border-1)] pt-2">
              <div v-for="item in group.adapters" :key="item.adapter.id || item.index" class="center-row justify-between gap-2 text-sm"><span class="min-w-0 truncate text-[var(--text-primary)]">{{ item.adapter.displayName || item.adapter.modelID }}</span><Button variant="text" @click.stop="edit(item.index)">编辑</Button></div>
            </div>
          </div>
        </Card>
      </div>
    </div>
  </div>
</template>