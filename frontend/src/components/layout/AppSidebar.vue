<script setup>
import { computed } from "vue";
import { useRoute, useRouter } from "vue-router";
import Logo from "@/assets/logo.png";

const props = defineProps({
  collapsed: { type: Boolean, default: false },
});
const emit = defineEmits(["toggle"]);

const route = useRoute();
const router = useRouter();

const navItems = [
  { path: "/", label: "首页", icon: "icon-[mdi--view-grid-outline]" },
  { path: "/model-config", label: "模型", icon: "icon-[mdi--layers-triple-outline]" },
  { path: "/control-center", label: "控制中心", icon: "icon-[mdi--tune-variant]" },
  { path: "/metrics-detail", label: "会话分析", icon: "icon-[mdi--chart-box-outline]" },
  { path: "/request-metrics", label: "请求日志", icon: "icon-[mdi--text-box-search-outline]" },
  { path: "/diagnostics", label: "诊断", icon: "icon-[mdi--pulse]" },
  { path: "/settings", label: "设置", icon: "icon-[mdi--cog-outline]" },
];

// 子路由归属到侧边栏主项，保证深层页面时高亮不丢失
const activePath = computed(() => {
  const path = route.path;
  const owned = (item) => {
    if (path === item.path) return true;
    switch (item.path) {
      case "/model-config":
        return ["/model-editor", "/model-catalog", "/model-groups", "/supplier"].includes(path);
      case "/metrics-detail":
        return false;
      default:
        return false;
    }
  };
  return navItems.find((item) => owned(item))?.path ?? "";
});

function selectItem(item) {
  if (route.path === item.path) return;
  void router.push(item.path);
}
</script>

<template>
  <aside
    class="flex h-full shrink-0 flex-col border-r border-[var(--border-1)] bg-[var(--bg-sidebar)]"
    :class="collapsed ? 'w-[52px]' : 'w-[204px]'"
    style="--wails-draggable: no-drag"
  >
    <div
      class="flex h-[48px] shrink-0 items-center border-b border-[var(--border-1)]"
      :class="collapsed ? 'justify-center' : 'gap-2.5 px-[16px]'"
    >
      <img :src="Logo" class="h-[18px] w-[18px] shrink-0 opacity-95" />
      <span
        v-if="!collapsed"
        class="truncate text-[14px] font-semibold tracking-[0.02em] leading-none text-[var(--text-primary)]"
      >Cursor助手</span>
    </div>

    <div
      v-if="!collapsed"
      class="shrink-0 border-b border-[var(--border-1)] px-[16px] pb-[10px] pt-[12px] font-[family-name:var(--font-num)] text-[12px] uppercase tracking-[0.14em] text-[var(--text-faint)]"
    >MODULES</div>

    <nav class="flex min-h-0 flex-1 flex-col overflow-y-auto overflow-x-hidden">
      <button
        v-for="(item, i) in navItems"
        :key="item.path"
        type="button"
        class="relative flex h-[48px] shrink-0 items-center border-b border-[var(--border-1)] text-[14px] transition-colors duration-150"
        :class="[
          collapsed ? 'justify-center' : 'gap-[12px] px-[16px]',
          activePath === item.path
            ? 'bg-[var(--bg-card)] text-[var(--active-text)]'
            : 'text-[var(--text-secondary)] hover:bg-[var(--bg-card)] hover:text-[var(--text-primary)]',
        ]"
        :title="collapsed ? item.label : undefined"
        :aria-label="item.label"
        :data-tour-nav="item.path"
        @click="selectItem(item)"
      >
        <span
          v-if="activePath === item.path"
          class="absolute left-0 top-0 h-full w-[3px] bg-[var(--brand)]"
          aria-hidden="true"
        />
        <span :class="item.icon" class="shrink-0 text-[18px]" aria-hidden="true"></span>
        <template v-if="!collapsed">
          <span class="truncate leading-none">{{ item.label }}</span>
          <span
            class="ml-auto font-[family-name:var(--font-num)] text-[12px]"
            :class="activePath === item.path ? 'text-[var(--active-text)]' : 'text-[var(--text-faint)]'"
          >{{ String(i + 1).padStart(2, "0") }}</span>
        </template>
      </button>
    </nav>

    <div class="shrink-0 border-t border-[var(--border-1)]">
      <div
        v-if="!collapsed"
        class="grid gap-[4px] px-[16px] py-[12px] font-[family-name:var(--font-num)] text-[12px] leading-none text-[var(--text-faint)]"
      >
        <span>GRID <b class="font-normal text-[var(--text-secondary)]">8PX / HAIRLINE</b></span>
      </div>
      <button
        type="button"
        class="flex h-[40px] w-full items-center justify-center text-[var(--text-faint)] transition-colors duration-150 hover:bg-[var(--bg-hover)] hover:text-[var(--text-primary)]"
        :aria-label="collapsed ? '展开侧边栏' : '收起侧边栏'"
        :title="collapsed ? '展开侧边栏' : '收起侧边栏'"
        @click="emit('toggle')"
      >
        <span
          class="text-[17px]"
          :class="collapsed ? 'icon-[mdi--chevron-double-right]' : 'icon-[mdi--chevron-double-left]'"
          aria-hidden="true"
        ></span>
      </button>
    </div>
  </aside>
</template>
