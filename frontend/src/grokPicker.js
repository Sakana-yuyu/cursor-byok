import { createApp, h, shallowRef } from "vue";
import GrokBuildPicker from "@/components/GrokBuildPicker.vue";
import { installI18nRuntime, prepareInitialLocale } from "@/i18n/runtime";
import { invokeTauriDesktop, isTauriRuntime, listenGrokPicker, runtimeEvents } from "@/services/runtimeAdapter";

const opened = shallowRef(null);

function send(action) {
  if (isTauriRuntime) return invokeTauriDesktop("GrokPickerAction", [action]);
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
  if (!isTauriRuntime) opened.value = null;
  const sent = send({ ...action, token: current.token });
  if (isTauriRuntime && action.kind === "more") {
    void sent.then(() => invokeTauriDesktop("OpenModelConfigWindow"));
  }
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

  if (isTauriRuntime) {
    await listenGrokPicker((data) => {
      opened.value = { ...data, showModels: !data.trigger, dark: window.matchMedia("(prefers-color-scheme: dark)").matches };
    });
  } else if (import.meta.env.MODE === "browser-preview") {
    window.addEventListener("grok-picker:open", (e) => { opened.value = e.detail; });
  } else {
    runtimeEvents.On("grok-picker:open", (e) => { opened.value = { ...e.data, showModels: true }; });
  }
  send({ kind: "ready" });
}

void mount();
