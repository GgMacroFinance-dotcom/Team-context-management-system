// 表格（docs/editor.md E3）：插入、格子之间跳、回车到下一行、加删行列、对齐，写回 Markdown。
import assert from "node:assert/strict";
import { test } from "node:test";

import { EditorState, TextSelection } from "prosemirror-state";
import { addColumnAfter, deleteRow } from "prosemirror-tables";

import { editPlugins } from "../src/commands.ts";
import { toDoc } from "../src/markdown.ts";
import { slashPlugin } from "../src/slash.ts";
import { alignColumn, insertTable, tablePlugins } from "../src/table.ts";
import { FakeView, open } from "./fake-view.ts";

const plugins = () => [slashPlugin(), ...tablePlugins(), ...editPlugins()];

/** 打开一段有表格的正文，光标放在第 `n` 个字 `text` 的开头。 */
function openAt(md: string, text: string): FakeView {
  const doc = toDoc(md);
  let pos = -1;
  doc.descendants((node, p) => {
    if (pos < 0 && node.isText && node.text!.includes(text)) pos = p + node.text!.indexOf(text);
  });
  assert.ok(pos >= 0, text);
  const state = EditorState.create({ doc, plugins: plugins() });
  return new FakeView(state.apply(state.tr.setSelection(TextSelection.create(state.doc, pos))));
}

const TABLE = "| 指标 | 发布日 |\n| --- | --- |\n| CPI | 9 日 |";

test("斜杠菜单插表格：换掉空的一段，光标在第一格，打字、Tab 跳格", () => {
  const v = open("前面|", plugins());
  assert.ok(v.key("Enter"));
  v.type("/bg");
  assert.ok(v.key("Enter"));
  v.type("指标");
  assert.ok(v.key("Tab"));
  v.type("发布日");
  assert.ok(v.key("Tab"));
  v.type("CPI");
  assert.equal(v.markdown, "前面\n\n| 指标 | 发布日 |\n| --- | --- |\n| CPI | |\n| | |");
});

test("插在有字的段落后面；表格里、代码块里不插", () => {
  const v = open("一段|", plugins());
  assert.ok(v.run(insertTable));
  assert.equal(v.markdown, "一段\n\n| | |\n| --- | --- |\n| | |\n| | |");
  assert.equal(v.run(insertTable), false);
  const c = open("```\n|\n```", plugins());
  assert.equal(c.run(insertTable), false);
});

test("最后一格按 Tab 加一行", () => {
  const v = openAt(TABLE, "9 日");
  assert.ok(v.key("Tab"));
  v.type("PMI");
  assert.equal(v.markdown, `${TABLE}\n| PMI | |`);
});

test("回车到下一行同一列，最后一行时加一行", () => {
  const v = openAt(TABLE, "发布日");
  assert.ok(v.key("Enter"));
  v.type("前");
  assert.ok(v.key("Enter"));
  v.type("新");
  assert.equal(v.markdown, "| 指标 | 发布日 |\n| --- | --- |\n| CPI | 前9 日 |\n| | 新 |");
});

test("加列、删行、对齐一整列", () => {
  const v = openAt(TABLE, "CPI");
  assert.ok(v.run(addColumnAfter));
  assert.ok(v.run(alignColumn("right")));
  assert.equal(v.markdown, "| 指标 | | 发布日 |\n| ---: | --- | --- |\n| CPI | | 9 日 |");
  assert.ok(v.run(alignColumn("center")));
  assert.ok(v.run(deleteRow));
  assert.equal(v.markdown, "| 指标 | | 发布日 |\n| :---: | --- | --- |");
});

test("格子里的竖线转义，硬换行变成空格", () => {
  const v = openAt(TABLE, "CPI");
  v.type("a|b ");
  assert.equal(v.markdown, "| 指标 | 发布日 |\n| --- | --- |\n| a\\|b CPI | 9 日 |");
  assert.ok(toDoc(v.markdown).eq(v.state.doc));
});
