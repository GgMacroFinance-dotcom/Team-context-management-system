// 从头写一页（docs/editor.md E2 的验收）：在浏览器里新建一个文件，加三条（Markdown 快捷输入、斜杠菜单），
// 改一条的标题和标签，拖动排序，归档一条；然后查 git 里的文件，再用 `tcms reindex` 核对索引：
// 服务里的索引已经是最新的，另起一个空的 schema 全量索引一遍，这个文件的条目和服务里的一样。
// 对着 scripts/review-demo.sh 搭的演示数据点（会改数据，再点一遍前重新跑那个脚本）。要装 Playwright 和 Chromium，
// 要设 TCMS_DATABASE_URL（和 review-demo.sh 用的一样），要有 psql：
//
//   TCMS_DATABASE_URL=postgres://... node scripts/page-walk.js http://127.0.0.1:7351 tcms-demo [截图目录]
//
// 第二个参数是 review-demo.sh 的目录（读 reviewer.txt，查 repo/ 里的提交）。
const { chromium } = require('playwright');
const fs = require('fs');
const path = require('path');
const { execFileSync } = require('child_process');
const [base, demo, shots] = process.argv.slice(2);
const url = process.env.TCMS_DATABASE_URL;
if (!url) throw new Error('要设 TCMS_DATABASE_URL');
const reviewer = fs.readFileSync(path.join(demo, 'reviewer.txt'), 'utf8').trim();
const repo = path.join(demo, 'repo');
const root = path.join(__dirname, '..');
const tcms = process.env.TCMS_BIN || path.join(root, 'target/debug/tcms');
const FILE = 'role-macro/从头写的一页.md';
const log = (...a) => console.log(...a);
function check(cond, msg) { if (!cond) { throw new Error('没通过：' + msg); } log('✓ ' + msg); }
const git = (...args) => execFileSync('git', ['-C', repo, ...args], { encoding: 'utf8' });
const fileText = () => fs.readFileSync(path.join(repo, FILE), 'utf8');
const reindex = (schema) => JSON.parse(execFileSync(tcms, ['reindex', '--json'], {
  encoding: 'utf8',
  env: { ...process.env, TCMS_SCHEMA: schema, TCMS_REPO: repo },
}));
const psql = (sql) => execFileSync('psql', [url, '-X', '-At', '-v', 'ON_ERROR_STOP=1', '-c', sql], {
  encoding: 'utf8', env: { ...process.env, PGOPTIONS: '-c client_min_messages=warning' },
});
const rows = (schema) => psql(
  `SELECT id, kind, title, body, tags, coalesce(owner, ''), coalesce(review_by::text, ''), content_hash FROM ${schema}.items ` +
  `WHERE path = '${FILE}' AND status = 'active' ORDER BY id`);

(async () => {
  const browser = await chromium.launch();
  const page = await browser.newPage({ viewport: { width: 1000, height: 1000 } });
  const errors = [];
  page.on('console', (m) => { if (m.type() === 'error') errors.push(m.text()); });
  page.on('pageerror', (e) => errors.push(String(e)));
  const shot = async (name) => { if (shots) await page.screenshot({ path: `${shots}/${name}.png`, fullPage: true }); };
  const saved = async (expect) => {
    await page.waitForFunction((t) => document.querySelector('.note.ok')?.textContent.includes(t), expect, { timeout: 10000 });
    return true;
  };
  const titles = () => page.$$eval('section[data-item] h2 a', (els) => els.map((e) => e.textContent));
  const section = (title) => page.locator('section[data-item]', { has: page.locator('h2 a', { hasText: title }) });
  const newForm = page.locator('.new-item');
  // 新加一条：类型、标题、标签，正文用 `type` 打。
  const add = async (button, { kind, title, tags, review, type }) => {
    await page.getByRole('button', { name: button }).click();
    await newForm.locator('.tcms-body.editing').waitFor();
    await newForm.locator('.prop-kind').selectOption(kind);
    await newForm.locator('.prop-title').fill(title);
    if (tags) await newForm.locator('.prop-tags').fill(tags);
    if (review) await newForm.locator('.prop-review').fill(review);
    await newForm.locator('.tcms-body.editing').click();
    await type();
    await newForm.getByRole('button', { name: '保存' }).click();
    return saved(`已加上「${title}」`);
  };

  await page.goto(`${base}/review`);
  await page.evaluate((t) => sessionStorage.setItem('tcms-review-token', t), reviewer);
  await page.goto(`${base}/review#/items`);
  await page.waitForSelector('#new-file');
  const commits = Number(git('rev-list', '--count', 'HEAD').trim());

  // 新建一页：填路径打开，还没有这个文件。
  await page.fill('#new-file', FILE.replace(/\.md$/, ''));
  await page.locator('form.new-file').getByRole('button', { name: '打开' }).click();
  await page.waitForFunction(() => document.querySelector('main')?.textContent.includes('还没有这个文件'));
  check(!fs.existsSync(path.join(repo, FILE)), '打开新的一页：文件还没有');

  // 第一条：规则，Markdown 快捷输入打小标题、列表、引用、粗体。
  check(await add('加一条', {
    kind: 'rule', title: '数字要写来源', tags: '来源、口径',
    type: async () => {
      await page.keyboard.type('每个数字后面写上**来源**和取数日期。');
      await page.keyboard.press('Enter');
      await page.keyboard.type('### 例外');
      await page.keyboard.press('Enter');
      await page.keyboard.type('- 常识性的数');
      await page.keyboard.press('Enter');
      await page.keyboard.type('上一段已经写过的');
      await page.keyboard.press('Enter');
      await page.keyboard.press('Enter');
      await page.keyboard.type('> 来源写到表名一级');
    },
  }), '加第一条（新建出文件）');
  check(fs.existsSync(path.join(repo, FILE)), '文件建出来了');

  // 第二条：事实，斜杠菜单变成待办。
  check(await add('在最后加一条', {
    kind: 'fact', title: '统计局发布日',
    type: async () => {
      await page.keyboard.type('CPI 每月 9 日左右发布。');
      await page.keyboard.press('Enter');
      await page.keyboard.type('/db');
      await page.waitForSelector('.slash-menu:not([hidden]) .slash-item');
      await page.keyboard.press('Enter');
      await page.keyboard.type('核对下个月的日历');
    },
  }), '加第二条（斜杠菜单）');

  // 第三条：流程，有序列表，带复核日期。
  check(await add('在最后加一条', {
    kind: 'procedure', title: '周报怎么出', review: '2027-01-31',
    type: async () => {
      await page.keyboard.type('1. 拉数');
      await page.keyboard.press('Enter');
      await page.keyboard.type('写结论');
      await page.keyboard.press('Enter');
      await page.keyboard.type('发给审核的人');
    },
  }), '加第三条（有序列表、复核日期）');
  check(JSON.stringify(await titles()) === JSON.stringify(['数字要写来源', '统计局发布日', '周报怎么出']), '页面上三条');

  // 改属性：第二条改标题、加标签。
  await section('统计局发布日').getByRole('button', { name: '改这一条' }).click();
  await section('统计局发布日').locator('.collab-state', { hasText: '改了会自动写进去' }).waitFor();
  await section('统计局发布日').locator('.prop-title').fill('统计局的发布日');
  await section('统计局发布日').locator('.prop-tags').fill('日历');
  await section('统计局发布日').getByRole('button', { name: '改完了' }).click();
  check(await saved('已写进去「统计局的发布日」'), '改第二条的标题和标签');

  // 拖动排序：第三条拖到第一条的上半截，放在最前面。
  await section('周报怎么出').locator('.drag-handle').dragTo(section('数字要写来源'), { targetPosition: { x: 200, y: 10 } });
  check(await saved('已把「周报怎么出」挪到第 1 条'), '拖到最前面');
  check(JSON.stringify(await titles()) === JSON.stringify(['周报怎么出', '数字要写来源', '统计局的发布日']), '页面上换了顺序');
  // 第一条拖到最后一条的下半截。
  const last = section('统计局的发布日');
  const box = await last.boundingBox();
  await section('周报怎么出').locator('.drag-handle').dragTo(last, { targetPosition: { x: 200, y: box.height - 10 } });
  check(await saved('已把「周报怎么出」挪到第 3 条'), '拖到最后');
  await shot('page-written');

  // 归档一条：加一条再归档掉。
  check(await add('在最后加一条', { kind: 'memory', title: '写错了的一条', type: async () => page.keyboard.type('不要了。') }), '加一条要归档的');
  await section('写错了的一条').getByRole('button', { name: '归档' }).click();
  await section('写错了的一条').getByRole('button', { name: '再点一次确认归档' }).click();
  check(await saved('已归档「写错了的一条」'), '归档掉');
  check(JSON.stringify(await titles()) === JSON.stringify(['数字要写来源', '统计局的发布日', '周报怎么出']), '最后的顺序');
  check(Number(git('rev-list', '--count', 'HEAD').trim()) === commits + 8, '一共 8 个提交（加四条、改一条、拖两次、归档一次）');

  // git 里的文件：顺序、规范写法。
  const text = fileText();
  const ids = [...text.matchAll(/<!-- ctx id=(ctx_[0-9A-Z]+) kind=(\w+)/g)].map((m) => m[2]);
  check(JSON.stringify(ids) === JSON.stringify(['rule', 'fact', 'procedure']), '文件里三条，顺序对');
  const want = [
    '## 数字要写来源\n<!-- ctx id=', ' kind=rule tags="来源, 口径" -->\n\n每个数字后面写上**来源**和取数日期。\n\n### 例外\n\n- 常识性的数\n- 上一段已经写过的\n\n> 来源写到表名一级\n\n',
    '## 统计局的发布日\n<!-- ctx id=', ' kind=fact tags=日历 -->\n\nCPI 每月 9 日左右发布。\n\n- [ ] 核对下个月的日历\n\n',
    '## 周报怎么出\n<!-- ctx id=', ' kind=procedure review_by=2027-01-31 -->\n\n1. 拉数\n2. 写结论\n3. 发给审核的人\n',
  ];
  const shape = text.replace(/ctx_[0-9A-Z]{26}/g, '');
  check(shape === want.join(''), `文件是规范写法${shape === want.join('') ? '' : '：\n' + text}`);
  check(!text.includes('写错了的一条'), '归档的那条不在文件里');

  // tcms reindex：服务里的索引已经是最新的；另起一个空的 schema 全量索引一遍，这个文件的条目一样。
  const live = reindex('tcms_demo');
  check(live.up_to_date === true && live.commit === git('rev-parse', 'HEAD').trim(), 'tcms reindex：服务里的索引已经是最新的');
  const fresh = 'tcms_page_walk';
  psql(`DROP SCHEMA IF EXISTS ${fresh} CASCADE`);
  try {
    const r = reindex(fresh);
    check(r.full && r.warnings.length === 0, 'tcms reindex：空库全量索引，没有警告');
    const a = rows('tcms_demo');
    const b = rows(fresh);
    check(psql(`SELECT count(*) FROM tcms_demo.items WHERE path = '${FILE}' AND status = 'active'`).trim() === '3', '服务里这个文件生效的有三条');
    check(a === b, 'tcms reindex：重新索引出来的条目和服务里的一样');
  } finally {
    psql(`DROP SCHEMA IF EXISTS ${fresh} CASCADE`);
  }
  check(psql(`SELECT status FROM tcms_demo.items WHERE title = '写错了的一条'`).trim() === 'archived', '归档的那条在索引里是归档');

  // 打开还没有的文件、刚建出文件而索引还没跟上时取文件是 404，浏览器会记“加载资源失败”，是预期的。
  for (let i = errors.length - 1; i >= 0; i--) if (errors[i].includes('404')) errors.splice(i, 1);
  check(errors.length === 0, `控制台没有报错${errors.length ? '：' + errors.join('；') : ''}`);
  await browser.close();
})().catch((e) => { console.error(e); process.exit(1); });
