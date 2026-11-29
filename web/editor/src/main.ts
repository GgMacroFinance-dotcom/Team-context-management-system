// 打进审核页的入口（docs/editor.md 第 4 节）：esbuild 把它和依赖打成 crates/tcms-review/assets/editor/editor.js，
// 网页上是全局的 `tcmsEditor`：`showBody` 只读显示一条正文，`editBody` 打开来改（E1）。
// 图片、附件（E3）：两个都可以给 `Assets`（这一条在哪个文件、怎么带令牌取和传），见 assets.ts。

import { EditorState } from "prosemirror-state";
import { EditorView } from "prosemirror-view";

import { type Assets, assetsPlugin } from "./assets.ts";
import { UnsupportedError, toDoc } from "./markdown.ts";

export interface Shown {
  /** 显示成块了没有。 */
  ok: boolean;
  /** 显示不了时，正文里还表示不了的写法（HTML）。 */
  unsupported: string[];
  destroy(): void;
}

/**
 * 在 `el` 里把一条的正文显示成只读的块。表示不了的正文不碰 `el`，返回 `ok: false`。
 * `assets` 是取图片、附件用的（审核页给，带令牌），不给时图片只写出地址。
 */
export function showBody(el: HTMLElement, markdown: string, assets?: Assets): Shown {
  let doc;
  try {
    doc = toDoc(markdown);
  } catch (e) {
    if (e instanceof UnsupportedError) return { ok: false, unsupported: e.what, destroy() {} };
    throw e;
  }
  const view = new EditorView(el, {
    state: EditorState.create({ doc, plugins: [assetsPlugin(assets ?? null)] }),
    editable: () => false,
    attributes: { class: "tcms-body" },
  });
  return { ok: true, unsupported: [], destroy: () => view.destroy() };
}

export { editBody } from "./edit.ts";
export type { CannotEdit, EditOptions, Editing } from "./edit.ts";
export type { Assets, Uploaded } from "./assets.ts";
