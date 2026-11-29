// 表格的编辑（docs/editor.md E3）：插入表格、格子之间跳、加删行列、列的对齐，光标在表格里时上面浮一条小工具栏。
//
// 用 prosemirror-tables（MIT）管格子的选择和行列的增删；不用它的拖动改列宽（要写 `style`，审核页的 CSP 不许，
// GFM 的表格也存不了列宽），也不给合并格子（GFM 表示不了）。
// - Tab、Shift-Tab：到下一格、上一格；在最后一格按 Tab 加一行。
// - 回车：到下一行的同一列，最后一行时加一行。格子里只有一行字（GFM 的格子不能换行）。

import { chainCommands } from "prosemirror-commands";
import { keymap } from "prosemirror-keymap";
import type { Node, NodeType } from "prosemirror-model";
import { Plugin, TextSelection } from "prosemirror-state";
import type { Command, EditorState, Transaction } from "prosemirror-state";
import {
  addColumnAfter,
  addColumnBefore,
  addRowAfter,
  addRowBefore,
  deleteColumn,
  deleteRow,
  deleteTable,
  goToNextCell,
  isInTable,
  selectedRect,
  tableEditing,
} from "prosemirror-tables";
import type { EditorView } from "prosemirror-view";

import { type Align, schema } from "./schema.ts";

const nodes = schema.nodes;

/** 一张新表：表头一行、两行空的，两列。 */
export function newTable(rows = 3, cols = 2): Node {
  const cell = (type: NodeType) => type.createAndFill()!;
  const row = (type: NodeType) => nodes.table_row.create(null, Array.from({ length: cols }, () => cell(type)));
  return nodes.table.create(null, [
    row(nodes.table_header),
    ...Array.from({ length: rows - 1 }, () => row(nodes.table_cell)),
  ]);
}

/** 插入一张表，光标放在第一格。在空段落里时换掉这一段，不然插在这一段后面。表格里、代码块里不插。 */
export const insertTable: Command = (state, dispatch) => {
  const { $from } = state.selection;
  if ($from.parent.type.spec.code || isInTable(state)) return false;
  if (dispatch) {
    const empty = $from.parent.type === nodes.paragraph && $from.parent.content.size === 0;
    const at = empty ? $from.before() : $from.after();
    const tr = state.tr.replaceWith(at, empty ? $from.after() : at, newTable());
    // 表格 → 行 → 格 → 段落 → 字。
    dispatch(tr.setSelection(TextSelection.create(tr.doc, at + 4)).scrollIntoView());
  }
  return true;
};

/** 第 `row` 行、第 `col` 列那一格里，字开始的位置（格 → 段落 → 字）。 */
function inCell(state: EditorState, row: number, col: number): number {
  const r = selectedRect(state);
  return r.tableStart + r.map.positionAt(row, col, r.table) + 2;
}

/** 在下面加一行，光标放到新行第 `col` 列。 */
function addRowAndGo(state: EditorState, dispatch: ((tr: Transaction) => void) | undefined, col: number): boolean {
  const row = selectedRect(state).bottom;
  return addRowAfter(state, (tr) => {
    const pos = inCell(state.apply(tr), row, col);
    dispatch?.(tr.setSelection(TextSelection.create(tr.doc, pos)).scrollIntoView());
  });
}

/** 在最后一格按 Tab：加一行，到新行的第一格。 */
const addRowAtEnd: Command = (state, dispatch) => {
  if (!isInTable(state)) return false;
  const rect = selectedRect(state);
  if (rect.bottom !== rect.map.height || rect.right !== rect.map.width) return false;
  return addRowAndGo(state, dispatch, 0);
};

/** 回车：到下一行的同一列，最后一行时加一行。 */
const nextRow: Command = (state, dispatch) => {
  if (!isInTable(state)) return false;
  const rect = selectedRect(state);
  if (rect.bottom === rect.map.height) return addRowAndGo(state, dispatch, rect.left);
  dispatch?.(state.tr.setSelection(TextSelection.create(state.doc, inCell(state, rect.bottom, rect.left))).scrollIntoView());
  return true;
};

/** 这一列（选了几列就是几列）的对齐。 */
export function alignColumn(align: Align): Command {
  return (state, dispatch) => {
    if (!isInTable(state)) return false;
    if (dispatch) {
      const rect = selectedRect(state);
      const tr = state.tr;
      const done = new Set<number>();
      for (let col = rect.left; col < rect.right; col++) {
        for (let row = 0; row < rect.map.height; row++) {
          const pos = rect.map.map[row * rect.map.width + col];
          if (done.has(pos)) continue;
          done.add(pos);
          const cell = rect.table.nodeAt(pos)!;
          tr.setNodeMarkup(rect.tableStart + pos, null, { ...cell.attrs, align });
        }
      }
      dispatch(tr);
    }
    return true;
  };
}

interface MenuItem {
  label: string;
  title: string;
  command: Command;
}

const MENU: MenuItem[] = [
  { label: "↑ 加行", title: "在上面加一行", command: addRowBefore },
  { label: "↓ 加行", title: "在下面加一行", command: addRowAfter },
  { label: "← 加列", title: "在左边加一列", command: addColumnBefore },
  { label: "→ 加列", title: "在右边加一列", command: addColumnAfter },
  { label: "删行", title: "删掉这一行", command: deleteRow },
  { label: "删列", title: "删掉这一列", command: deleteColumn },
  { label: "靠左", title: "这一列靠左", command: alignColumn("left") },
  { label: "居中", title: "这一列居中", command: alignColumn("center") },
  { label: "靠右", title: "这一列靠右", command: alignColumn("right") },
  { label: "删表", title: "删掉整张表", command: deleteTable },
];

/** 光标在表格里时，表格上面浮一条工具栏。位置用 CSSOM 设（CSP 不许 `style` 属性）。 */
class TableMenu {
  private readonly view: EditorView;
  private readonly dom: HTMLElement;

  constructor(view: EditorView) {
    this.view = view;
    this.dom = document.createElement("div");
    this.dom.className = "table-menu";
    this.dom.setAttribute("role", "toolbar");
    this.dom.setAttribute("aria-label", "表格");
    this.dom.hidden = true;
    for (const it of MENU) {
      const b = document.createElement("button");
      b.type = "button";
      b.textContent = it.label;
      b.title = it.title;
      b.setAttribute("aria-label", it.title);
      // 按下时不让编辑器失去焦点。
      b.addEventListener("mousedown", (ev) => {
        ev.preventDefault();
        it.command(this.view.state, this.view.dispatch);
        this.view.focus();
      });
      this.dom.append(b);
    }
    document.body.append(this.dom);
    this.update();
  }

  update() {
    const { state } = this.view;
    if (!this.view.editable || !isInTable(state)) {
      this.dom.hidden = true;
      return;
    }
    const rect = selectedRect(state);
    const table = this.view.nodeDOM(rect.tableStart - 1);
    if (!(table instanceof HTMLElement)) {
      this.dom.hidden = true;
      return;
    }
    const box = table.getBoundingClientRect();
    this.dom.style.left = `${box.left + window.scrollX}px`;
    this.dom.style.top = `${box.top + window.scrollY - 4}px`;
    for (const [i, b] of [...this.dom.querySelectorAll("button")].entries()) {
      b.disabled = !MENU[i].command(state);
    }
    this.dom.hidden = false;
  }

  destroy() {
    this.dom.remove();
  }
}

/** 编辑表格用的插件：格子的选择、键、工具栏。放在别的键之前（Tab 在表格里是跳格，不是列表缩进）。 */
export function tablePlugins(): Plugin[] {
  return [
    keymap({
      Tab: chainCommands(goToNextCell(1), addRowAtEnd),
      "Shift-Tab": goToNextCell(-1),
      Enter: nextRow,
      "Shift-Enter": nextRow,
    }),
    tableEditing(),
    new Plugin({ view: (view) => new TableMenu(view) }),
  ];
}
