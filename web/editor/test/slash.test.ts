// 斜杠菜单（docs/editor.md E2）：什么时候打开、筛选、上下键、选了以后换块、关掉。
import assert from "node:assert/strict";
import { test } from "node:test";

import { editPlugins } from "../src/commands.ts";
import { filterSlash, slashPlugin, slashState } from "../src/slash.ts";
import { open } from "./fake-view.ts";

const withSlash = (md: string) => open(md, [slashPlugin(), ...editPlugins()]);

test("筛选：中文名、英文、拼音首字母、记号", () => {
  const ids = (q: string) => filterSlash(q).map((it) => it.id);
  assert.equal(filterSlash("").length, 14);
  assert.deepEqual(ids("tp"), ["image"]);
  assert.deepEqual(ids("附件"), ["file"]);
  assert.deepEqual(ids("标题"), ["h3", "h4", "h5", "h6"]);
  assert.deepEqual(ids("h4"), ["h4"]);
  assert.deepEqual(ids("db"), ["task"]);
  assert.deepEqual(ids("todo"), ["task"]);
  assert.deepEqual(ids("代码"), ["code"]);
  assert.deepEqual(ids("---"), ["hr"]);
  assert.deepEqual(ids("没有这个"), []);
});

test("行首、空格后打 / 打开菜单；字后面、代码块里不打开", () => {
  const v = withSlash("一段 |后面");
  v.type("/");
  assert.equal(slashState(v.state).active, true);
  const w = withSlash("网址|");
  w.type("/");
  assert.equal(slashState(w.state).active, false);
  const c = withSlash("```\n|\n```");
  c.type("/");
  assert.equal(slashState(c.state).active, false);
});

test("打字筛选，回车选第一个：段落换成三级标题，/… 删掉", () => {
  const v = withSlash("|");
  v.type("/标题");
  assert.equal(slashState(v.state).query, "标题");
  assert.ok(v.key("Enter"));
  assert.equal(slashState(v.state).active, false);
  v.type("口径");
  assert.equal(v.markdown, "### 口径");
});

test("上下键换选中的，到头绕回来", () => {
  const v = withSlash("|");
  v.type("/标题");
  v.key("ArrowDown");
  v.key("ArrowDown");
  assert.equal(slashState(v.state).index, 2);
  v.key("ArrowUp");
  v.key("ArrowUp");
  v.key("ArrowUp");
  assert.equal(slashState(v.state).index, 3);
  v.key("Enter");
  v.type("六级");
  assert.equal(v.markdown, "###### 六级");
});

test("几种块：待办、有序列表、引用、代码块、分隔线", () => {
  const cases: [string, string, string][] = [
    ["db", "要做的", "- [ ] 要做的"],
    ["ol", "第一", "1. 第一"],
    ["yy", "引的", "> 引的"],
    ["code", "x = 1", "```\nx = 1\n```"],
  ];
  for (const [q, text, md] of cases) {
    const v = withSlash("|");
    v.type(`/${q}`);
    v.key("Enter");
    v.type(text);
    assert.equal(v.markdown, md, q);
  }
  // 段落里有字时打 /fgx：分隔线放在这一段后面，光标在下面的新段落。
  const w = withSlash("上面 |再说");
  w.type("/fgx");
  w.key("Enter");
  w.type("下面");
  assert.equal(w.markdown, "上面 再说\n\n---\n\n下面");
});

test("Esc 关掉，打的字留着；没有匹配的、打了空格也关掉", () => {
  const v = withSlash("|");
  v.type("/h3");
  v.key("Escape");
  assert.equal(slashState(v.state).active, false);
  assert.equal(v.markdown, "/h3");
  // 关着的时候回车照常换行。
  const w = withSlash("|");
  w.type("/没有这个");
  assert.equal(slashState(w.state).active, false);
  const x = withSlash("|");
  x.type("/h3 ");
  assert.equal(slashState(x.state).active, false);
  assert.equal(x.markdown, "/h3 ");
});
