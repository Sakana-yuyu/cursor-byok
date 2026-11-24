<script setup>
defineProps({
  variant: {
    type: String,
    default: "default",
    validator: (v) => ["default", "primary", "text", "danger"].includes(v),
  },
});
</script>

<template>
  <button
    v-if="variant === 'text'"
    type="button"
    class="!whitespace-nowrap shrink-0 cursor-pointer text-sm text-[var(--text-secondary)] transition-colors duration-150 active:text-[#10AD5D] hover:text-[#10ad5cd9]"
  >
    <slot />
  </button>
  <!-- dir-1「仪器面板」：直角按钮 + 发丝线描边；primary 用唯一 accent 绿底黑字 -->
  <button
    v-else
    type="button"
    class="!whitespace-nowrap center-row shrink-0 min-h-[28px] cursor-pointer gap-[6px] border px-[12px] py-[5px] text-[13px] transition-colors duration-150 disabled:cursor-not-allowed disabled:opacity-50"
    :class="{
      'border-[var(--border-2)] bg-[var(--bg-card)] text-[var(--text-primary)] hover:bg-[var(--bg-hover)]': variant === 'default',
      'border-[var(--brand)] bg-[var(--brand)] font-medium text-[var(--brand-ink)] hover:brightness-110': variant === 'primary',
      'border-[#5c2626] bg-[#2a1313] text-[#f0b0a8] hover:bg-[#341818]': variant === 'danger',
    }"
  >
    <slot />
  </button>
</template>
