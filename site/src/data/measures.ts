// Copied from PERFORMANCE.md of the repository, "Position against SQLite".
export const statements: [string, number, number, number][] = [
  ['Window over all orders', 112.2, 72.9, 70.6],
  ['Join and group', 65.8, 50.4, 45.3],
  ['Filtered sum over a scan', 6.4, 8.3, 7.4],
  ['Sort of all orders', 46.2, 66.5, 67.2],
  ['Create an index', 42.3, 99.6, 103.1],
  ['Join, one row out of all orders', 19.6, 49.0, 50.3],
  ['First rows of a sort', 7.1, 16.8, 16.7],
  ['Count of distinct values', 3.4, 10.3, 10.3],
  ['IN with a subquery', 1.0, 4.7, 5.2],
  ['Insert 50,000 rows from a query', 9.7, 54.9, 48.1],
  ['Decimal sum over a scan', 10.8, 75.3, 40.0],
  ['Update 10,000 rows', 1.2, 14.3, 9.8],
  ['Delete 10,000 rows', 0.9, 11.9, 9.8],
];
// Measured by playground/examples/test_costs.rs.
export const costs: [string, string][] = [
  ['to start, connect a client and get its first answer', '1 ms'],
  ['for a test’s own copy of 50 tables, with an insert and a read', '60 µs'],
];
