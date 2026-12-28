// Checks the built site: that no link leads nowhere, and in a real browser, wide and
// narrow, that no page logs an error or scrolls sideways. Then it runs every example of the
// playground there.
//   node scripts/check.mjs                          dist, served here
//   node scripts/check.mjs http://localhost:4321/   a running server, without the links
//   ... [--shots folder path...]                    also keeps pictures of those pages
import { existsSync } from 'node:fs';
import { mkdir, readFile, readdir, writeFile } from 'node:fs/promises';
import { createServer } from 'node:http';
import { dirname, extname, join, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { launch } from './browser.mjs';

const site = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const dist = join(site, 'dist');
const args = process.argv.slice(2);
const shots = args.indexOf('--shots');
const folder = shots >= 0 ? args[shots + 1] : null;
let paths = shots >= 0 ? args.slice(shots + 2) : [];
let root = args[0]?.startsWith('http') ? args[0] : null;
let failed = 0;
let server;

/** The folder the site was built for, such as `/queria/`. */
const base = async () => (await readFile(join(dist, 'index.html'), 'utf8')).match(/class="home" href="([^"]*)"/)[1].replace(/\/?$/, '/');
const inDist = (path, at) => {
  const file = resolve(dist, './' + decodeURIComponent(path.slice(at.length)));
  if (!path.startsWith(at) && path + '/' !== at) return null;
  if (file !== dist && !file.startsWith(dist + sep)) return null;
  return extname(file) ? file : join(file, 'index.html');
};

async function links(at) {
  const pages = new Map();
  for (const entry of await readdir(dist, { recursive: true })) {
    if (entry.endsWith('.html')) pages.set(join(dist, entry), await readFile(join(dist, entry), 'utf8'));
  }
  const wrong = new Set();
  let count = 0;
  for (const [page, text] of pages) {
    const from = page.slice(dist.length + 1).replaceAll(sep, '/');
    for (const [, found] of text.matchAll(/(?:href|src)="([^"]+)"/g)) {
      const url = found.replaceAll('&amp;', '&');
      const ours = url.match(/^https:\/\/github\.com\/Levyks\/trixdb\/(?:blob|tree)\/master\/([^#]*)/);
      if (/^[a-z]+:/.test(url) && !ours) continue;
      count++;
      const [path, hash] = url.split('#');
      // What follows a link to the playground is a program.
      const anchor = path.endsWith('/playground/') ? '' : hash;
      const file = ours ? join(site, '..', ours[1]) : path ? inDist(path, at) : page;
      if (!file || !existsSync(file)) wrong.add(`${from}: ${url} leads nowhere`);
      else if (!ours && anchor && !pages.get(file)?.includes(`id="${anchor}"`)) wrong.add(`${from}: ${url} has no such heading`);
    }
  }
  for (const line of wrong) console.log(line);
  failed += wrong.size;
  console.log(`${count} links on ${pages.size} pages, ${wrong.size} wrong`);
}

if (!root) {
  const at = await base();
  await links(at);
  const types = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.wasm': 'application/wasm', '.json': 'application/json', '.svg': 'image/svg+xml', '.png': 'image/png', '.woff2': 'font/woff2' };
  server = createServer(async (request, response) => {
    const file = inDist(new URL(request.url, 'http://x').pathname, at);
    if (!file || !existsSync(file)) return response.writeHead(404).end();
    response.writeHead(200, { 'Content-Type': types[extname(file)] ?? 'application/octet-stream' });
    response.end(await readFile(file));
  });
  await new Promise((done) => server.listen(0, '127.0.0.1', done));
  root = `http://127.0.0.1:${server.address().port}${at}`;
}
if (folder) await mkdir(folder, { recursive: true });

const visit = `(async () => {
  await new Promise((r) => setTimeout(r, 50));
  const page = document.documentElement;
  return page.scrollWidth - page.clientWidth;
})()`;

/** Uses the playground as a person would, and looks at what is shown. */
async function playground(tab, root) {
  const problems = [];
  const said = () => tab.run(`document.querySelector('[data-answer]').innerText`);
  const until = async (what, why) => {
    for (let i = 0; i < 600; i++) {
      if (await tab.run(what)) return true;
      await new Promise((r) => setTimeout(r, 50));
    }
    problems.push(`${why}: ${await said()}`);
  };
  const idle = `document.querySelector('[data-run]').textContent.startsWith('Run')`;
  const run = async (why) => {
    await tab.run(`document.querySelector('[data-run]').click()`);
    await until(idle, `${why} does not end`);
    return tab.run(`({ steps: document.querySelectorAll('.step').length, tables: document.querySelectorAll('.answer table').length, bad: [...document.querySelectorAll('.answer .bad')].map((e) => e.textContent) })`);
  };
  await tab.send('Emulation.setDeviceMetricsOverride', { width: 1360, height: 900, deviceScaleFactor: 1, mobile: false });
  for (const page of ['', 'playground/']) {
    await tab.open(new URL(page, root).href);
    const examples = await tab.run(`JSON.parse(document.querySelector('[data-list]').textContent).map((e) => e.id)`);
    for (const id of examples) {
      await tab.run(`(() => { const menu = document.querySelector('[data-examples]'); menu.value = '${id}'; menu.dispatchEvent(new Event('change')); })()`);
      const { steps, tables, bad } = await run(id);
      // This one ends with an error on purpose.
      const wanted = id === 'mysql-programs' ? 'Not enough left' : undefined;
      if (steps < 2 || tables < 1 || (wanted ? !bad.at(-1)?.includes(wanted) : bad.length)) problems.push(`${page || 'home'} ${id}: ${steps} steps, ${tables} tables, ${bad}`);
    }
    if (!(await tab.run(`document.querySelector('[data-tables] li b') !== null`))) problems.push(`${page || 'home'}: no tables are listed`);
  }
  // A link with a program, and a statement that has to be stopped.
  const link = (dialect, sql) => tab.run(`location.hash = '#${dialect}:' + encodeURIComponent(${JSON.stringify(sql)}); new Promise((r) => setTimeout(r, 100))`);
  await link('oracle', "SELECT NVL('', 'from a link') AS x FROM dual");
  await run('a link');
  if (!(await said()).includes('from a link')) problems.push(`a link does not run: ${await said()}`);
  await link('mysql', 'WITH RECURSIVE n AS (SELECT 1 AS i UNION ALL SELECT i + 1 FROM n WHERE i < 1000) SELECT COUNT(*) FROM n a, n b, n c, n d');
  await tab.run(`document.querySelector('[data-run]').click()`);
  await until(`document.querySelector('[data-answer]').innerText.includes('Running')`, 'nothing says that a query runs');
  await tab.run(`document.querySelector('[data-run]').click()`);
  await until(`document.querySelector('[data-answer]').innerText.includes('Stopped')`, 'a query cannot be stopped');
  await link('mysql', 'SELECT 6 * 7');
  await run('after a stop');
  if (!(await said()).includes('42')) problems.push(`nothing works after a stop: ${await said()}`);
  const before = await tab.run('document.documentElement.dataset.theme');
  await tab.run(`document.getElementById('theme').click()`);
  if (before === (await tab.run('document.documentElement.dataset.theme'))) problems.push('the theme does not change');
  return [...problems, ...tab.problems];
}

const browser = await launch();
try {
  if (!paths.length) {
    const index = await (await fetch(new URL('search.json', root))).json();
    const home = new URL(root).pathname;
    paths = [...new Set(['', 'performance/', 'playground/', ...index.map((e) => e.href.split('#')[0].slice(home.length))])];
  }
  const sizes = [['wide', 1360, 900], ['phone', 390, 844]];
  const jobs = sizes.flatMap((size) => paths.map((path) => [path, ...size]));
  await browser.each(jobs, async (tab, [path, name, width, height]) => {
    await tab.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: name === 'phone' });
    await tab.open(new URL(path, root).href);
    const wide = await tab.run(visit);
    const problems = [...tab.problems];
    if (wide > 0) problems.push(`scrolls ${wide}px sideways`);
    if (problems.length) (failed++, console.log(`${name} /${path}\n  ${problems.join('\n  ')}`));
    if (folder) {
      const tall = Math.min(await tab.run('document.documentElement.scrollHeight'), 5000);
      const { data } = await tab.send('Page.captureScreenshot', { captureBeyondViewport: true, clip: { x: 0, y: 0, width, height: tall, scale: 1 } });
      await writeFile(join(folder, `${name}-${path.replaceAll('/', '_') || 'home'}.png`), Buffer.from(data, 'base64'));
    }
  });
  if (!folder) {
    await browser.each([0], async (tab) => {
      const problems = await playground(tab, root);
      for (const problem of problems) (failed++, console.log(`playground: ${problem}`));
      if (!problems.length) console.log('every example runs in the browser');
    });
  }
} finally {
  await browser.close();
  server?.close();
}
console.log(failed ? `${failed} problems` : `${paths.length} pages are fine, wide and on a phone`);
process.exit(failed ? 1 : 0);
