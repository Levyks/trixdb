// The guides are files of the repository, read on GitHub too. This is their
// order and what each is for.
export const guides = [
  { title: 'Start', items: [
    ['getting-started', 'Your first queries', 'From an empty project to a row, in both dialects.'],
    ['testing', 'Replace Testcontainers', 'A database for each test, without Docker, in Rust.'],
    ['network', 'Connect over the network', 'With the MySQL or Oracle driver you already have.'],
  ] },
  { title: 'Languages', items: [
    ['java', 'Java', 'JDBC, Spring, Flyway, and the drivers of MySQL and Oracle.'],
    ['dotnet', '.NET', 'ADO.NET, Entity Framework Core, and ODP.NET.'],
  ] },
  { title: 'Use', items: [
    ['dialects', 'Two dialects, one database', 'What belongs to a session, and what to a table.'],
    ['partitions', 'Partitions', 'Tables in parts that come and go by themselves.'],
    ['transactions', 'Transactions', 'Isolation, locks, savepoints and failed commits.'],
    ['storage', 'Files and memory', 'Where the data is, and what you can set.'],
  ] },
  { title: 'Reference', items: [
    ['mysql', 'MySQL', 'What works, and how it answers.'],
    ['oracle', 'Oracle', 'SQL, PL/SQL and the dictionary.'],
    ['limits', 'Known limits', 'What TrixDB cannot do yet.'],
  ] },
].map((g) => ({ title: g.title, items: g.items.map(([file, title, note]) => ({ file, slug: file, title, note })) }));
