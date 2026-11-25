<script setup>
defineProps({
  title: { type: String, required: true },
  description: { type: String, default: "" },
  icon: { type: String, default: "" },
});
</script>

<template>
  <section class="flex flex-col gap-3">
    <div class="flex items-start justify-between gap-3">
      <div class="min-w-0">
        <div class="center-row gap-2">
          <span v-if="icon" :class="icon" class="text-[18px] text-[var(--brand-soft)]" aria-hidden="true" />
          <h3 class="text-sm font-medium text-[var(--text-primary)]">{{ title }}</h3>
        </div>
        <p v-if="description" class="mt-1 text-xs leading-relaxed text-[var(--text-faint)]">{{ description }}</p>
      </div>
      <div v-if="$slots.actions" class="shrink-0">
        <slot name="actions" />
      </div>
    </div>
    <slot />
  </section>
</template>
