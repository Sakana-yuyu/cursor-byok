<script setup>
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from "vue";

const props = defineProps({ menu: { type: Object, required: true } });
const emit = defineEmits(["select"]);
const active = computed(() => props.menu.models[props.menu.current]);
const automatic = computed(() => props.menu.current === -1);
const hasLevels = computed(() => Boolean(active.value?.levels.length));
const root = ref(null);
const modelButton = ref(null);
const levelButton = ref(null);
const search = ref(null);
const sub = ref(null);
const page = ref("");
const query = ref("");

const description = computed(() => {
  if (automatic.value) {
    return props.menu.chat ? "在此对话中使用助手的默认模型。" : "将首个可用的本地模型用于新对话。";
  }
  return props.menu.chat ? "仅为当前对话选择本地模型和推理强度。" : "设置新对话使用的本地模型和推理强度。";
});

const results = computed(() => {
  const term = query.value.trim().toLowerCase();
  return props.menu.models.map((model, index) => ({ ...model, index })).filter((model) =>
    [model.name, model.detail, model.effort].some((text) => text?.toLowerCase().includes(term)),
  );
});

function choose(kind, index = -1, level = -1) {
  emit("select", { kind, index, level });
}

let hoverTimer;

function cancelHover() {
  clearTimeout(hoverTimer);
}

function hover(which) {
  if (window.matchMedia("(max-width: 487px)").matches) return;
  clearTimeout(hoverTimer);
  if (!page.value) open(which);
  else if (page.value !== which) hoverTimer = setTimeout(() => open(which), 150);
}

function open(which, focus = false) {
  clearTimeout(hoverTimer);
  if (page.value !== which) {
    page.value = which;
    query.value = "";
  }
  if (focus) {
    nextTick(() => {
      if (which === "models") search.value?.focus();
      else sub.value?.querySelector('[aria-checked="true"]')?.focus();
    });
  }
}

function back() {
  clearTimeout(hoverTimer);
  const previous = page.value;
  page.value = "";
  nextTick(() => (previous === "levels" ? levelButton : modelButton).value?.focus());
}

function clearQuery() {
  query.value = "";
  search.value?.focus();
}

function keyDown(event) {
  if (event.isComposing || event.ctrlKey || event.metaKey || event.altKey) return;
  const key = event.key;
  const input = event.target === search.value;
  const onRoot = !page.value || (root.value?.contains(event.target) && event.target !== root.value);
  if (key === "Escape") {
    if (query.value) clearQuery();
    else if (page.value) back();
    else choose("dismiss");
  } else if (key === "ArrowLeft" && page.value && (!input || !query.value)) {
    back();
  } else if (key === "ArrowRight" && onRoot) {
    open(event.target === levelButton.value ? "levels" : "models", true);
  } else if (key === "ArrowUp" || key === "ArrowDown") {
    const area = onRoot ? root.value : sub.value;
    const items = [...area.querySelectorAll("[data-item]")];
    if (!items.length) return;
    const index = items.indexOf(document.activeElement);
    const step = key === "ArrowDown" ? 1 : -1;
    const target = index < 0 ? (step === 1 ? 0 : items.length - 1) : (index + step + items.length) % items.length;
    items[target].focus();
    items[target].scrollIntoView({ block: "nearest" });
  } else if (key === "Enter" && input) {
    if (query.value.trim() && results.value.length) choose("model", results.value[0].index);
    else if (!query.value.trim()) choose("auto");
  } else if (!input && key.length === 1 && key.trim()) {
    open("models", true);
    query.value += key;
  } else {
    return;
  }
  event.preventDefault();
}

onMounted(() => {
  if (props.menu.trigger) return;
  document.addEventListener("keydown", keyDown);
  root.value?.focus({ preventScroll: true });
  if (props.menu.showModels) open("models", true);
});
onBeforeUnmount(() => {
  clearTimeout(hoverTimer);
  document.removeEventListener("keydown", keyDown);
});
</script>

<template>
  <button
    v-if="menu.trigger"
    type="button"
    class="trigger"
    :class="{ dark: menu.dark }"
    aria-label="Grok Build 本地模型"
    aria-haspopup="menu"
    :title="automatic ? menu.defaultName : active?.name"
    @click="choose('open')"
  >
    <span>{{ automatic ? menu.defaultName || 'Auto' : active?.name || '重新选模' }}</span>
    <svg width="12" height="12" viewBox="0 0 12 12" aria-hidden="true"><path d="m3 4.5 3 3 3-3" fill="none" stroke="currentColor" stroke-width="1.4" /></svg>
  </button>
  <div
    v-else
    class="picker"
    :class="{ dark: menu.dark, above: menu.above, leftward: menu.left, expanded: page }"
    @pointerdown.self="choose('dismiss')"
    @contextmenu.prevent
  >
    <svg
      class="symbols"
      aria-hidden="true"
    >
      <defs>
        <symbol
          id="arrow"
          viewBox="0 0 16 16"
        >
          <path d="m6 3 5 5-5 5" />
        </symbol>
        <symbol
          id="check"
          viewBox="0 0 16 16"
        >
          <path d="m3 8 3.2 3.2L13 4.5" />
        </symbol>
        <symbol
          id="brain"
          viewBox="0 0 16 16"
        >
          <path d="M8 3.6a2.2 2.2 0 0 0-4.3-.5 2.45 2.45 0 0 0-1.4 3.6 2.5 2.5 0 0 0 .4 4.4 2.35 2.35 0 0 0 2.45 2.3A1.8 1.8 0 0 0 8 12Zm0 0a2.2 2.2 0 0 1 4.3-.5 2.45 2.45 0 0 1 1.4 3.6 2.5 2.5 0 0 1-.4 4.4 2.35 2.35 0 0 1-2.45 2.3A1.8 1.8 0 0 1 8 12M4 3a2.2 2.2 0 0 0 .6 2M12 3a2.2 2.2 0 0 1-.6 2m-9 1.8a2 2 0 0 0 1.8.4m9.4-.4a2 2 0 0 1-1.8.4M5 13a3 3 0 0 0 .4-2.6m5.6 2.6a3 3 0 0 1-.4-2.6M8 7c0 1.3-1.2 2.1-2 2.1" />
        </symbol>
      </defs>
    </svg>
    <section
      ref="root"
      class="panel primary"
      tabindex="-1"
      role="menu"
      aria-label="本地模型选择"
      @mouseleave="cancelHover"
    >
      <div class="description">
        {{ description }}
      </div>
      <div class="line" />
      <button
        ref="modelButton"
        role="menuitem"
        data-item
        aria-haspopup="menu"
        :aria-expanded="page === 'models'"
        @mouseenter="hover('models')"
        @click="open('models', true)"
      >
        <span>模型</span>
        <span
          class="value"
          :title="automatic ? menu.defaultName : active?.name"
        >{{ automatic ? 'Auto' : active?.name || '重新选模' }}</span>
        <svg
          class="arrow"
          aria-hidden="true"
        ><use href="#arrow" /></svg>
      </button>
      <button
        v-if="hasLevels"
        ref="levelButton"
        role="menuitem"
        data-item
        aria-haspopup="menu"
        :aria-expanded="page === 'levels'"
        @mouseenter="hover('levels')"
        @click="open('levels', true)"
      >
        <span>推理强度</span>
        <span class="value">{{ active.effort }}</span>
        <svg
          class="arrow"
          aria-hidden="true"
        ><use href="#arrow" /></svg>
      </button>
    </section>
    <section
      v-if="page"
      ref="sub"
      class="panel secondary"
      :class="{ levels: page === 'levels' }"
      role="menu"
      :aria-label="page === 'levels' ? '推理强度' : '模型'"
    >
      <button
        class="back"
        aria-label="返回模型菜单"
        @click="back"
      >
        <svg aria-hidden="true"><use href="#arrow" /></svg>
        <span>返回模型菜单</span>
      </button>
      <template v-if="page === 'models'">
        <div class="search">
          <svg
            aria-hidden="true"
            viewBox="0 0 16 16"
          >
            <circle
              cx="6.7"
              cy="6.7"
              r="4.8"
            /><path d="m10.2 10.2 4 4" />
          </svg>
          <input
            ref="search"
            v-model="query"
            type="text"
            autocomplete="off"
            spellcheck="false"
            placeholder="搜索模型"
            aria-label="搜索模型"
          >
          <button
            v-if="query"
            class="clear"
            aria-label="清除搜索内容"
            @click="clearQuery"
          >
            <svg
              aria-hidden="true"
              viewBox="0 0 16 16"
            ><path d="m4 4 8 8m0-8-8 8" /></svg>
          </button>
        </div>
        <div class="scroll">
          <template v-if="!query.trim()">
            <button
              role="menuitemradio"
              data-item
              :aria-checked="automatic"
              :title="menu.defaultName"
              @click="choose('auto')"
            >
              <span>Auto</span>
              <svg
                v-if="automatic"
                class="check"
                aria-hidden="true"
              ><use href="#check" /></svg>
            </button>
            <div class="line" />
          </template>
          <button
            v-for="row in results"
            :key="row.index"
            role="menuitemradio"
            data-item
            :title="[row.name, row.detail, row.effort].filter(Boolean).join(' · ')"
            :aria-checked="menu.current === row.index"
            @click="choose('model', row.index)"
          >
            <span
              class="name"
              dir="auto"
            >{{ row.name }}</span>
            <span
              v-if="row.effort && row.effort !== 'Disabled'"
              class="effort"
            >
              <svg aria-hidden="true"><use href="#brain" /></svg>
              <span>{{ row.effort }}</span>
            </span>
            <svg
              v-if="menu.current === row.index"
              class="check"
              aria-hidden="true"
            ><use href="#check" /></svg>
          </button>
          <div
            v-if="!results.length"
            role="status"
            class="empty"
          >
            没有匹配的模型
          </div>
        </div>
        <div class="line" />
        <button
          class="more"
          data-item
          role="menuitem"
          @click="choose('more')"
        >
          更多模型
        </button>
      </template>
      <div
        v-else
        class="scroll"
      >
        <button
          v-for="(level, index) in active.levels"
          :key="level"
          role="menuitemradio"
          data-item
          :aria-checked="level === active.effort"
          @click="choose('level', menu.current, index)"
        >
          <span class="name">{{ level }}</span>
          <svg
            v-if="active.effort === level"
            class="check"
            aria-hidden="true"
          ><use href="#check" /></svg>
        </button>
      </div>
    </section>
  </div>
</template>

<style scoped>
:global(html), :global(body), :global(#picker) {
  margin: 0;
  width: 100%;
  height: 100%;
  overflow: hidden;
  background: transparent;
}
.trigger {
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 4px;
  width: 100%;
  height: 100%;
  padding: 0 6px;
  border: 1px solid #c7d8cd;
  border-radius: 7px;
  color: #225637;
  background: #f1f8f3;
  font: 500 12px/1.2 "Segoe UI", "Microsoft YaHei", sans-serif;
  cursor: pointer;
}
.trigger.dark { border-color: #385344; background: #20362b; color: #b1e8c6; }
.trigger:hover { border-color: #32a663; }
.trigger span { overflow: hidden; white-space: nowrap; text-overflow: ellipsis; }
.trigger svg { flex: none; }
.picker {
  --paper: #fff;
  --ink: #222;
  --muted: #777;
  --hint: #aaa;
  --line: #ececec;
  --edge: #e3e3e3;
  --hover: #ededed;
  --shadow: 0 4px 12px rgb(0 0 0 / 6%), 0 1px 3px rgb(0 0 0 / 2%);
  display: flex;
  align-items: flex-start;
  width: 100%;
  height: 100%;
  box-sizing: border-box;
  padding: 12px;
  color: var(--ink);
  font: 400 13px/18px "Segoe UI", "Microsoft YaHei UI", sans-serif;
  -webkit-font-smoothing: antialiased;
  user-select: none;
}
.dark {
  --paper: #262626;
  --ink: #e8e8e8;
  --muted: #aaa;
  --hint: #999;
  --line: #393939;
  --edge: #414141;
  --hover: #393939;
  --shadow: 0 6px 16px rgb(0 0 0 / 22%);
  color-scheme: dark;
}
.picker *, .picker *::before { box-sizing: border-box; }
.picker.above { align-items: flex-end; }
.picker.leftward { flex-direction: row-reverse; }
.panel {
  display: flex;
  flex-direction: column;
  max-width: 100%;
  max-height: 100%;
  padding: 5px;
  border: 1px solid var(--edge);
  border-radius: 14px;
  background: var(--paper);
  box-shadow: var(--shadow);
  overflow: hidden;
}
.primary { width: 228px; outline: none; }
.secondary {
  z-index: 1;
  width: 244px;
  margin: 15px 0 0 -3px;
  max-height: calc(100% - 15px);
}
.above .secondary { margin-top: 0; margin-bottom: 15px; }
.leftward .secondary { margin-left: 0; margin-right: -3px; }
.secondary.levels { width: 180px; }
.description {
  min-height: 48px;
  display: flex;
  align-items: center;
  padding: 6px 8px 5px;
  overflow-wrap: anywhere;
}
.line {
  height: 1px;
  flex-shrink: 0;
  margin: 6px 8px;
  background: var(--line);
}
button, input {
  color: inherit;
  font: inherit;
  background: transparent;
  border: 0;
  outline: none;
}
button {
  display: flex;
  flex-shrink: 0;
  align-items: center;
  width: 100%;
  height: 32px;
  padding: 0 8px;
  gap: 4px;
  text-align: left;
  border-radius: 8px;
  cursor: pointer;
}
button:hover, button:focus-visible, button[aria-expanded="true"] { background: var(--hover); }
button:focus-visible { outline: 1px solid var(--hint); outline-offset: -1px; }
svg {
  flex: none;
  width: 14px;
  height: 14px;
  fill: none;
  stroke: currentColor;
  stroke-width: 1.25;
  stroke-linecap: round;
  stroke-linejoin: round;
}
.symbols { position: absolute; width: 0; height: 0; }
.primary button > span:first-child { white-space: nowrap; }
.name, .value, .effort span {
  min-width: 0;
  overflow: hidden;
  white-space: nowrap;
  text-overflow: ellipsis;
}
.value { margin-left: auto; padding-left: 10px; color: var(--muted); }
.arrow, .check, .more, .search, .effort { color: var(--muted); }
.leftward .arrow, .back svg { transform: rotate(180deg); }
.check { margin-left: auto; width: 13px; height: 13px; }
.effort {
  display: inline-flex;
  flex: none;
  align-items: center;
  gap: 3px;
  max-width: 44%;
  min-width: 32px;
}
.effort svg { width: 13px; height: 13px; }
.search {
  display: flex;
  align-items: center;
  flex-shrink: 0;
  height: 40px;
  padding: 0 12px 4px;
  margin: 0 -5px 6px;
  gap: 8px;
  border-bottom: 1px solid var(--line);
}
.search input {
  flex: 1;
  padding: 0;
  min-width: 0;
  color: var(--ink);
}
.search input::placeholder { color: var(--hint); }
.clear { width: 22px; height: 22px; justify-content: center; padding: 0; }
.empty { padding: 12px 8px; text-align: center; color: var(--muted); }
.scroll { min-height: 0; overflow-y: auto; scrollbar-width: thin; scrollbar-color: var(--edge) transparent; }
.back { display: none; }
@media (max-width: 487px) {
  .expanded .primary { display: none; }
  .picker .secondary { margin: 0; max-height: 100%; width: 100%; }
  .back { display: flex; }
}
</style>
