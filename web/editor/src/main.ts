// 打进审核页的入口（docs/editor.md 第 4 节）：esbuild 把它和依赖打成 crates/tcms-review/assets/editor/editor.js，
// 网页上是全局的 `tcmsEditor`：`showBody` 只读显示一条正文，`editBody` 打开来改（E1）。

import { EditorState } from "prosemirror-state";
import { EditorView } from "prosemirror-view";

import { UnsupportedError, toDoc } from "./markdown.ts";

export interface Shown {
  /** 显示成块了没有。 */
  ok: boolean;
  /** 显示不了时，正文里第一版表示不了的写法（表格、图片、HTML）。 */
  unsupported: string[];
  destroy(): void;
}

/** 在 `el` 里把一条的正文显示成只读的块。表示不了的正文不碰 `el`，返回 `ok: false`。 */
export function showBody(el: HTMLElement, markdown: string): Shown {
  let doc;
  try {
    doc = toDoc(markdown);
  } catch (e) {
    if (e instanceof UnsupportedError) return { ok: false, unsupported: e.what, destroy() {} };
    throw e;
  }
  const view = new EditorView(el, {
    state: EditorState.create({ doc }),
    editable: () => false,
    attributes: { class: "tcms-body" },
  });
  return { ok: true, unsupported: [], destroy: () => view.destroy() };
}

export { editBody } from "./edit.ts";
export type { CannotEdit, EditOptions, Editing } from "./edit.ts";
