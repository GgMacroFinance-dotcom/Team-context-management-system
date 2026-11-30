// 正文里挪块、列表里挪一项（docs/editor.md 最后几节）：Alt+Shift+↑↓ 和拖把手用的同一个函数，不用浏览器。
import assert from "node:assert/strict";
import { test } from "node:test";

import { undo } from "prosemirror-history";

import { itemsAt, moveBlock, moveChild, moveTo, moveTopBlock, topIndex } from "../src/blocks.ts";
import { open } from "./fake-view.ts";

const MD = "### 标题\n\n第一段。\n\n- 甲\n- 乙\n\n> 引用\n\n---\n\n| 表头 |\n| --- |\n| 格 |";

test("挪到前面、后面、最前、最后", () => {
  const v = open(MD);
  // 第 2 块（列表）挪到最前。
  v.dispatch(moveTopBlock(v.state, 2, 0)!);
  assert.equal(v.markdown, "- 甲\n- 乙\n\n### 标题\n\n第一段。\n\n> 引用\n\n---\n\n| 表头 |\n| --- |\n| 格 |");
  assert.equal(topIndex(v.state), 0, "光标跟着挪过去的那一块");
  // 最前的挪到最后（表格后面）。
  v.dispatch(moveTopBlock(v.state, 0, v.state.doc.childCount)!);
  assert.equal(v.markdown, "### 标题\n\n第一段。\n\n> 引用\n\n---\n\n| 表头 |\n| --- |\n| 格 |\n\n- 甲\n- 乙");
  // 分隔线（不是文字块）也能挪，挪到第一段前面。
  v.dispatch(moveTopBlock(v.state, 3, 1)!);
  assert.equal((v.markdown as string).split("\n\n").slice(0, 3).join("|"), "### 标题|---|第一段。");
});

test("原地、越界不算", () => {
  const v = open(MD);
  const n = v.state.doc.childCount;
  for (const [from, gap] of [[1, 1], [1, 2], [-1, 0], [n, 0], [0, n + 1]]) {
    assert.equal(moveTopBlock(v.state, from, gap), null, `${from} → ${gap}`);
  }
});

test("挪光标所在的块（Alt+Shift+↑↓ 用的命令），挪到头了不动；撤销回去", () => {
  const v = open("第一段。\n\n第二|段。\n\n第三段。");
  assert.ok(v.run(moveBlock(-1)));
  assert.equal(v.markdown, "第二段。\n\n第一段。\n\n第三段。");
  assert.equal(v.run(moveBlock(-1)), false, "已经在最前");
  v.run(moveBlock(1));
  v.run(moveBlock(1));
  assert.equal(v.markdown, "第一段。\n\n第三段。\n\n第二段。");
  assert.equal(v.run(moveBlock(1)), false, "已经在最后");
  v.run(undo);
  assert.equal(v.markdown, "第一段。\n\n第二段。\n\n第三段。");
});

test("列表里的光标挪的是这一项，挪到头了挪整个列表", () => {
  const v = open("开头。\n\n- 甲\n- 乙|\n\n结尾。");
  v.run(moveBlock(-1));
  assert.equal(v.markdown, "开头。\n\n- 乙\n- 甲\n\n结尾。");
  assert.deepEqual(itemsAt(v.state).map((s) => s.index), [0], "光标跟着这一项");
  // 已经是第一项：往外一层，挪整个列表。
  v.run(moveBlock(-1));
  assert.equal(v.markdown, "- 乙\n- 甲\n\n开头。\n\n结尾。");
  assert.equal(v.run(moveBlock(-1)), false, "整个列表也在最前了");
  v.run(undo);
  assert.equal(v.markdown, "开头。\n\n- 乙\n- 甲\n\n结尾。", "撤销一次回去一步");
});

test("嵌套的列表：先在里面那层挪，到头了挪外面那一项", () => {
  const v = open("- 甲\n  - 子一|\n  - 子二\n- 乙");
  v.run(moveBlock(1));
  assert.equal(v.markdown, "- 甲\n  - 子二\n  - 子一\n- 乙");
  // 子一已经在里面那层的最后：挪的是外面的“甲”（带着子列表）。
  v.run(moveBlock(1));
  assert.equal(v.markdown, "- 乙\n- 甲\n  - 子二\n  - 子一");
});

test("拖一项（moveChild）：有序列表重新编号，待办的勾跟着走；组不对、越界不算", () => {
  const v = open("前面。\n\n1. 一\n2. 二\n3. 三\n\n- [ ] 未做\n- [x] 做了");
  const list = itemsAt(open("前面。\n\n1. |一\n2. 二\n3. 三").state)[0];
  v.dispatch(moveChild(v.state, list.start, 2, 0)!);
  assert.equal(v.markdown, "前面。\n\n1. 三\n2. 一\n3. 二\n\n- [ ] 未做\n- [x] 做了");
  assert.equal(moveChild(v.state, list.start, 0, 1), null, "原地");
  assert.equal(moveChild(v.state, list.start, 3, 0), null, "越界");
  assert.equal(moveChild(v.state, list.start + 1, 0, 2), null, "不是一组的开头");
  const tasks = itemsAt(open("前面。\n\n1. 一\n2. 二\n3. 三\n\n- [ ] |未做\n- [x] 做了").state)[0];
  v.dispatch(moveChild(v.state, tasks.start, 1, 0)!);
  assert.equal(v.markdown, "前面。\n\n1. 三\n2. 一\n3. 二\n\n- [x] 做了\n- [ ] 未做");
});

// 光标放在 `|` 的地方，取光标所在的最里面那一项（拖它）。
const itemOf = (md: string) => itemsAt(open(md).state)[0];

test("一项拖进别的列表：有序、无序、嵌套的都行；光标跟着这一项", () => {
  const md = "- 甲\n- 乙\n\n中间。\n\n1. 一\n2. 二";
  const v = open(md);
  const from = itemOf("- 甲\n- |乙\n\n中间。\n\n1. 一\n2. 二");
  const to = itemOf("- 甲\n- 乙\n\n中间。\n\n1. |一\n2. 二");
  v.dispatch(moveTo(v.state, from, { start: to.start, index: 1 })!);
  assert.equal(v.markdown, "- 甲\n\n中间。\n\n1. 一\n2. 乙\n3. 二");
  assert.equal(v.state.selection.$from.parent.textContent, "乙", "光标在挪过去的那一项");
  // 拖进嵌套的列表：“二”放到“甲”下面的子列表里。
  const w = open("- 甲\n  - 子\n- 乙");
  const sub = itemOf("- 甲\n  - |子\n- 乙");
  w.dispatch(moveTo(w.state, itemOf("- 甲\n  - 子\n- |乙"), { start: sub.start, index: 1 })!);
  assert.equal(w.markdown, "- 甲\n  - 子\n  - 乙");
});

test("一项拖出列表：变回段落，子列表变成正文里的列表，待办的勾去掉；最后一项拖走了列表也去掉", () => {
  const v = open("开头。\n\n- [x] 做了\n- 有子\n  - 子\n\n结尾。");
  v.dispatch(moveTo(v.state, itemOf("开头。\n\n- [x] 做了\n- |有子\n  - 子\n\n结尾。"), { start: 0, index: 0 })!);
  assert.equal(v.markdown, "有子\n\n- 子\n\n开头。\n\n- [x] 做了\n\n结尾。");
  // 列表只剩一项，拖到正文最后：列表去掉。
  const at = itemsAt(v.state).length;
  assert.equal(at, 0, "光标在拖出来的段落里，不在列表里");
  const last = itemOf("有子\n\n- 子\n\n开头。\n\n- [x] |做了\n\n结尾。");
  v.dispatch(moveTo(v.state, last, { start: 0, index: v.state.doc.childCount })!);
  assert.equal(v.markdown, "有子\n\n- 子\n\n开头。\n\n结尾。\n\n做了");
  // 正文里只有一个一项的列表，拖到它前面：正文还在，列表没了。
  const w = open("- 唯一");
  w.dispatch(moveTo(w.state, itemOf("- |唯一"), { start: 0, index: 0 })!);
  assert.equal(w.markdown, "唯一");
  w.run(undo);
  assert.equal(w.markdown, "- 唯一", "撤销回去");
});

test("拖不了：正文最外面一层的块放进列表、一项放进它自己的子列表", () => {
  const v = open("段落。\n\n- 甲\n  - 子\n- 乙");
  const sub = itemOf("段落。\n\n- 甲\n  - |子\n- 乙");
  assert.equal(moveTo(v.state, { start: 0, index: 0 }, { start: sub.start, index: 0 }), null, "段落不往列表里放");
  const parent = itemOf("段落。\n\n- |甲\n  - 子\n- 乙");
  assert.equal(moveTo(v.state, parent, { start: sub.start, index: 1 }), null, "甲不能放进自己的子列表");
});
