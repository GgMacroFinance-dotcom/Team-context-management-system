// 提议显示成差异（docs/editor.md E4）：按块比、配对的块按字比、往列表里面比、太大不细比。
// 显示（装饰、颜色）要浏览器，在 scripts/proposal-walk.js 里看。
import assert from "node:assert/strict";
import { test } from "node:test";

import { type Mark, diffMarkdown } from "../src/diff.ts";
import { toMarkdown } from "../src/markdown.ts";

/** 每一段标出来的：改的是什么、是整块还是字、里面的字。 */
function show(before: string, after: string) {
  const d = diffMarkdown(before, after);
  return d.marks.map((m: Mark) => [m.change, m.block ? "块" : "字", d.doc.textBetween(m.from, m.to, "/", "*")]);
}

test("一样的：没有标记，文档就是原样", () => {
  const md = "第一段。\n\n- 甲\n- 乙\n\n```\ncode\n```";
  const d = diffMarkdown(md, md);
  assert.equal(d.same, true);
  assert.deepEqual(d.marks, []);
  assert.equal(toMarkdown(d.doc), md);
});

test("一段改了几个字：合成一段，删的、加的字都标出来", () => {
  assert.deepEqual(show("CPI 用国家统计局的数。", "CPI、PPI 都用国家统计局的数。"), [
    ["removed", "字", " "],
    ["added", "字", "、PPI 都"],
  ]);
  assert.deepEqual(show("所有数字注明来源。", "所有数字都要注明来源。"), [["added", "字", "都要"]]);
  assert.deepEqual(show("同比按上年同月算。", "环比按上月算。"), [
    ["removed", "字", "同"],
    ["added", "字", "环"],
    ["removed", "字", "年同"],
  ]);
  // 一个字都对不上：整块删了再加。
  assert.deepEqual(show("甲乙", "丙丁"), [
    ["removed", "块", "甲乙"],
    ["added", "块", "丙丁"],
  ]);
});

test("加了一段、删了一段：整块标", () => {
  assert.deepEqual(show("甲。\n\n乙。", "甲。\n\n乙。\n\n丙。"), [["added", "块", "丙。"]]);
  assert.deepEqual(show("甲。\n\n乙。", "乙。"), [["removed", "块", "甲。"]]);
  // 段落换成标题：不是同一种块，删了再加。
  assert.deepEqual(show("甲。", "### 甲。"), [
    ["removed", "块", "甲。"],
    ["added", "块", "甲。"],
  ]);
});

test("新建、归档：全是加的、全是删的", () => {
  assert.deepEqual(show("", "甲。\n\n- 乙"), [
    ["added", "块", "甲。"],
    ["added", "块", "乙"],
  ]);
  assert.deepEqual(show("甲。", ""), [["removed", "块", "甲。"]]);
});

test("列表里面接着比：只标改了的那一项里的字，加的项整项标", () => {
  assert.deepEqual(show("- 甲\n- 乙\n- 丙", "- 甲\n- 乙改\n- 丙\n- 丁"), [
    ["added", "字", "改"],
    ["added", "块", "丁"],
  ]);
  // 待办勾上了：属性不一样，那一项删了再加。
  assert.deepEqual(show("- [ ] 做完", "- [x] 做完"), [
    ["removed", "块", "做完"],
    ["added", "块", "做完"],
  ]);
});

test("样式也算：加粗了的字删了再加", () => {
  assert.deepEqual(show("一定要注明。", "**一定**要注明。"), [
    ["removed", "字", "一定"],
    ["added", "字", "一定"],
  ]);
});

test("表格按行比", () => {
  const before = "| 指标 | 来源 |\n| --- | --- |\n| CPI | 统计局 |";
  const after = "| 指标 | 来源 |\n| --- | --- |\n| CPI | 统计局 |\n| PPI | 统计局 |";
  assert.deepEqual(show(before, after), [["added", "块", "PPI/统计局"]]);
});

test("合起来的文档位置对：标记都落在文档里，删的字在加的字前面", () => {
  const d = diffMarkdown("第一段旧的。\n\n- 甲\n\n尾巴", "第一段新的。\n\n- 甲\n- 乙\n\n尾巴");
  for (const m of d.marks) assert.ok(m.from >= 0 && m.to <= d.doc.content.size && m.from < m.to, JSON.stringify(m));
  assert.equal(d.doc.textBetween(0, d.doc.content.size, "/"), "第一段旧新的。/甲/乙/尾巴");
  d.doc.check();
});

test("很长的正文也比得完", () => {
  const before = Array.from({ length: 300 }, (_, i) => `第 ${i} 段，${"字".repeat(40)}。`).join("\n\n");
  const after = before.replace("第 150 段", "第 150 段改过").replace("第 3 段", "第三段");
  const t = performance.now();
  const d = diffMarkdown(before, after);
  assert.ok(performance.now() - t < 1000);
  assert.equal(d.marks.filter((m) => m.block).length, 0);
});
