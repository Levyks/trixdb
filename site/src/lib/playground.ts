import { autocompletion } from '@codemirror/autocomplete';
import { MySQL, PLSQL, sql } from '@codemirror/lang-sql';
import { HighlightStyle, syntaxHighlighting } from '@codemirror/language';
import { Compartment, Prec } from '@codemirror/state';
import { keymap } from '@codemirror/view';
import { tags } from '@lezer/highlight';
import { basicSetup, EditorView } from 'codemirror';
import { Engine, type Done, type Result, type Table } from './engine';

type Example = { id: string; mysql: boolean; sql: string };

const colors = HighlightStyle.define([
  { tag: [tags.keyword, tags.typeName, tags.modifier], color: 'var(--accent)' },
  { tag: [tags.string, tags.number, tags.bool, tags.null], color: 'var(--literal)' },
  { tag: tags.comment, color: 'var(--muted)' },
]);

function add<K extends keyof HTMLElementTagNameMap>(to: Element, tag: K, text = '', className = '') {
  const made = document.createElement(tag);
  made.textContent = text;
  if (className) made.className = className;
  to.append(made);
  return made;
}
const count = (n: number, one: string, many = `${one}s`) => `${n.toLocaleString('en')} ${n === 1 ? one : many}`;
const time = (ms: number) => (ms < 1 ? `${Math.max(1, Math.round(ms * 1000))} µs` : ms < 1000 ? `${ms.toFixed(1)} ms` : `${(ms / 1000).toFixed(1)} s`);

export function playground(box: HTMLElement) {
  const find = <T extends HTMLElement>(what: string) => box.querySelector<T>(what)!;
  const examples: Example[] = JSON.parse(find('[data-list]').textContent!);
  const answer = find('[data-answer]'), tables = find<HTMLDetailsElement>('[data-tables]');
  const run = find<HTMLButtonElement>('[data-run]'), menu = find<HTMLSelectElement>('[data-examples]');
  const label = run.innerHTML;
  const full = 'full' in box.dataset;
  const engine = new Engine();
  const language = new Compartment();
  let mysql = true;
  let running = false;
  let known: Table[] = [];
  let loaded = false;

  const speech = () => sql({
    dialect: mysql ? MySQL : PLSQL,
    upperCaseKeywords: true,
    schema: Object.fromEntries(known.map((t) => [t.name, t.columns])),
  });
  const host = find('[data-editor]');
  host.replaceChildren();
  const editor = new EditorView({
    parent: host,
    doc: examples[0].sql,
    extensions: [
      Prec.highest(keymap.of([{ key: 'Mod-Enter', run: () => (start(), true) }])),
      basicSetup, autocompletion(), language.of(speech()), syntaxHighlighting(colors), EditorView.lineWrapping,
      EditorView.contentAttributes.of({ 'aria-label': 'SQL' }),
    ],
  });

  function speak(next: boolean) {
    mysql = next;
    for (const b of box.querySelectorAll<HTMLElement>('[data-dialect]')) b.setAttribute('aria-pressed', String((b.dataset.dialect === 'mysql') === mysql));
    editor.dispatch({ effects: language.reconfigure(speech()) });
  }
  function write(text: string) {
    editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: text }, selection: { anchor: 0 }, scrollIntoView: true });
  }
  function say(text: string, className = 'empty') {
    answer.replaceChildren();
    add(answer, 'p', text, className);
  }

  function step(result: Result) {
    const part = add(answer, 'div', '', 'step');
    const said = add(part, 'div', '', 'said');
    const line = result.sql?.split('\n').map((l) => l.trim()).find((l) => l && !l.startsWith('--')) ?? '';
    add(said, 'code', line).title = result.sql ?? '';
    const { rows, columns, error } = result;
    const what = rows ? (result.more ? `first ${count(rows.length, 'row')}` : count(rows.length, 'row')) : result.affected !== undefined ? count(result.affected, 'row changed', 'rows changed') : error ? 'failed' : 'done';
    add(said, 'span', result.ms === undefined ? what : `${what} · ${time(result.ms)}`, error ? 'bad' : '');
    if (result.output) add(part, 'pre', result.output.join('\n'));
    if (error) {
      const code = error.state === null ? `ORA-${String(error.code).padStart(5, '0')}: ` : `ERROR ${error.code} (${error.state}): `;
      add(part, 'pre', error.text.startsWith('ORA-') ? error.text : code + error.text, 'bad');
    }
    if (!rows || !columns) return;
    // A plan is one long text, and reads better without a table around it.
    if (rows.length === 1 && columns.length === 1 && rows[0][0]?.includes('\n')) return void add(part, 'pre', rows[0][0]);
    if (!rows.length) return;
    const table = add(add(part, 'div', '', 'scroll'), 'table');
    const head = add(add(table, 'thead'), 'tr');
    for (const c of columns) add(head, 'th', c.name, c.number ? 'number' : '').scope = 'col';
    const body = add(table, 'tbody');
    for (const row of rows) {
      const line = add(body, 'tr');
      row.forEach((cell, i) => add(line, 'td', cell ?? 'NULL', cell === null ? (columns[i].number ? 'null number' : 'null') : columns[i].number ? 'number' : ''));
    }
  }

  function show({ done, tables: now }: Done) {
    answer.replaceChildren();
    if (!done.results.length) return say('There is no statement to run.');
    done.results.forEach(step);
    if (done.unsaved) add(answer, 'p', 'Not committed yet: only this session sees the changes. Run COMMIT or ROLLBACK.', 'note');
    // The answer one asked for is usually the last.
    const last = answer.querySelector('.step:last-of-type')!;
    const from = done.results.at(-1)!.error || done.results.length > 6 ? last : answer.firstElementChild!;
    answer.scrollTop += from.getBoundingClientRect().top - answer.getBoundingClientRect().top;
    list(now);
  }
  function list(now: Table[]) {
    known = now;
    tables.hidden = !now.length;
    tables.querySelector('summary')!.textContent = count(now.length, 'table or view', 'tables and views');
    const all = tables.querySelector('ul')!;
    all.replaceChildren();
    for (const t of now) {
      const item = add(all, 'li');
      add(item, 'b', t.name);
      add(item, 'span', ` ${t.columns.join(', ')}`);
      if (t.partitions.length) (add(item, 'br'), add(item, 'small', `${count(t.partitions.length, 'partition')}: ${t.partitions.join(', ')}`));
    }
    editor.dispatch({ effects: language.reconfigure(speech()) });
  }

  async function start() {
    if (running) return;
    running = true;
    run.textContent = 'Stop';
    const { from, to } = editor.state.selection.main;
    const text = from === to ? editor.state.doc.toString() : editor.state.sliceDoc(from, to);
    const wait = setTimeout(() => say(loaded ? 'Running…' : `Downloading TrixDB, ${box.dataset.size} MB…`), loaded ? 150 : 0);
    try {
      const done = await engine.run(mysql, text);
      loaded = true;
      clearTimeout(wait);
      show(done);
    } catch (error) {
      clearTimeout(wait);
      const stopped = (error as Error).message === 'Stopped.';
      say(stopped ? 'Stopped. The database started over, so its tables are gone.' : `TrixDB failed and started over: ${(error as Error).message}`, stopped ? 'empty' : 'empty bad');
      list([]);
    }
    running = false;
    run.innerHTML = label;
  }

  run.addEventListener('click', () => (running ? engine.stop() : start()));
  box.addEventListener('click', (e) => {
    const dialect = (e.target as Element).closest<HTMLElement>('[data-dialect]')?.dataset.dialect;
    if (dialect) speak(dialect === 'mysql');
  });
  menu.addEventListener('change', () => {
    const chosen = examples.find((x) => x.id === menu.value)!;
    (speak(chosen.mysql), write(chosen.sql));
  });
  editor.dom.addEventListener('input', () => (menu.value = ''));
  find('[data-reset]').addEventListener('click', () => {
    engine.stop();
    list([]);
    say('The database is empty.');
    if (loaded) engine.start();
  });
  const share = find('[data-share]');
  share.addEventListener('click', async () => {
    const link = new URL(document.querySelector<HTMLAnchorElement>('header nav a')!.href);
    link.hash = `${mysql ? 'mysql' : 'oracle'}:${encodeURIComponent(editor.state.doc.toString())}`;
    await navigator.clipboard.writeText(link.href);
    share.textContent = 'Copied';
    setTimeout(() => (share.textContent = 'Copy link'), 1400);
  });

  if (!full) return;
  const fromLink = () => {
    const [, dialect, text] = location.hash.match(/^#(mysql|oracle):([^]*)$/) ?? [];
    if (!dialect) return;
    try { write(decodeURIComponent(text)); } catch { return; }
    (speak(dialect === 'mysql'), (menu.value = ''));
  };
  addEventListener('hashchange', fromLink);
  fromLink();
  engine.start().then(() => (loaded = true), () => {});
}
