// The scripts are in playground/sql, where a test runs all of them.
const files = import.meta.glob('../../playground/sql/*.sql', { query: '?raw', import: 'default', eager: true }) as Record<string, string>;
const about: [string, string][] = [
  ['mysql-shop', 'A small shop'],
  ['mysql-partitions', 'A partition for each month'],
  ['mysql-intervals', 'Partitions that appear by themselves'],
  ['mysql-programs', 'A procedure and a trigger'],
  ['oracle-tour', 'CONNECT BY, NVL, DECODE and (+)'],
  ['oracle-plsql', 'PL/SQL'],
  ['oracle-partitions', 'Interval partitions'],
  ['both', 'One table for both dialects'],
];
export const examples = about.map(([id, title]) => ({
  id, title, mysql: !id.startsWith('oracle'), sql: files[`../../playground/sql/${id}.sql`].replaceAll('\r\n', '\n').trimEnd(),
}));
