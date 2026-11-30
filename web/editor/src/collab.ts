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
// - 断线了编辑器照样能打字，过一会儿自动重连（`joined` 里的 `epoch` 是房间里那份文档的“代”）：
//   - 同一代：手里这份接着同步，断线期间改的补上去；
//   - 房间空了要播种、手里这份又是从同一版改出来的：整份发过去当种子；
//   - 别的情况（房间外面改了、丢掉了房间里的）：换一份新的，断线期间改的没接上时交给 `onLost`。
// - 房间外面先改了（`stale`）：先不写，接着能改；`overwrite` 看过现在的版本、用房间里的覆盖，`discard` 丢掉房间里的。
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
import { blockHandles } from "./blocks.ts";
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
  /** 类型：`rule`、`fact` 等。 */
  kind: string;
  /** 负责人，空字符串是不写。 */
  owner: string;
}

/** 房间现在怎么样（审核页拿来写状态）。 */
export type CollabStatus =
  | { state: "connecting" }
  /** 等别人把内容播好。 */
  | { state: "waiting"; editors: string[] }
  /** 可以改了。`editors` 是进来时房间里已经有的人。 */
  | { state: "live"; revision: number; editors: string[] }
  | { state: "saved"; revision: number; commit: string | null; by: string }
  /** 房间外面先改了（推送、批准提议、别处改单条），先不写。`gone` 是这一条不生效了。 */
  | { state: "stale"; current: number | null; gone: boolean }
  /** 连接断了，正在重连（编辑器照样能打字）。 */
  | { state: "reconnecting"; attempt: number; reason: string }
  /** 写提交出了错，过一会儿再试。 */
  | { state: "error"; message: string }
  /** 连不上了，不再重连（令牌不对、没有这一条、消息不对）。`code`、`reason` 是关闭的原因码和说明。 */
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
  /** 重连以后换了一份文档，手里那份改了的没接上：给出那份的正文，让人复制。 */
  onLost?: (markdown: string) => void;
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
  /** 房间外面先改了以后：看过现在的第 `revision` 版，用房间里的接着写。 */
  overwrite(revision: number): void;
  /** 房间外面先改了以后：丢掉房间里改的，从现在的版本开始。 */
  discard(): void;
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
    m.set("kind", meta.kind);
    m.set("owner", meta.owner);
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
    kind: String(m.get("kind") ?? ""),
    owner: String(m.get("owner") ?? ""),
  };
}

/** 回答 `save` 时带的属性。之前播的种里没有类型、负责人（房间存在 PostgreSQL 里，服务重启以后接着用）：没有的不带，服务端照旧。 */
export function contentMeta(ydoc: Y.Doc): Partial<Meta> {
  const m = ydoc.getMap(META);
  const meta: Partial<Meta> = metaOf(ydoc);
  if (!m.has("kind")) delete meta.kind;
  if (!m.has("owner")) delete meta.owner;
  return meta;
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

/** 不再重连的关闭原因码：令牌不对、没有这一条、消息不对。 */
const FINAL = new Set([4001, 4004, 1008]);
/** 服务端让重新连（换成现在的版本）。 */
const RELOAD = 4009;
/** 断线以后隔多久重连（毫秒），之后都按最后一个。 */
const BACKOFF = [500, 1000, 2000, 4000, 8000];

/** 一份 Yjs 文档和打开的编辑器。重连时同一代接着用，换了一代就整份换掉。 */
interface Session {
  ydoc: Y.Doc;
  fragment: Y.XmlFragment;
  metaMap: Y.Map<unknown>;
  awareness: awarenessProtocol.Awareness;
  view: EditorView | null;
  /** 房间里那份文档的代（服务端给的）。 */
  epoch: string | null;
  /** 这份内容是从第几版改出来的（写进去、覆盖以后跟着变）。 */
  base: number;
  /** 打开以后（或者上一次写好以后）有改动。 */
  pending: boolean;
}

const syncFrame = (write: (e: encoding.Encoder) => void) => {
  const e = encoding.createEncoder();
  encoding.writeVarUint(e, MSG_SYNC);
  write(e);
  return encoding.toUint8Array(e);
};

/** 在 `el` 里打开一条来和别人一起改。 */
export function collabBody(el: HTMLElement, options: CollabOptions): Collab {
  const status = options.onStatus ?? (() => {});
  let destroyed = false;
  let ws: WebSocket | null = null;
  let attempt = 0;
  let revision = 0;
  let editors: string[] = [];
  let ready = false;
  let synced = false;

  const send = (data: Uint8Array | string) => {
    if (ws && ws.readyState === WebSocket.OPEN) ws.send(data as string | ArrayBufferView<ArrayBuffer>);
  };
  const json = (v: unknown) => send(JSON.stringify(v));

  function newSession(): Session {
    const ydoc = new Y.Doc();
    const awareness = new awarenessProtocol.Awareness(ydoc);
    awareness.setLocalStateField("user", options.user);
    const x: Session = {
      ydoc,
      fragment: ydoc.getXmlFragment(FRAGMENT),
      metaMap: ydoc.getMap(META),
      awareness,
      view: null,
      epoch: null,
      base: 0,
      pending: false,
    };
    // 自己这边的改动、光标发给服务端（换掉了的那份不发）。打开以后谁改了都算有改动。
    ydoc.on("update", (update: Uint8Array, origin: unknown) => {
      if (x !== s) return;
      if (x.view) x.pending = true;
      if (origin !== REMOTE) send(syncFrame((e) => syncProtocol.writeUpdate(e, update)));
    });
    awareness.on("update", ({ added, updated, removed }: { added: number[]; updated: number[]; removed: number[] }, origin: unknown) => {
      if (x !== s || origin === REMOTE) return;
      const e = encoding.createEncoder();
      encoding.writeVarUint(e, MSG_AWARENESS);
      encoding.writeVarUint8Array(e, awarenessProtocol.encodeAwarenessUpdate(awareness, [...added, ...updated, ...removed]));
      send(encoding.toUint8Array(e));
    });
    x.metaMap.observe((_e, tr) => {
      if (x === s && !tr.local) options.onMeta?.(metaOf(ydoc));
    });
    awareness.on("change", () => {
      if (x !== s) return;
      const names: string[] = [];
      awareness.getStates().forEach((st, client) => {
        const n = (st as { user?: { name?: unknown } }).user?.name;
        if (client !== ydoc.clientID && typeof n === "string") names.push(n);
      });
      options.onPeople?.(names);
    });
    return x;
  }
  let s: Session = newSession();

  // 先拆编辑器：y-prosemirror 的插件拆的时候不再听文档、光标的变化，免得后面几步还去更新拆掉的编辑器。
  function drop(x: Session) {
    x.view?.destroy();
    x.view = null;
    x.awareness.destroy();
    x.ydoc.destroy();
  }

  // 换一份新的文档（房间换了一代）。手里那份改了的没接上，交给 onLost。
  function replace() {
    const old = s;
    const lost = old.view && old.pending ? fragmentMarkdown(old.ydoc) : null;
    s = newSession();
    drop(old);
    if (lost !== null) options.onLost?.(lost);
  }

  function open() {
    if (s.view || destroyed) return;
    const { doc, mapping } = initProseMirrorDoc(s.fragment, schema);
    s.view = new EditorView(el, {
      state: EditorState.create({
        doc,
        plugins: [
          ySyncPlugin(s.fragment, { mapping }),
          yCursorPlugin(s.awareness, { cursorBuilder, selectionBuilder }),
          yUndoPlugin(),
          assetsPlugin(options.assets ?? null),
          mentionPlugin(options.mentions ?? null),
          slashPlugin(),
          ...tablePlugins(),
          ...editPlugins({ collab: true }),
          blockHandles(),
          taskClick,
          clipboardPlugin,
        ],
      }),
      attributes: { class: "tcms-body editing collab", spellcheck: "false" },
      // y-prosemirror 把光标之类的变化攒到下一轮事件循环再发给编辑器，那时编辑器可能已经拆了（刚打开就点“改完了”）：拆了的不再更新。
      dispatchTransaction(this: EditorView, tr) {
        if (!this.isDestroyed) this.updateState(this.state.apply(tr));
      },
    });
    options.onMeta?.(metaOf(s.ydoc));
    status({ state: "live", revision, editors });
  }

  function onBinary(data: ArrayBuffer) {
    const d = decoding.createDecoder(new Uint8Array(data));
    while (decoding.hasContent(d)) {
      const kind = decoding.readVarUint(d);
      if (kind === MSG_SYNC) {
        const e = encoding.createEncoder();
        encoding.writeVarUint(e, MSG_SYNC);
        const t = syncProtocol.readSyncMessage(d, e, s.ydoc, REMOTE);
        if (encoding.length(e) > 1) send(encoding.toUint8Array(e));
        // 收到了服务端的整份内容：可以打开了（还在等播种时，等 ready）。
        if (t === syncProtocol.messageYjsSyncStep2) {
          synced = true;
          if (ready) open();
        }
      } else if (kind === MSG_AWARENESS) {
        awarenessProtocol.applyAwarenessUpdate(s.awareness, decoding.readVarUint8Array(d), REMOTE);
      } else {
        return;
      }
    }
  }

  function connect() {
    if (destroyed) return;
    ready = false;
    synced = false;
    const w = new WebSocket(options.url);
    w.binaryType = "arraybuffer";
    ws = w;
    w.onopen = () => w.send(JSON.stringify({ type: "hello", token: options.token }));
    w.onmessage = (ev) => {
      if (ws !== w) return;
      if (typeof ev.data === "string") control(JSON.parse(ev.data));
      else onBinary(ev.data as ArrayBuffer);
    };
    w.onclose = (ev) => {
      if (ws !== w || destroyed) return;
      ws = null;
      if (FINAL.has(ev.code)) {
        destroyed = true;
        s.view?.setProps({ editable: () => false });
        status({ state: "closed", code: ev.code, reason: ev.reason });
        return;
      }
      // 断了：编辑器照样能打字，连上以后接着同步。服务端让重新连的马上连。
      const delay = ev.code === RELOAD ? 0 : BACKOFF[Math.min(attempt, BACKOFF.length - 1)];
      attempt++;
      status({ state: "reconnecting", attempt, reason: ev.reason });
      setTimeout(connect, delay);
    };
  }

  function control(m: Record<string, unknown>) {
    switch (m.type) {
      case "joined": {
        attempt = 0;
        revision = Number(m.revision);
        editors = (m.editors as string[]) ?? [];
        ready = Boolean(m.ready);
        const epoch = String(m.epoch ?? "");
        if (m.seed) {
          if (s.view && s.base === revision) {
            // 房间空了，手里这份就是从这一版改出来的：整份发过去当种子，断线期间改的也在。
            send(syncFrame((e) => syncProtocol.writeUpdate(e, Y.encodeStateAsUpdate(s.ydoc))));
          } else {
            if (s.view) replace();
            seed(s.ydoc, String(m.body ?? ""), {
              title: String(m.title ?? ""),
              tags: (m.tags as string[]) ?? [],
              review_by: String(m.review_by ?? ""),
              kind: String(m.kind ?? ""),
              owner: String(m.owner ?? ""),
            });
          }
          s.epoch = epoch;
          s.base = revision;
          json({ type: "seeded" });
          ready = true;
          if (s.view) status({ state: "live", revision, editors });
          else open();
        } else {
          // 换了一代：手里那份不能接着同步（内容会重复），换一份新的。
          if (s.view && s.epoch !== epoch) replace();
          s.epoch = epoch;
          s.base = revision;
          if (!ready) status({ state: "waiting", editors });
          else if (s.view) status({ state: "live", revision, editors });
        }
        // 房间里有没写进去的（别人改到一半走了、服务重启前存着的）：算有要写的，“改完了”会让服务端写。
        if (m.dirty) s.pending = true;
        // 重连以后别人那里我的光标清掉了：再发一遍。
        s.awareness.setLocalState(s.awareness.getLocalState());
        break;
      }
      case "ready":
        ready = true;
        // 播完以后服务端先发内容、再发 ready。
        if (synced) open();
        break;
      case "save":
        json({ type: "content", sv: hex(Y.encodeStateVector(s.ydoc)), body: fragmentMarkdown(s.ydoc), ...contentMeta(s.ydoc) });
        break;
      case "saved":
        revision = Number(m.revision);
        s.base = revision;
        s.pending = false;
        status({ state: "saved", revision, commit: (m.commit as string) ?? null, by: String(m.by ?? "") });
        break;
      case "stale":
        status({ state: "stale", current: (m.current as number | null) ?? null, gone: Boolean(m.gone) });
        break;
      case "resumed":
        revision = Number(m.revision);
        s.base = revision;
        status({ state: "live", revision, editors });
        break;
      case "error":
        status({ state: "error", message: String(m.message ?? "") });
        break;
    }
  }

  status({ state: "connecting" });
  connect();
  return {
    setMeta(m) {
      s.ydoc.transact(() => {
        for (const [k, v] of Object.entries(m)) s.metaMap.set(k, v);
      });
    },
    meta: () => metaOf(s.ydoc),
    pending: () => s.pending,
    markdown: () => fragmentMarkdown(s.ydoc),
    flush: () => json({ type: "flush" }),
    overwrite: (r) => json({ type: "overwrite", revision: r }),
    discard: () => json({ type: "discard" }),
    focus: () => s.view?.focus(),
    destroy() {
      if (destroyed && !s.view) return;
      destroyed = true;
      const w = ws;
      ws = null;
      w?.close(1000);
      drop(s);
    },
  };
}
