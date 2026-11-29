// 图片和附件（docs/editor.md E3 的验收：插图片，刷新以后还在）：在浏览器里改一条，斜杠菜单插图片、插附件，
// 粘贴一张截图、拖进来一张图，改完了写进去；查 git 里的 assets/ 和正文；只读时图片显示出来、点附件下载；刷新以后图片还在；
// 太大的文件传不上。对着 scripts/review-demo.sh 搭的演示数据点（会改数据，再点一遍前重新跑那个脚本）。
// 要装 Playwright 和 Chromium，Node 22 以上：
//
//   node scripts/asset-walk.js http://127.0.0.1:7351 tcms-demo [截图目录]
//
// 第二个参数是 review-demo.sh 的目录（读 reviewer.txt，查 repo/ 里的提交）。
const { chromium } = require('playwright');
const fs = require('fs');
const path = require('path');
const zlib = require('zlib');
const { execFileSync } = require('child_process');
const [base, demo, shots] = process.argv.slice(2);
const reviewer = fs.readFileSync(path.join(demo, 'reviewer.txt'), 'utf8').trim();
const repo = path.join(demo, 'repo');
const FILE = 'role-macro/口径.md';
const STEPS = 'ctx_01JDX4M6Q8FFFFFFFFFFFFFFFF';
const log = (...a) => console.log(...a);
function check(cond, msg) { if (!cond) { throw new Error('没通过：' + msg); } log('✓ ' + msg); }
const git = (...args) => execFileSync('git', ['-C', repo, '-c', 'core.quotePath=false', ...args], { encoding: 'utf8' });
const fileText = () => fs.readFileSync(path.join(repo, FILE), 'utf8');
const commitCount = () => Number(git('rev-list', '--count', 'HEAD').trim());

/** 一张 `w`×`h` 的纯色 PNG。 */
function png(w, h, [r, g, b]) {
  const chunk = (type, data) => {
    const len = Buffer.alloc(4);
    len.writeUInt32BE(data.length);
    const body = Buffer.concat([Buffer.from(type), data]);
    const crc = Buffer.alloc(4);
    crc.writeUInt32BE(zlib.crc32(body));
    return Buffer.concat([len, body, crc]);
  };
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(w, 0);
  ihdr.writeUInt32BE(h, 4);
  ihdr[8] = 8; // 每个通道 8 位
  ihdr[9] = 2; // RGB
  const row = Buffer.concat([Buffer.from([0]), Buffer.from(Array.from({ length: w }, () => [r, g, b]).flat())]);
  const raw = Buffer.concat(Array.from({ length: h }, () => row));
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk('IHDR', ihdr), chunk('IDAT', zlib.deflateSync(raw)), chunk('IEND', Buffer.alloc(0)),
  ]);
}

(async () => {
  // 交给挑文件的框的文件直接给内容（无头 Chromium 里用中文路径的文件选不上）。
  const chart = { name: 'CPI 走势.png', mimeType: 'image/png', buffer: png(240, 120, [47, 95, 208]) };
  const report = { name: '季度报告.pdf', mimeType: 'application/pdf', buffer: Buffer.from('%PDF-1.4\n% 演示用的附件\n') };
  const big = { name: '太大的文件.zip', mimeType: 'application/zip', buffer: Buffer.alloc(6 * 1024 * 1024, 1) };

  const browser = await chromium.launch();
  const context = await browser.newContext({ viewport: { width: 1000, height: 1000 }, acceptDownloads: true });
  const page = await context.newPage();
  const errors = [];
  page.on('console', (m) => { if (process.env.DEBUG) log('console:', m.type(), m.text()); if (m.type() === 'error') errors.push(m.text()); });
  page.on('pageerror', (e) => errors.push(String(e)));
  if (process.env.DEBUG) page.on('request', (r) => log('request:', r.method(), decodeURIComponent(r.url())));
  if (process.env.DEBUG) page.on('filechooser', () => log('filechooser'));
  const shot = async (name) => { if (shots) await page.screenshot({ path: `${shots}/${name}.png`, fullPage: true }); };
  const section = (id) => page.locator(`section[data-item="${id}"]`);
  const editor = (id) => section(id).locator('.tcms-body.editing');
  const toEnd = async (id) => {
    await editor(id).locator(':scope > :last-child').click();
    await page.keyboard.press('End');
    await page.waitForTimeout(100);
  };
  const note = async (expect) => {
    try {
      await page.waitForFunction((t) => [...document.querySelectorAll('.note')].some((n) => n.textContent.includes(t)), expect, { timeout: 10000 });
    } catch (e) {
      const notes = await page.$$eval('.note, [role=status] p', (els) => els.map((n) => n.textContent));
      throw new Error(`没等到「${expect}」，页面上是：${notes.join(' | ')}`);
    }
    return true;
  };
  // 这一条里显示出来的图片（取回来、解码好的）有几张。
  const loaded = (where) => where.locator('.tcms-image img').evaluateAll((imgs) =>
    imgs.filter((i) => i.complete && i.naturalWidth > 0 && i.src.startsWith('blob:')).length);
  const waitLoaded = async (where, n) => {
    for (let i = 0; i < 50; i++) {
      if (await loaded(where) >= n) return true;
      await page.waitForTimeout(100);
    }
    return false;
  };
  // 斜杠菜单挑“图片”“附件”，在弹出的框里选文件。
  const slashUpload = async (query, file) => {
    const chooser = page.waitForEvent('filechooser');
    await page.keyboard.type(query);
    await page.waitForSelector('.slash-menu:not([hidden]) .slash-item');
    await page.keyboard.press('Enter');
    await (await chooser).setFiles(file);
  };
  // 粘贴、拖进来一个文件（DataTransfer 发事件，不用系统剪贴板）。
  const sendFile = (type, name, bytes) => page.evaluate(([type, name, bytes, id]) => {
    const dt = new DataTransfer();
    dt.items.add(new File([new Uint8Array(bytes)], name, { type: 'image/png' }));
    const el = document.querySelector(`section[data-item="${id}"] .tcms-body.editing`);
    if (type === 'paste') {
      el.dispatchEvent(new ClipboardEvent('paste', { clipboardData: dt, bubbles: true, cancelable: true }));
    } else {
      const last = el.lastElementChild.getBoundingClientRect();
      el.dispatchEvent(new DragEvent('drop', { dataTransfer: dt, clientX: last.left + 5, clientY: last.bottom - 5, bubbles: true, cancelable: true }));
    }
  }, [type, name, [...bytes], STEPS]);

  await page.goto(`${base}/review`);
  await page.evaluate((t) => sessionStorage.setItem('tcms-review-token', t), reviewer);
  await page.goto(`${base}/review#/files/${FILE.split('/').map(encodeURIComponent).join('/')}`);
  await page.waitForSelector('.tcms-body');
  const commits = commitCount();

  // 只读时斜杠菜单里没有图片、附件；编辑时有。
  await section(STEPS).getByRole('button', { name: '改这一条' }).click();
  await section(STEPS).locator('.collab-state', { hasText: '改了会自动写进去' }).waitFor();
  await toEnd(STEPS);
  await page.keyboard.press('Enter');
  await page.keyboard.press('Enter');
  await page.keyboard.type('/');
  const items = await page.$$eval('.slash-menu:not([hidden]) .slash-item', (els) => els.map((e) => e.textContent));
  check(items.includes('图片') && items.includes('附件'), `编辑时斜杠菜单里有图片、附件：${items}`);
  await page.keyboard.press('Backspace');

  // 斜杠菜单插图片：传上去（一个提交），插在空的一段里，显示出来。
  await slashUpload('/tp', chart);
  check(await note('已上传「CPI-走势.png」'), '斜杠菜单插图片：传上去了');
  check(await waitLoaded(editor(STEPS), 1), '编辑器里显示出这张图');
  check(commitCount() === commits + 1, '上传是一个提交');
  const assets = () => git('ls-tree', '--name-only', 'HEAD', 'assets/').trim().split('\n').filter(Boolean);
  check(assets().length === 1 && /^assets\/[0-9a-f]{12}-CPI-走势\.png$/.test(assets()[0]), `放在 assets/ 下，名字是哈希加原来的名字：${assets()}`);
  check(Buffer.compare(fs.readFileSync(path.join(repo, assets()[0])), chart.buffer) === 0, 'git 里的文件和传的一样');

  // 斜杠菜单插附件：光标处一个链接。
  await page.keyboard.press('Enter');
  await page.keyboard.type('报告见');
  await slashUpload(' /fj', report);
  check(await note('已上传「季度报告.pdf」'), '斜杠菜单插附件：传上去了');
  await page.waitForFunction((id) => document.querySelector(`section[data-item="${id}"] .tcms-body.editing a[href$="季度报告.pdf"]`), STEPS);
  await page.keyboard.type('第 3 页。');

  // 粘贴一张截图、拖进来一张图。
  await page.keyboard.press('Enter');
  await sendFile('paste', 'image.png', png(60, 40, [29, 107, 51]));
  check(await note('已上传「image.png」'), '粘贴截图：传上去了');
  check(await waitLoaded(editor(STEPS), 2), '粘贴的截图显示出来');
  await sendFile('drop', '拖进来的.png', png(30, 30, [160, 48, 42]));
  check(await note('已上传「拖进来的.png」'), '拖进来的图：传上去了');
  check(await waitLoaded(editor(STEPS), 3), '拖进来的图显示出来');
  // 同一张图再传一次：还是那一个，不提交。
  const before = commitCount();
  await page.keyboard.press('End');
  await page.keyboard.press('Enter');
  await slashUpload('/tp', chart);
  check(await note('以前传过'), '同一张图再传：用以前那一个');
  check(commitCount() === before, '再传一样的不提交');
  check(assets().length === 4, 'assets/ 里四个文件');

  // 太大的传不上，写明为什么，不提交。
  await page.keyboard.press('Enter');
  await slashUpload('/fj', big);
  check(await note('太大'), '太大的文件传不上，写明上限');
  check(commitCount() === before, '传不上时不提交');
  await shot('e3-image-editing');

  // 改完了：写成一个提交，正文里是图片和链接，地址相对这个文件。
  await section(STEPS).getByRole('button', { name: '改完了' }).click();
  check(await note('已写进去「周报前要做的」'), '改完了写进去');
  const text = fileText();
  const png1 = assets().find((a) => a.endsWith('CPI-走势.png'));
  const pdf = assets().find((a) => a.endsWith('季度报告.pdf'));
  check(text.includes(`![CPI-走势](../${png1})`), '正文里是 ![说明](../assets/…png)');
  check(text.includes(`报告见 [季度报告.pdf](../${pdf})第 3 页。`), '正文里附件是链接');
  check((text.match(/!\[[^\]]*\]\(\.\.\/assets\//g) || []).length === 4, '正文里四张图（同一张用了两次）');

  // 只读时也显示图片；点附件下载。
  check(await waitLoaded(section(STEPS), 4), '只读时图片显示出来');
  // 无头 Chromium 里 `download` 属性是中文时 suggestedFilename() 回的是 "download"，所以直接看链接上写的名字。
  await page.evaluate(() => {
    const click = HTMLAnchorElement.prototype.click;
    HTMLAnchorElement.prototype.click = function () { window.lastDownload = this.download; return click.call(this); };
  });
  const dl = page.waitForEvent('download');
  await section(STEPS).locator('a', { hasText: '季度报告.pdf' }).click();
  const got = await dl;
  check(await page.evaluate(() => window.lastDownload) === '季度报告.pdf', '点附件下载，名字去掉了哈希');
  check(fs.readFileSync(await got.path(), 'utf8') === report.buffer.toString('utf8'), '下载下来的和传的一样');

  // 刷新以后还在。
  await page.reload();
  await page.waitForSelector(`section[data-item="${STEPS}"] .tcms-body`);
  check(await waitLoaded(section(STEPS), 4), '刷新以后图片还在');
  await section(STEPS).scrollIntoViewIfNeeded();
  await shot('e3-image');

  // 传太大的文件回 413，浏览器会记“加载资源失败”，是预期的。
  for (let i = errors.length - 1; i >= 0; i--) if (errors[i].includes('413')) errors.splice(i, 1);
  check(errors.length === 0, `控制台没有报错（包括 CSP）${errors.length ? '：' + errors.join('；') : ''}`);
  await browser.close();
})().catch((e) => { console.error(e); process.exit(1); });
