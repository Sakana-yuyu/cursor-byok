<script setup>
const props = defineProps({
  enabled: { type: Boolean, default: false },
  disabled: { type: Boolean, default: false },
  busy: { type: Boolean, default: false },
  compact: { type: Boolean, default: false },
  label: { type: String, default: "" },
  description: { type: String, default: "" },
  enabledText: { type: String, default: "已开启" },
  disabledText: { type: String, default: "已关闭" },
  busyText: { type: String, default: "切换中..." },
  ariaLabel: { type: String, default: "" },
});

const emit = defineEmits(["change"]);

function handleToggle() {
  if (props.disabled || props.busy) {
    return;
  }
  emit("change", !props.enabled);
}
</script>

<template>
  <div
    class="flex items-center justify-between gap-4"
    :class="compact ? 'py-0' : 'py-1'"
  >
    <div class="flex min-w-0 flex-col" :class="compact ? 'gap-[2px]' : 'gap-1'">
      <div :class="compact ? 'text-[12px]' : 'text-sm'" class="font-medium text-white">
        {{ label }}
      </div>
      <div
        v-if="description"
        :class="compact ? 'text-[11px] leading-[16px]' : 'text-xs'"
        class="text-[var(--text-secondary)]"
      >
        {{ description }}
      </div>
      <div
        :class="[
          compact ? 'text-[11px] leading-[16px]' : 'text-xs',
          enabled ? 'text-[#10AD5D]' : 'text-[var(--text-secondary)]',
        ]"
      >
        {{ busy ? busyText : enabled ? enabledText : disabledText }}
      </div>
    </div>

    <button
      type="button"
      role="switch"
      :aria-checked="enabled"
      :aria-label="ariaLabel || label || undefined"
      :disabled="disabled || busy"
      class="relative inline-flex h-[20px] w-[40px] shrink-0 cursor-pointer border border-[var(--border-2)] bg-[var(--bg-app)] outline-none transition-colors duration-150 ease-out disabled:cursor-not-allowed disabled:opacity-55 focus-visible:ring-2 focus-visible:ring-[#10AD5D]/35"
      :class="{ '!border-[#10AD5D]': enabled }"
      @click="handleToggle"
    >
      <!-- dir-1「仪器面板」：直角轨道 + 直角方块滑块；steps(2) 阶梯缓动的仪器感 -->
      <span
        class="absolute left-[2px] top-[2px] inline-flex h-[14px] w-[14px] transition-transform duration-150"
        style="transition-timing-function: steps(2, jump-end)"
        :class="enabled ? 'translate-x-[20px] bg-[#10AD5D]' : 'translate-x-0 bg-[var(--text-faint)]'"
      />
    </button>
  </div>
</template>
