# The TrixDB website

Astro and plain CSS, in the style of [sagui's](https://levyks.github.io/sagui/) and
[Queria's](https://levyks.github.io/queria/) websites, with TrixDB itself compiled to WebAssembly.

```powershell
npm install
npm run engine   # TrixDB for the browser, into src/engine
npm run dev      # http://localhost:4323
npm run build    # dist/; SITE_BASE=/trixdb for a sub-path
npm run check    # follows every link of dist/, opens every page in Chrome or Edge, and
                 # runs every example of the playground there
```

- Guides are read from `../docs`. `src/data/guides.ts` has their order. A block marked `sql mysql` or
  `sql oracle` gets a link that runs it in the playground.
- `playground/` is a workspace of its own: one database with a MySQL and an Oracle session. Its
  examples are in `playground/sql`. `cargo test` there runs the examples, and every Rust program and
  SQL statement of the guides. It does not run the samples in Java and C#.
- `src/data/measures.ts` repeats numbers of `../PERFORMANCE.md`.

`.github/workflows/site.yml` tests, builds and checks the site for every change, and publishes it from
the master branch.
