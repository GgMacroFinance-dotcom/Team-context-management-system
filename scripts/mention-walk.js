// 提到别的条目（docs/editor.md E3 的验收：提到的条目在检索结果里点得到）：在浏览器里改一条，打 @ 搜到另一条、
// 回车插进链接，保存；查 git 里的正文；文件页里点链接到那一条，那一条的条目页列出“被这些条目提到”；
// 条目列表里全文检索搜到提到别人的那条，点进去，正文里的链接点得到。
// 对着 scripts/review-demo.sh 搭的演示数据点（会改数据，再点一遍前重新跑那个脚本）。要装 Playwright 和 Chromium：
//
//   node scripts/mention-walk.js http://127.0.0.1:7351 tcms-demo [截图目录]
//
// 第二个参数是 review-demo.sh 的目录（读 reviewer.txt，查 repo/ 里的提交）。
const { chromium } = require('playwright');
const fs = require('fs');
const path = require('path');
const { execFileSync } = require('child_process');
const [base, demo, shots] = process.argv.slice(2);
const reviewer = fs.readFileSync(path.join(demo, 'reviewer.txt'), 'utf8').trim();
const repo = path.join(demo, 'repo');
const FILE = 'role-macro/口径.md';
const RULE = 'ctx_01JDX4M6Q8EEEEEEEEEEEEEEEE'; // 同比怎么算
const STEPS = 'ctx_01JDX4M6Q8FFFFFFFFFFFFFFFF'; // 周报前要做的
const log = (...a) => console.log(...a);
function check(cond, msg) { if (!cond) { throw new Error('没通过：' + msg); } log('✓ ' + msg); }
const git = (...args) => execFileSync('git', ['-C', repo, '-c', 'core.quotePath=false', ...args], { encoding: 'utf8' });
const fileText = () => fs.readFileSync(path.join(repo, FILE), 'utf8');

(async () => {
  const browser = await chromium.launch();
  const page = await browser.newPage({ viewport: { width: 1000, height: 1000 } });
  const errors = [];
  page.on('console', (m) => { if (m.type() === 'error') errors.push(m.text()); });
  page.on('pageerror', (e) => errors.push(String(e)));
  const shot = async (name) => { if (shots) await page.screenshot({ path: `${shots}/${name}.png`, fullPage: true }); };
  const section = (id) => page.locator(`section[data-item="${id}"]`);
  const editor = (id) => section(id).locator('.tcms-body.editing');
  const menu = page.locator('.mention-menu:not([hidden])');
  // 换页（改了 location.hash）以后等标题换成 `title`。
  const heading = async (title) => {
    await page.waitForFunction((t) => document.querySelector('main h1')?.textContent === t, title, { timeout: 10000 });
    return true;
  };
  const saved = async (expect) => {
    await page.waitForFunction((t) => document.querySelector('.note.ok')?.textContent.includes(t), expect, { timeout: 10000 });
    return true;
  };

  await page.goto(`${base}/review`);
  await page.evaluate((t) => sessionStorage.setItem('tcms-review-token', t), reviewer);
  await page.goto(`${base}/review#/files/${FILE.split('/').map(encodeURIComponent).join('/')}`);
  await page.waitForSelector('.tcms-body');
  const commits = Number(git('rev-list', '--count', 'HEAD').trim());

  // 改“周报前要做的”：在最后一段后面打 @同比，搜到“同比怎么算”，回车插进链接。
  await section(STEPS).getByRole('button', { name: '改这一条' }).click();
  await section(STEPS).locator('.collab-state', { hasText: '改了会自动写进去' }).waitFor();
  await editor(STEPS).locator(':scope > :last-child').click();
  await page.keyboard.press('End');
  await page.waitForTimeout(100);
  await page.keyboard.press('Enter');
  // 邮箱地址里的 @ 不弹。
  await page.keyboard.type('有问题发 a@b ');
  check(await menu.count() === 0, '邮箱地址里的 @ 不弹候选');
  await page.keyboard.type('口径见@');
  await menu.waitFor();
  check((await menu.textContent()).includes('接着打'), '打 @ 弹出来，先提示接着打字');
  await page.keyboard.type('同比');
  await menu.locator('.slash-item').first().waitFor();
  const first = await menu.locator('.slash-item').first().getAttribute('data-mention');
  check(first === RULE, `搜到“同比怎么算”排在第一：${await menu.textContent()}`);
  await shot('e3-mention-menu');
  await page.keyboard.press('Enter');
  check(await menu.count() === 0, '回车选了以后候选关掉');
  await page.keyboard.type('。');
  check(await editor(STEPS).locator(`a.mention[href="ctx://item/${RULE}"]`, { hasText: '同比怎么算' }).count() === 1, '插进来的是指向那一条的链接');

  await section(STEPS).getByRole('button', { name: '改完了' }).click();
  check(await saved('已写进去「周报前要做的」'), '改完了写进去');
  check(Number(git('rev-list', '--count', 'HEAD').trim()) === commits + 1, '一个提交');
  check(fileText().includes(`有问题发 a@b 口径见[同比怎么算](ctx://item/${RULE})。`), '文件里是 [标题](ctx://item/<id>) 的链接');

  // 只读时点链接，到“同比怎么算”的条目页，那里列出“被这些条目提到”。
  await section(STEPS).locator('a.mention').click();
  check(await heading('同比怎么算'), '点提到的链接到那一条的条目页');
  const by = page.locator('dt', { hasText: '被这些条目提到' }).locator('xpath=following-sibling::dd[1]');
  check((await by.textContent()).includes('周报前要做的'), '那一条的条目页列出被谁提到');
  await by.locator('a').click();
  check(await heading('周报前要做的'), '从“被这些条目提到”点回来');
  const to = page.locator('dt', { hasText: '提到了' }).locator('xpath=following-sibling::dd[1]');
  check((await to.textContent()).includes('同比怎么算'), '条目页列出提到了谁');

  // 检索结果里点得到：条目列表里搜“口径见”，点进去，正文里的链接点得到。
  await page.goto(`${base}/review#/items`);
  await page.fill('#q', '口径见');
  await page.getByRole('button', { name: '找' }).click();
  const hit = page.locator('ul.list a.row', { hasText: '周报前要做的' });
  await hit.waitFor();
  check(await hit.count() === 1, '全文检索搜到提到别人的那条');
  await hit.click();
  const link = page.locator('.blocks a.mention', { hasText: '同比怎么算' });
  await link.waitFor();
  check(true, '条目页的正文里，提到的条目是一个链接');
  await shot('e3-mention-item');
  await link.click();
  check(await heading('同比怎么算'), '从检索结果点进去，再点提到的条目到那一条');

  check(errors.length === 0, `控制台没有报错${errors.length ? '：' + errors.join('；') : ''}`);
  await browser.close();
})().catch((e) => { console.error(e); process.exit(1); });
