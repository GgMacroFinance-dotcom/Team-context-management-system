// 图片和附件（docs/editor.md E3）：地址怎么算、上传好以后插在哪、斜杠菜单什么时候有图片和附件。
// 取回来显示、挑文件、粘贴拖进来要浏览器，在 scripts/editor-walk.js 里测。
import assert from "node:assert/strict";
import { test } from "node:test";

import { TextSelection } from "prosemirror-state";

import { type Assets, assetsPlugin, downloadName, droppedFiles, insertUploaded, relativeTo, resolveAsset } from "../src/assets.ts";
import { editPlugins } from "../src/commands.ts";
import { filterSlash, slashPlugin, slashState } from "../src/slash.ts";
import { tablePlugins } from "../src/table.ts";
import { open } from "./fake-view.ts";

const FILE = "role-macro/口径.md";
const assets = (upload = true): Assets => ({
  file: FILE,
  fetch: () => Promise.reject(new Error("不取")),
  upload: upload ? () => Promise.reject(new Error("不传")) : undefined,
});
const plugins = (a: Assets | null = assets()) => [assetsPlugin(a), slashPlugin(), ...tablePlugins(), ...editPlugins()];
const PNG = { path: "assets/0123456789ab-走势.png", name: "走势.png", image: true };
const PDF = { path: "assets/0123456789ab-季度报告.pdf", name: "季度报告.pdf", image: false };

test("正文里的地址 → 仓库里的附件", () => {
  assert.equal(resolveAsset(FILE, "../assets/0123456789ab-a.png"), "assets/0123456789ab-a.png");
  assert.equal(resolveAsset(FILE, "/assets/a.png"), "assets/a.png");
  assert.equal(resolveAsset("role-macro/子目录/x.md", "../../assets/a.png"), "assets/a.png");
  // 转义过的中文也认。
  assert.equal(resolveAsset(FILE, "../assets/%E8%B5%B0.png"), "assets/走.png");
  assert.equal(resolveAsset(FILE, "../assets/a.png?x=1#y"), "assets/a.png");
  for (const no of ["https://example.com/a.png", "//example.com/a.png", "data:image/png;base64,AA", "a.png", "../../assets/a.png", "../assets/sub/a.png", "../org/x.md"]) {
    assert.equal(resolveAsset(FILE, no), null, no);
  }
});

test("仓库里的路径 → 相对这个文件的地址；下载时的名字", () => {
  assert.equal(relativeTo(FILE, PNG.path), "../assets/0123456789ab-走势.png");
  assert.equal(relativeTo("role-macro/子目录/x.md", PNG.path), "../../assets/0123456789ab-走势.png");
  assert.equal(downloadName(PDF.path), "季度报告.pdf");
  assert.equal(downloadName("assets/没有哈希.pdf"), "没有哈希.pdf");
});

test("插图片：空段落里就用这一段，不然单独一段放在后面", () => {
  const v = open("|", plugins());
  insertUploaded(v, PNG, true);
  assert.equal(v.markdown, "![走势](../assets/0123456789ab-走势.png)");
  const w = open("前面一段|，后面", plugins());
  insertUploaded(w, PNG, true);
  assert.equal(w.markdown, "前面一段，后面\n\n![走势](../assets/0123456789ab-走势.png)");
  // 光标在图片后面，接着打字。
  w.type("说明");
  assert.equal(w.markdown, "前面一段，后面\n\n![走势](../assets/0123456789ab-走势.png)说明");
});

test("插附件：光标处一个链接，接着打的字不带链接", () => {
  const v = open("见|。", plugins());
  insertUploaded(v, PDF, false);
  v.type("第 3 页");
  assert.equal(v.markdown, "见[季度报告.pdf](../assets/0123456789ab-季度报告.pdf)第 3 页。");
  // 代码块里放不了链接：放在代码块后面。
  const c = open("```\ncode|\n```", plugins());
  insertUploaded(c, PDF, false);
  assert.equal(c.markdown, "```\ncode\n```\n\n[季度报告.pdf](../assets/0123456789ab-季度报告.pdf)");
});

test("表格的格子里插图片：插在格子里", () => {
  const v = open("| a |\n| --- |\n| 格子 |", plugins());
  let at = -1;
  v.state.doc.descendants((n, p) => {
    if (n.isText && n.text === "格子") at = p + 2;
  });
  v.dispatch(v.state.tr.setSelection(TextSelection.create(v.state.doc, at)));
  insertUploaded(v, PNG, true);
  assert.equal(v.markdown, "| a |\n| --- |\n| 格子![走势](../assets/0123456789ab-走势.png) |");
});

test("斜杠菜单：能上传时才有图片、附件", () => {
  const ids = (a: Assets | null) => {
    const v = open("|", plugins(a));
    return filterSlash("", v.state).map((it) => it.id);
  };
  assert.ok(ids(assets()).includes("image") && ids(assets()).includes("file"));
  assert.ok(!ids(assets(false)).includes("image"));
  assert.ok(!ids(null).includes("file"));
  const v = open("|", plugins(assets(false)));
  v.type("/tp");
  assert.equal(slashState(v.state).active, false);
});

test("剪贴板里的文件：同时有字（不只是文件名）时照字粘贴", () => {
  const file = { name: "a.png" } as File;
  const data = (files: File[], text: string) => ({ files, getData: () => text }) as unknown as DataTransfer;
  assert.equal(droppedFiles(data([file], "")).length, 1);
  assert.equal(droppedFiles(data([file], "a.png")).length, 1);
  assert.equal(droppedFiles(data([file], "一段字")).length, 0);
  assert.equal(droppedFiles(data([], "")).length, 0);
  assert.equal(droppedFiles(null).length, 0);
});
