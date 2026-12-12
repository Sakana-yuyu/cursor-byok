<script setup>
import { computed } from "vue";

const props = defineProps({
  allStations: Boolean,
  currentRange: Boolean,
  station: { type: String, default: "" },
  disabled: Boolean,
});
const emit = defineEmits(["clear"]);
const label = computed(() => {
  if (!props.allStations) return `清除${props.station}的消耗`;
  return props.currentRange ? "清空当前范围的站点消耗" : "清空站点消耗";
});
</script>

<template>
  <button
    type="button"
    class="inline-flex h-6 shrink-0 items-center justify-center gap-1 rounded-[6px] text-[11px] transition-colors enabled:hover:bg-[#402727] enabled:hover:text-[#fca5a5] focus-visible:outline focus-visible:outline-1 focus-visible:outline-[#fca5a5] disabled:cursor-not-allowed disabled:opacity-45"
    :class="allStations ? 'border border-[#3b3b3b] bg-[#242424] px-2 text-[#b0b0b0]' : 'w-6 text-[#898989]'"
    :disabled="disabled || (!allStations && !station.trim())"
    :aria-label="label"
    :title="label"
    @click="emit('clear', { allStations, station })"
  >
    <span
      class="icon-[mdi--trash-can-outline] text-[14px]"
      aria-hidden="true"
    />
    <span v-if="allStations">{{ currentRange ? "清空当前范围" : "清空站点消耗" }}</span>
  </button>
</template>
