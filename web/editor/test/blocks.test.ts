// 正文里挪块（docs/editor.md 最后一节）：Alt+Shift+↑↓ 和拖把手用的同一个函数，不用浏览器。
import assert from "node:assert/strict";
import { test } from "node:test";

import { undo } from "prosemirror-history";

import { moveBlock, moveTopBlock, topIndex } from "../src/blocks.ts";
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

test("列表里的光标挪的是整个列表", () => {
  const v = open("开头。\n\n- 甲\n- 乙|\n\n结尾。");
  v.run(moveBlock(1));
  assert.equal(v.markdown, "开头。\n\n结尾。\n\n- 甲\n- 乙");
});
