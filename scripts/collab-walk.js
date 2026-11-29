// 两个人同时改一条（docs/editor.md E5 的验收：两个浏览器同时改同一条，都在、git 里提交对）。
// 王审核、李审核各开一个浏览器，打开同一页，都点“和别人一起改”：
// 同时打字，两边都看到对方打的字和光标；停手几秒写成一个提交，两个人改的都在文件里；
// 撤销只撤自己的；一个人改标签，另一个人马上看到，点“改完了”马上写；房间外面先改了时停下、不覆盖。
// 对着 scripts/review-demo.sh 搭的演示数据点（会改数据，再点一遍前重新跑那个脚本）。要装 Playwright 和 Chromium：
//
//   node scripts/collab-walk.js http://127.0.0.1:7351 tcms-demo [截图目录]
//
// 第二个参数是 review-demo.sh 的目录（读 reviewer.txt、reviewer2.txt，查 repo/ 里的提交）。
const { chromium } = require('playwright');
const fs = require('fs');
const path = require('path');
const { execFileSync } = require('child_process');
const [base, demo, shots] = process.argv.slice(2);
const tokA = fs.readFileSync(path.join(demo, 'reviewer.txt'), 'utf8').trim();
const tokB = fs.readFileSync(path.join(demo, 'reviewer2.txt'), 'utf8').trim();
const repo = path.join(demo, 'repo');
const MACRO = 'ctx_01JDX4M6Q8CCCCCCCCCCCCCCCC'; // 宏观数据从哪里取
const FILE = 'role-macro/数据源.md';
const log = (...a) => console.log(...a);
function check(cond, msg) { if (!cond) { throw new Error('没通过：' + msg); } log('✓ ' + msg); }
const git = (...args) => execFileSync('git', ['-C', repo, '-c', 'core.quotePath=false', ...args], { encoding: 'utf8' });
const commits = () => Number(git('rev-list', '--count', 'HEAD').trim());
const fileText = () => fs.readFileSync(path.join(repo, FILE), 'utf8');
const sleep = (ms) => new Promise((ok) => setTimeout(ok, ms));

async function api(method, p, body, tok = tokA) {
  const r = await fetch(base + p, {
    method,
    headers: { Authorization: `Bearer ${tok}`, 'Content-Type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!r.ok) throw new Error(`${method} ${p}：${r.status} ${await r.text()}`);
  return r.json();
}
// 等文件里有了 `text`（写提交在服务端停手几秒以后）。
async function waitFile(test, what, ms = 15000) {
  const end = Date.now() + ms;
  while (Date.now() < end) {
    if (test(fileText())) return;
    await sleep(200);
  }
  throw new Error(`没通过：等不到文件里${what}`);
}

(async () => {
  const browser = await chromium.launch();
  const errors = [];
  async function person(tok, name) {
    const ctx = await browser.newContext({ viewport: { width: 1100, height: 900 } });
    const page = await ctx.newPage();
    page.on('console', (m) => { if (m.type() === 'error') errors.push(`${name}：${m.text()}`); });
    page.on('pageerror', (e) => errors.push(`${name}：${e.stack || e}`));
    await page.goto(`${base}/review`);
    await page.evaluate((t) => sessionStorage.setItem('tcms-review-token', t), tok);
    const section = page.locator(`section[data-item="${MACRO}"]`);
    const p = {
      page, section,
      editor: section.locator('.tcms-body.editing'),
      state: section.locator('.collab-state'),
      people: section.locator('.collab-people'),
      async open() {
        await page.goto(`${base}/review#/files/${FILE.split('/').map(encodeURIComponent).join('/')}`);
        await page.reload();
        await section.getByRole('button', { name: '和别人一起改' }).click();
        await page.waitForFunction((id) => document.querySelector(`section[data-item="${id}"] .collab-state`)?.textContent.includes('改了会自动写进去'), MACRO, { timeout: 10000 });
      },
      // 在第一段的最后（或者最前）打字。
      async type(text, where = 'End') {
        await p.editor.locator('p').first().click();
        await page.keyboard.press(where);
        await page.keyboard.type(text);
        const mine = await p.text();
        if (!mine.includes(text)) {
          const info = await page.evaluate(() => { const s = getSelection(); return `${document.activeElement?.className}｜${s?.anchorNode?.textContent}@${s?.anchorOffset}`; });
          throw new Error(`${name} 打的字没进编辑器：${mine}｜${info}`);
        }
      },
      // 正文的字（别人的光标上的名字不算）。
      text: () => p.editor.evaluate((el) => {
        const c = el.cloneNode(true);
        c.querySelectorAll('.ProseMirror-yjs-cursor').forEach((x) => x.remove());
        return c.textContent;
      }),
      waitText: (t) => page.waitForFunction(([id, x]) => document.querySelector(`section[data-item="${id}"] .tcms-body`)?.textContent.includes(x), [MACRO, t], { timeout: 10000 }),
      waitState: (t, ms = 15000) => page.waitForFunction(([id, x]) => document.querySelector(`section[data-item="${id}"] .collab-state`)?.textContent.includes(x), [MACRO, t], { timeout: ms }),
    };
    return p;
  }
  const a = await person(tokA, '王审核');
  const b = await person(tokB, '李审核');
  global.walkers = [a, b];
  const shot = async (who, name) => { if (shots) await who.page.screenshot({ path: `${shots}/${name}.png`, fullPage: true }); };

  // 1. 两个人进同一条的房间：看得到对方在。
  const n0 = commits();
  await a.open();
  await b.open();
  await a.page.waitForFunction((id) => document.querySelector(`section[data-item="${id}"] .collab-people`)?.textContent.includes('李审核 也在改'), MACRO);
  check((await b.people.textContent()).includes('王审核 也在改'), '两边都看到对方也在改');
  check((await b.text()).includes('CPI 用国家统计局的数。'), '后进来的人拿到同一份正文');

  // 2. 同时打字：两边都看到两个人打的字，看得到对方的光标。
  await Promise.all([a.type('甲加的。'), b.type('乙加的：', 'Home')]);
  await a.waitText('乙加的：');
  await b.waitText('甲加的。');
  const ta = await a.text();
  check(ta === (await b.text()) && ta.includes('乙加的：CPI 用国家统计局的数。甲加的。'), `两边一样，两个人打的都在：${ta}`);
  await b.page.waitForSelector('.ProseMirror-yjs-cursor');
  check((await b.page.locator('.ProseMirror-yjs-cursor[data-name="王审核"]').count()) === 1, '李审核看得到王审核的光标');
  check((await a.page.locator('.ProseMirror-yjs-cursor[data-name="李审核"]').count()) === 1, '王审核看得到李审核的光标');
  await shot(a, 'e5-collab-a');
  await shot(b, 'e5-collab-b');

  // 3. 停手几秒写成一个提交，两个人改的都在文件里。
  await a.waitState('已写进去');
  await b.waitState('已写进去');
  check(commits() === n0 + 1, '两个人同时改是一个提交');
  check(fileText().includes('乙加的：CPI 用国家统计局的数。甲加的。'), '文件里两个人改的都在');
  const by = git('log', '-1', '--format=%an %s').trim();
  check(by.includes('人改：宏观数据从哪里取'), `提交是“人改”：${by}`);

  // 4. 撤销只撤自己的。
  await a.type('甲又加。');
  await b.waitText('甲又加。');
  await b.type('乙又加。');
  await a.waitText('乙又加。');
  await a.editor.click();
  await a.page.keyboard.press('Control+z');
  await b.page.waitForFunction((id) => !document.querySelector(`section[data-item="${id}"] .tcms-body`)?.textContent.includes('甲又加。'), MACRO, { timeout: 10000 });
  check((await b.text()).includes('乙又加。') && !(await a.text()).includes('甲又加。'), '王审核撤销只撤了自己打的，李审核打的还在');

  // 5. 李审核改标签，王审核马上看到；王审核点“改完了”马上写，回到只读。
  await b.section.locator('.prop-tags').fill('数据、口径、统计局');
  await a.page.waitForFunction((id) => document.querySelector(`section[data-item="${id}"] .prop-tags`)?.value === '数据、口径、统计局', MACRO, { timeout: 10000 });
  check(true, '王审核看到李审核改的标签');
  const n1 = commits();
  await a.section.getByRole('button', { name: '改完了' }).click();
  await a.page.waitForFunction(() => document.querySelector('.note.ok')?.textContent.includes('已写进去「宏观数据从哪里取」'), null, { timeout: 15000 });
  check((await a.section.locator('.tcms-body.editing').count()) === 0, '点了“改完了”回到只读');
  await waitFile((t) => t.includes('tags="数据, 口径, 统计局"'), '新的标签');
  const t5 = fileText();
  check(t5.includes('乙加的：CPI 用国家统计局的数。甲加的。乙又加。') && !t5.includes('甲又加'), '文件里是撤销以后的正文');
  check(commits() === n1 + 1, '“改完了”写成一个提交');
  await b.waitState('已写进去');
  // 李审核也点“改完了”：都写进去了，直接回到只读，不再提交。
  await b.section.getByRole('button', { name: '改完了' }).click();
  await b.page.waitForFunction((id) => !document.querySelector(`section[data-item="${id}"] .tcms-body.editing`), MACRO, { timeout: 10000 });
  check(commits() === n1 + 1, '都写进去了再点“改完了”不多提交');

  // 6. 房间外面先改了：停下，告诉房间里的人，不覆盖。
  await a.open();
  await b.open();
  const rev = (await api('GET', `/api/items/${MACRO}`)).item.revision;
  await api('POST', `/api/items/${MACRO}/edit`, { base_revision: rev, body: '房间外面改的。' });
  const n2 = commits();
  await b.type('房间里改的。');
  await a.waitState('停下了');
  await b.waitState('停下了');
  check((await a.section.locator('.note.err').textContent()).includes('房间外面先改了这一条'), '写明房间外面先改了');
  await sleep(4000);
  check(commits() === n2 && fileText().includes('房间外面改的。') && !fileText().includes('房间里改的'), '没有覆盖房间外面改的');
  await shot(a, 'e5-collab-stale');

  check(errors.length === 0, `控制台没有报错${errors.length ? '：' + errors.join('；') : ''}`);
  await browser.close();
})().catch(async (e) => {
  console.error(e);
  for (const w of global.walkers || []) {
    try { console.error('当时：', await w.state.textContent(), '|', await w.text(), '|', await w.section.locator('[role=status], .note').allTextContents()); } catch { /* 页面没了 */ }
  }
  process.exit(1);
});
