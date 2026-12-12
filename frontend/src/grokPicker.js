import { createApp, h, shallowRef } from "vue";
import GrokBuildPicker from "@/components/GrokBuildPicker.vue";
import { installI18nRuntime, prepareInitialLocale } from "@/i18n/runtime";
import { runtimeEvents } from "@/services/runtimeAdapter";

const opened = shallowRef(null);

function send(action) {
  const raw = JSON.stringify(action);
  if (import.meta.env.MODE === "browser-preview") {
    window.dispatchEvent(new CustomEvent("grok-picker:action", { detail: raw }));
    return;
  }
  return runtimeEvents.Emit("grok-picker:action", raw);
}

function select(action) {
  const current = opened.value;
  if (!current) return;
  opened.value = null;
  send({ ...action, token: current.token });
}

async function mount() {
  await prepareInitialLocale();
  const app = createApp({
    render() {
      const menu = opened.value;
      return menu ? h(GrokBuildPicker, { key: menu.token, menu, onSelect: select }) : null;
    },
  });
  installI18nRuntime(app);
  app.mount("#picker");

  if (import.meta.env.MODE === "browser-preview") {
    window.addEventListener("grok-picker:open", (e) => { opened.value = e.detail; });
  } else {
    runtimeEvents.On("grok-picker:open", (e) => { opened.value = e.data; });
  }
  send({ kind: "ready" });
}

void mount();
