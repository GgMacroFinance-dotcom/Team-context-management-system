// 打包（docs/editor.md 第 4 节）：src/main.ts 和依赖打成一个 JS 文件，提交进 crates/tcms-review/assets/editor/，
// 和审核页的其他文件一样编进程序，只装 Rust 也能构建。旁边写一份打进去的依赖的许可声明。
//
// `node build.ts` 写文件；`node build.ts --check` 只比较，和提交的对不上就报错（CI 用）。
// 同一个 esbuild 版本、同样的依赖，打出来的结果一字不差。

import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import { build } from "esbuild";

const here = dirname(fileURLToPath(import.meta.url));
const out = join(here, "../../crates/tcms-review/assets/editor");
const JS = "editor.js";
const LICENSES = "LICENSES.txt";

const result = await build({
  entryPoints: [join(here, "src/main.ts")],
  bundle: true,
  format: "iife",
  globalName: "tcmsEditor",
  target: "es2022",
  minify: true,
  legalComments: "none",
  charset: "utf8",
  metafile: true,
  write: false,
  logLevel: "warning",
  banner: { js: `/* TCMS 编辑器，由 web/editor 打包（npm run build），别直接改。打进来的依赖和许可声明见 ${LICENSES}。 */` },
});

// 打进来的包：metafile 里 node_modules/ 下面的路径。
const packages = new Set<string>();
for (const input of Object.keys(result.metafile.inputs)) {
  const m = /(?:^|\/)node_modules\/((?:@[^/]+\/)?[^/]+)\//.exec(input);
  if (m) packages.add(m[1]);
}

function licenseText(pkg: string): string {
  const dir = join(here, "node_modules", pkg);
  const meta = JSON.parse(readFileSync(join(dir, "package.json"), "utf8"));
  const file = readdirSync(dir).sort().find((f) => /^(licen[cs]e|copying)([.-]|$)/i.test(f));
  if (!file) throw new Error(`${pkg} 没有许可证文件`);
  const text = readFileSync(join(dir, file), "utf8").trim();
  return `${meta.name} ${meta.version}（${meta.license}）\n\n${text}\n`;
}

const licenses =
  "TCMS 编辑器（editor.js）打进去的第三方代码和它们的许可声明。\n\n" +
  [...packages].sort().map(licenseText).join(`\n${"-".repeat(72)}\n\n`);

const files: Record<string, string> = {
  [JS]: result.outputFiles[0].text,
  [LICENSES]: licenses,
};

if (process.argv.includes("--check")) {
  const stale = Object.entries(files).filter(([name, text]) => {
    try {
      return readFileSync(join(out, name), "utf8") !== text;
    } catch {
      return true;
    }
  });
  if (stale.length) {
    console.error(`打包结果和提交的不一样：${stale.map(([n]) => n).join("、")}。在 web/editor 下跑 npm run build 再提交。`);
    process.exit(1);
  }
  console.log("打包结果是最新的");
} else {
  for (const [name, text] of Object.entries(files)) writeFileSync(join(out, name), text);
  console.log(`写好了 ${JS}（${(files[JS].length / 1024).toFixed(0)} KB）、${LICENSES}：${[...packages].sort().join("、")}`);
}
