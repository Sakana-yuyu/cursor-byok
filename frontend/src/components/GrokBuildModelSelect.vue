<script setup>
import { computed, ref } from "vue";
import Select from "@/components/ui/Select.vue";
import { supportsGrokChatPicker } from "@/services/runtimeAdapter";
import { useMessage } from "@/composables/useMessage";
import { appState, saveGrokBuildChatPicker, saveGrokBuildModel, toUserError } from "@/state/appState";
import { MODEL_SOURCE_THIRD_PARTY } from "@/utils/modelAdapter";

const props = defineProps({ disabled: Boolean });
const message = useMessage();
const busy = ref(false);
const locked = computed(() => props.disabled || busy.value || appState.configSaving);
const localProfile = computed(() => appState.grokBuildProfile === "local");
const inChat = computed(() => !supportsGrokChatPicker || localProfile.value || appState.grokBuildChatPicker);
const selected = computed(() => localProfile.value ? appState.grokBuildLocalModelID : appState.grokBuildModelID);
const modes = [
  { id: false, label: "助手选模", icon: "icon-[mdi--monitor]" },
  { id: true, label: "对话选模", icon: "icon-[mdi--message-outline]" },
];
const options = computed(() => {
  const channels = appState.modelAdapters.filter((item) => item.id && !item.disabled && item.source === MODEL_SOURCE_THIRD_PARTY);
  const counts = new Map();
  for (const channel of channels) {
    const name = channel.displayName || channel.modelID;
    counts.set(name, (counts.get(name) || 0) + 1);
  }
  const models = channels.map((channel) => {
    const name = channel.displayName || channel.modelID;
    const group = counts.get(name) > 1 && channel.groupName;
    return { value: channel.id, label: group ? `${name} · ${group}` : name };
  });
  models.unshift({ value: "", label: inChat.value ? "首个可用模型" : "跟随客户端" });
  return models;
});

async function saveSelection(save, value, current) {
  if (locked.value || value === current) return;
  busy.value = true;
  try {
    const result = await save(value);
    if (!result?.ok) throw new Error(result?.error || "切换失败");
  } catch (error) {
    message.error(toUserError(error));
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <div class="flex max-w-full flex-wrap items-center justify-end gap-2">
    <div
      v-if="!localProfile && supportsGrokChatPicker"
      role="group"
      aria-label="选模方式"
      class="flex max-w-full rounded-lg border border-[#414141] bg-[#191919] p-0.5"
    >
      <button
        v-for="mode in modes"
        :key="String(mode.id)"
        type="button"
        :aria-pressed="appState.grokBuildChatPicker === mode.id"
        :disabled="locked"
        class="flex min-h-7 items-center justify-center gap-1.5 rounded-md px-2.5 text-xs transition-colors focus-visible:outline focus-visible:outline-[#44cf93] disabled:opacity-60"
        :class="appState.grokBuildChatPicker === mode.id ? 'bg-[#254437] text-[#8fe2b8]' : 'text-[#bbb] hover:bg-white/5 hover:text-white'"
        @click="saveSelection(saveGrokBuildChatPicker, mode.id, appState.grokBuildChatPicker)"
      >
        <span
          :class="[mode.icon, 'shrink-0 text-sm']"
          aria-hidden="true"
        />{{ mode.label }}
      </button>
    </div>
    <div class="flex min-w-0 max-w-full items-center gap-2">
      <span
        v-if="inChat"
        class="shrink-0 text-xs text-[#b5b5b5]"
      >默认</span>
      <div class="w-[216px] min-w-0 max-w-full">
        <Select
          aria-label="Grok Build 本地模型"
          placeholder="模型不可用，请重新选择"
          :model-value="selected"
          :options="options"
          :disabled="locked || !options.length"
          @change="saveSelection(saveGrokBuildModel, $event, selected)"
        />
      </div>
    </div>
  </div>
</template>
