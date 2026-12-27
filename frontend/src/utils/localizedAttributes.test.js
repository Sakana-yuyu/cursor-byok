import test from "node:test";
import assert from "node:assert/strict";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parse, compileTemplate } from "@vue/compiler-sfc";
import { staticI18nPlugin } from "../../plugins/static-i18n-plugin.js";

function transformTemplate(template) {
  const root = fileURLToPath(new URL("../../", import.meta.url));
  const filename = path.join(root, "src", "TestAttributes.vue");
  const plugin = staticI18nPlugin();
  plugin.configResolved({ root });
  const source = `<template>${template}</template>`;
  const code = plugin.transform(source, filename)?.code ?? source;
  const { descriptor, errors } = parse(code, { filename });
  assert.deepEqual(errors, []);
  const markup = descriptor.template.content;
  assert.deepEqual(compileTemplate({ source: markup, filename, id: "test-attr" }).errors, []);
  return markup;
}

test("静态属性和引用脚本中翻译对象的属性都在渲染时取出文字", () => {
  const text = transformTemplate(`<button aria-label="关闭窗口" :title="collapsed ? item.label : undefined" />`);
  assert.match(text, /:aria-label="\$localizedAttr\(\$ls\(/u);
  assert.ok(text.includes(':title="$localizedAttr(collapsed ? item.label : undefined)"'));
});

test("中文条件表达式只转换一次，嵌套组件、HTML 实体和普通数据绑定保持原义", () => {
  const text = transformTemplate(`<Select :aria-label="active ? '收起' : '展开'" :placeholder="hint" :title="left &amp;&amp; right" :model-value="value" :disabled="busy" @click="open" />`);
  assert.equal(text.match(/\$localizedAttr\(/gu)?.length, 3);
  assert.equal(text.match(/\$ls\(/gu)?.length, 2);
  assert.ok(text.includes(':title="$localizedAttr(left &amp;&amp; right)"'));
  assert.ok(text.includes(':model-value="value" :disabled="busy" @click="open"'));
});
