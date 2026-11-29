// 条目正文的块和行内样式（docs/editor.md 第 2 节）。
//
// 正文里不能有一级、二级标题（二级标题会切出新条目），所以标题只有三到六级。
// 待办是列表项上的 `checked`：null 是普通列表项，true、false 是勾了、没勾的待办。
// 表格（E3）：GFM 的表格，第一行是表头，每一格是一段行内的字（不能有块），每一列可以靠左、居中、靠右。
// 对齐写在格子的 `align` 上（表头那一格的为准），显示用 `data-align` 属性加 CSS：审核页的 CSP 不许 `style` 属性。
// 图片（E3）：Markdown 的 `![说明](地址)`，行内的块。上传的图片和附件放在上下文仓库的 `assets/` 下面，正文里写
// 相对这个文件的路径（见 assets.ts）。网页里粘进来的图片只认网址，`data:`、`blob:` 的不要（会把整张图写进正文）。
// 正文里有 HTML 时，编辑器把这一条当只读（见 markdown.ts 的 unsupported）。

import { Schema } from "prosemirror-model";
import { tableNodes } from "prosemirror-tables";

/** 列的对齐：null 是没写（`---`）。 */
export type Align = "left" | "center" | "right" | null;

const table = tableNodes({
  tableGroup: "block",
  cellContent: "paragraph",
  cellAttributes: {
    align: {
      default: null,
      getFromDOM: (dom) => {
        const a = dom.getAttribute("data-align") ?? dom.style.textAlign;
        return a === "left" || a === "center" || a === "right" ? a : null;
      },
      setDOMAttr: (value, attrs) => {
        if (value) attrs["data-align"] = value;
      },
    },
  },
});

export const MIN_HEADING = 3;
export const MAX_HEADING = 6;

export const schema = new Schema({
  nodes: {
    doc: { content: "block+" },

    paragraph: {
      content: "inline*",
      group: "block",
      parseDOM: [{ tag: "p" }],
      toDOM: () => ["p", 0],
    },

    heading: {
      attrs: { level: { default: MIN_HEADING } },
      content: "inline*",
      group: "block",
      defining: true,
      parseDOM: [3, 4, 5, 6].map((level) => ({ tag: `h${level}`, attrs: { level } })),
      toDOM: (node) => [`h${node.attrs.level}`, 0],
    },

    blockquote: {
      content: "block+",
      group: "block",
      defining: true,
      parseDOM: [{ tag: "blockquote" }],
      toDOM: () => ["blockquote", 0],
    },

    code_block: {
      attrs: { params: { default: "" } },
      content: "text*",
      marks: "",
      group: "block",
      code: true,
      defining: true,
      parseDOM: [{ tag: "pre", preserveWhitespace: "full" }],
      toDOM: (node) => [
        "pre",
        node.attrs.params ? { "data-params": node.attrs.params } : {},
        ["code", 0],
      ],
    },

    horizontal_rule: {
      group: "block",
      parseDOM: [{ tag: "hr" }],
      toDOM: () => ["hr"],
    },

    bullet_list: {
      attrs: { tight: { default: true } },
      content: "list_item+",
      group: "block",
      parseDOM: [{ tag: "ul" }],
      toDOM: () => ["ul", 0],
    },

    ordered_list: {
      attrs: { order: { default: 1 }, tight: { default: true } },
      content: "list_item+",
      group: "block",
      parseDOM: [
        {
          tag: "ol",
          getAttrs: (dom) => ({ order: Number((dom as HTMLElement).getAttribute("start") ?? 1) }),
        },
      ],
      toDOM: (node) => ["ol", node.attrs.order === 1 ? {} : { start: node.attrs.order }, 0],
    },

    list_item: {
      attrs: { checked: { default: null } },
      content: "block+",
      defining: true,
      parseDOM: [{ tag: "li" }],
      toDOM: (node) =>
        node.attrs.checked === null
          ? ["li", 0]
          : ["li", { "data-checked": String(node.attrs.checked) }, 0],
    },

    table: table.table,
    table_row: table.table_row,
    table_header: table.table_header,
    table_cell: table.table_cell,

    text: { group: "inline" },

    image: {
      inline: true,
      attrs: { src: {}, alt: { default: null }, title: { default: null } },
      group: "inline",
      draggable: true,
      parseDOM: [
        {
          tag: "img[src]",
          getAttrs: (dom) => {
            const src = (dom as HTMLElement).getAttribute("src") ?? "";
            if (/^(?:data|blob):/i.test(src)) return false;
            return { src, alt: (dom as HTMLElement).getAttribute("alt"), title: (dom as HTMLElement).getAttribute("title") };
          },
        },
      ],
      toDOM: (node) => ["img", { src: node.attrs.src, alt: node.attrs.alt, title: node.attrs.title }],
    },

    hard_break: {
      inline: true,
      group: "inline",
      selectable: false,
      parseDOM: [{ tag: "br" }],
      toDOM: () => ["br"],
    },
  },

  marks: {
    em: {
      parseDOM: [{ tag: "i" }, { tag: "em" }],
      toDOM: () => ["em"],
    },
    strong: {
      parseDOM: [{ tag: "b" }, { tag: "strong" }],
      toDOM: () => ["strong"],
    },
    strike: {
      parseDOM: [{ tag: "s" }, { tag: "del" }],
      toDOM: () => ["s"],
    },
    link: {
      attrs: { href: {}, title: { default: null } },
      inclusive: false,
      parseDOM: [
        {
          tag: "a[href]",
          getAttrs: (dom) => ({
            href: (dom as HTMLElement).getAttribute("href"),
            title: (dom as HTMLElement).getAttribute("title"),
          }),
        },
      ],
      // 提到别的条目（`ctx://item/<id>`，见 mention.ts）多一个 class，样子和普通链接不一样。
      toDOM: (mark) => [
        "a",
        String(mark.attrs.href).startsWith("ctx://item/")
          ? { href: mark.attrs.href, title: mark.attrs.title, class: "mention" }
          : { href: mark.attrs.href, title: mark.attrs.title },
      ],
    },
    code: {
      parseDOM: [{ tag: "code" }],
      toDOM: () => ["code"],
    },
  },
});
