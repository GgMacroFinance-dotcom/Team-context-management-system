// 多人同时改一条（docs/editor.md E5）：编辑器接上服务端的房间（/collab/{条目 id}，WebSocket）。
//
// - 正文放在一份 Yjs 文档里（XmlFragment `prosemirror`），y-prosemirror 把它和编辑器绑在一起；标题、标签、复核日期
//   放在同一份文档的 Map `meta` 里。别人的改动、光标（awareness）经服务端转过来。
// - 连上以后先发 `hello`（带令牌）。服务端回 `joined`：
//   - `seed` 为真时房间是空的，由我播种：把现在的正文读成块写进 Yjs，写好属性，发 `seeded`；
//   - 否则等服务端把内容同步过来（`ready` 以后）再打开编辑器。
// - 不用点保存：服务端停手几秒问要 Markdown（`save`），从 Yjs 文档转出来回 `content`，带上状态向量；
//   写好了大家都收到 `saved`。点“改完了”是让服务端马上写（`flush`）。
// - 撤销、重做只撤自己的（y-prosemirror 的 undo 插件），不撤别人的。
//
// 转 Markdown、播种这两步不碰网络，在 Node 里测（test/collab.test.ts）；连服务端的在 scripts/collab-walk.js 里测。

import { EditorState } from "prosemirror-state";
import { EditorView } from "prosemirror-view";
import * as decoding from "lib0/decoding";
import * as encoding from "lib0/encoding";
import { initProseMirrorDoc, prosemirrorToYXmlFragment, yCursorPlugin, ySyncPlugin, yUndoPlugin, yXmlFragmentToProseMirrorRootNode } from "y-prosemirror";
import * as awarenessProtocol from "y-protocols/awareness";
import * as syncProtocol from "y-protocols/sync";
import * as Y from "yjs";

import { type Assets, assetsPlugin } from "./assets.ts";
import { editPlugins } from "./commands.ts";
import { type Mentions, mentionPlugin } from "./mention.ts";
import { slashPlugin } from "./slash.ts";
import { tablePlugins } from "./table.ts";
import { toDoc, toMarkdown } from "./markdown.ts";
import { schema } from "./schema.ts";
import { clipboardPlugin, taskClick } from "./edit.ts";

/** 一条的属性（边栏里改的）。 */
export interface Meta {
  title: string;
  tags: string[];
  /** 空字符串是不用复核。 */
  review_by: string;
}

/** 房间现在怎么样（审核页拿来写状态）。 */
export type CollabStatus =
  | { state: "connecting" }
  /** 等别人把内容播好。 */
  | { state: "waiting"; editors: string[] }
  /** 可以改了。`editors` 是进来时房间里已经有的人。 */
  | { state: "live"; revision: number; editors: string[] }
  | { state: "saved"; revision: number; commit: string | null; by: string }
  /** 房间外面先改了（推送、批准提议、别处改单条），不再自动写。 */
  | { state: "stale"; current: number | null }
  /** 写提交出了错，过一会儿再试。 */
  | { state: "error"; message: string }
  /** 连接断了，`code`、`reason` 是关闭的原因码和说明。 */
  | { state: "closed"; code: number; reason: string };

export interface CollabOptions {
  /** WebSocket 地址，`ws(s)://<主机>/collab/<条目 id>`。 */
  url: string;
  /** 审核的人的令牌（连上以后第一条消息发）。 */
  token: string;
  /** 别人看到的我：名字、光标的颜色。 */
  user: { name: string; color: string };
  assets?: Assets;
  mentions?: Mentions;
  onStatus?: (s: CollabStatus) => void;
  /** 属性变了（别人改的，或者播种时写好的）。 */
  onMeta?: (m: Meta) => void;
  /** 房间里另外还有谁（看 awareness，进来、走了都会调）。 */
  onPeople?: (names: string[]) => void;
}

export interface Collab {
  /** 改自己这边的属性，别人马上看得到。 */
  setMeta(m: Partial<Meta>): void;
  meta(): Meta;
  /** 打开以后（或者上一次写好以后）有没有改动还没写进去。 */
  pending(): boolean;
  /** 现在的正文（从 Yjs 文档转出来的规范写法）。 */
  markdown(): string;
  /** 让服务端马上写提交，不等停手。 */
  flush(): void;
  focus(): void;
  destroy(): void;
}

/** 消息种类（y-protocols）。 */
const MSG_SYNC = 0;
const MSG_AWARENESS = 1;
/** 别人那边来的改动的 origin（不再发回去）。 */
const REMOTE = Symbol("remote");

/** 正文放在 Yjs 文档里的哪儿。 */
export const FRAGMENT = "prosemirror";
const META = "meta";

/** 播种：把一条正文和属性写进空的 Yjs 文档（一个事务，发出去是一个改动）。 */
export function seed(ydoc: Y.Doc, markdown: string, meta: Meta) {
  const doc = toDoc(markdown);
  ydoc.transact(() => {
    prosemirrorToYXmlFragment(doc, ydoc.getXmlFragment(FRAGMENT));
    const m = ydoc.getMap(META);
    m.set("title", meta.title);
    m.set("tags", meta.tags);
    m.set("review_by", meta.review_by);
  });
}

/** Yjs 文档里的正文转成 Markdown（规范写法）。 */
export function fragmentMarkdown(ydoc: Y.Doc): string {
  return toMarkdown(yXmlFragmentToProseMirrorRootNode(ydoc.getXmlFragment(FRAGMENT), schema));
}

export function metaOf(ydoc: Y.Doc): Meta {
  const m = ydoc.getMap(META);
  const tags = m.get("tags");
  return {
    title: String(m.get("title") ?? ""),
    tags: Array.isArray(tags) ? tags.map(String) : [],
    review_by: String(m.get("review_by") ?? ""),
  };
}

/** 别人的光标：带名字的竖线。
 * - 颜色用 CSSOM 设（审核页的 CSP 不许 `style` 属性，y-prosemirror 默认的是写属性）。
 * - 里面不放字，名字用 CSS 的 `::after` 显示：放了字（y-prosemirror 默认的那样）的话，别人的光标在行尾时按 End，
 *   浏览器会把输入的位置放进光标里面的字里，打的字丢掉。 */
function cursorBuilder(user: { name: string; color: string }): HTMLElement {
  const color = /^#[0-9a-fA-F]{6}$/.test(user.color) ? user.color : "#888888";
  const cursor = document.createElement("span");
  cursor.className = "ProseMirror-yjs-cursor";
  cursor.style.setProperty("--cursor-color", color);
  cursor.dataset.name = user.name;
  return cursor;
}
/** 别人选中的字：只给类名，统一的淡色（装饰的属性会写成 `style`，CSP 不许）。 */
const selectionBuilder = () => ({ class: "ProseMirror-yjs-selection" });

const hex = (b: Uint8Array) => Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");

/** 在 `el` 里打开一条来和别人一起改。 */
export function collabBody(el: HTMLElement, options: CollabOptions): Collab {
  const status = options.onStatus ?? (() => {});
  const ydoc = new Y.Doc();
  const fragment = ydoc.getXmlFragment(FRAGMENT);
  const metaMap = ydoc.getMap(META);
  const awareness = new awarenessProtocol.Awareness(ydoc);
  awareness.setLocalStateField("user", options.user);
  let view: EditorView | null = null;
  let closed = false;

  const ws = new WebSocket(options.url);
  ws.binaryType = "arraybuffer";
  const send = (data: Uint8Array | string) => {
    if (ws.readyState === WebSocket.OPEN) ws.send(data as string | ArrayBufferView<ArrayBuffer>);
  };
  const json = (v: unknown) => send(JSON.stringify(v));

  // 自己这边的改动、光标发给服务端。
  ydoc.on("update", (update: Uint8Array, origin: unknown) => {
    if (origin === REMOTE) return;
    const e = encoding.createEncoder();
    encoding.writeVarUint(e, MSG_SYNC);
    syncProtocol.writeUpdate(e, update);
    send(encoding.toUint8Array(e));
  });
  awareness.on("update", ({ added, updated, removed }: { added: number[]; updated: number[]; removed: number[] }, origin: unknown) => {
    if (origin === REMOTE) return;
    const e = encoding.createEncoder();
    encoding.writeVarUint(e, MSG_AWARENESS);
    encoding.writeVarUint8Array(e, awarenessProtocol.encodeAwarenessUpdate(awareness, [...added, ...updated, ...removed]));
    send(encoding.toUint8Array(e));
  });
  metaMap.observe((_e, tr) => {
    if (!tr.local) options.onMeta?.(metaOf(ydoc));
  });
  // 打开以后谁改了都算（播种、同步过来的不算）。
  let pending = false;
  ydoc.on("update", () => {
    if (view) pending = true;
  });
  awareness.on("change", () => {
    const names: string[] = [];
    awareness.getStates().forEach((s, client) => {
      const n = (s as { user?: { name?: unknown } }).user?.name;
      if (client !== ydoc.clientID && typeof n === "string") names.push(n);
    });
    options.onPeople?.(names);
  });

  let revision = 0;
  let editors: string[] = [];
  function open() {
    if (view || closed) return;
    const { doc, mapping } = initProseMirrorDoc(fragment, schema);
    view = new EditorView(el, {
      state: EditorState.create({
        doc,
        plugins: [
          ySyncPlugin(fragment, { mapping }),
          yCursorPlugin(awareness, { cursorBuilder, selectionBuilder }),
          yUndoPlugin(),
          assetsPlugin(options.assets ?? null),
          mentionPlugin(options.mentions ?? null),
          slashPlugin(),
          ...tablePlugins(),
          ...editPlugins({ collab: true }),
          taskClick,
          clipboardPlugin,
        ],
      }),
      attributes: { class: "tcms-body editing collab", spellcheck: "false" },
    });
    options.onMeta?.(metaOf(ydoc));
    status({ state: "live", revision, editors });
  }

  ws.onopen = () => json({ type: "hello", token: options.token });
  ws.onmessage = (ev) => {
    if (typeof ev.data === "string") return control(JSON.parse(ev.data));
    const d = decoding.createDecoder(new Uint8Array(ev.data as ArrayBuffer));
    while (decoding.hasContent(d)) {
      const kind = decoding.readVarUint(d);
      if (kind === MSG_SYNC) {
        const e = encoding.createEncoder();
        encoding.writeVarUint(e, MSG_SYNC);
        const t = syncProtocol.readSyncMessage(d, e, ydoc, REMOTE);
        if (encoding.length(e) > 1) send(encoding.toUint8Array(e));
        // 收到了服务端的整份内容：可以打开了（还在等播种时，等 ready）。
        if (t === syncProtocol.messageYjsSyncStep2) {
          synced = true;
          if (ready) open();
        }
      } else if (kind === MSG_AWARENESS) {
        awarenessProtocol.applyAwarenessUpdate(awareness, decoding.readVarUint8Array(d), REMOTE);
      } else {
        return;
      }
    }
  };
  ws.onclose = (ev) => {
    if (closed) return;
    closed = true;
    view?.setProps({ editable: () => false });
    status({ state: "closed", code: ev.code, reason: ev.reason });
  };

  let ready = false;
  let synced = false;
  function control(m: Record<string, unknown>) {
    switch (m.type) {
      case "joined": {
        revision = Number(m.revision);
        editors = (m.editors as string[]) ?? [];
        ready = Boolean(m.ready);
        if (m.seed) {
          seed(ydoc, String(m.body ?? ""), {
            title: String(m.title ?? ""),
            tags: (m.tags as string[]) ?? [],
            review_by: String(m.review_by ?? ""),
          });
          json({ type: "seeded" });
          ready = true;
          open();
        } else if (!ready) {
          status({ state: "waiting", editors });
        }
        break;
      }
      case "ready":
        ready = true;
        // 播完以后服务端先发内容、再发 ready。
        if (synced) open();
        break;
      case "save":
        json({ type: "content", sv: hex(Y.encodeStateVector(ydoc)), body: fragmentMarkdown(ydoc), ...metaOf(ydoc) });
        break;
      case "saved":
        revision = Number(m.revision);
        pending = false;
        status({ state: "saved", revision, commit: (m.commit as string) ?? null, by: String(m.by ?? "") });
        break;
      case "stale":
        // 不再写进去了：编辑器也不让打字，免得以为还在存。
        view?.setProps({ editable: () => false });
        status({ state: "stale", current: (m.current as number | null) ?? null });
        break;
      case "error":
        status({ state: "error", message: String(m.message ?? "") });
        break;
    }
  }

  status({ state: "connecting" });
  return {
    setMeta(m) {
      ydoc.transact(() => {
        for (const [k, v] of Object.entries(m)) metaMap.set(k, v);
      });
    },
    meta: () => metaOf(ydoc),
    pending: () => pending,
    markdown: () => fragmentMarkdown(ydoc),
    flush: () => json({ type: "flush" }),
    focus: () => view?.focus(),
    destroy() {
      if (closed && !view) return;
      closed = true;
      // 先拆编辑器：y-prosemirror 的插件拆的时候不再听文档、光标的变化，免得下面几步还去更新拆掉的编辑器。
      view?.destroy();
      view = null;
      awareness.setLocalState(null);
      ws.close(1000);
      awareness.destroy();
      ydoc.destroy();
    },
  };
}
