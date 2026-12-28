// Compiles TrixDB to WebAssembly, into src/engine.
//   WASM_BINDGEN=path/to/wasm-bindgen node scripts/engine.mjs
import { execFileSync } from 'node:child_process';
import { readFileSync, rmSync, statSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const site = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const crate = join(site, 'playground');
const target = process.env.CARGO_TARGET_DIR ?? join(crate, 'target');
const tool = process.env.WASM_BINDGEN ?? 'wasm-bindgen';
const wanted = readFileSync(join(crate, 'Cargo.toml'), 'utf8').match(/^wasm-bindgen = "=(.*)"/m)[1];

let version = '';
try { version = execFileSync(tool, ['--version'], { encoding: 'utf8' }); } catch {}
if (!version.includes(wanted)) {
  console.error(`needs wasm-bindgen ${wanted}: cargo install wasm-bindgen-cli --version ${wanted} --locked`);
  process.exit(1);
}
const run = (program, args, env) => execFileSync(program, args, { cwd: crate, stdio: 'inherit', env: { ...process.env, ...env } });
// Parsing and planning are recursive, and a browser gives 1 MB unless asked.
run('cargo', ['build', '--release', '--locked', '--target', 'wasm32-unknown-unknown'], { RUSTFLAGS: '-C link-arg=-zstack-size=4194304' });
const out = join(site, 'src/engine');
rmSync(out, { recursive: true, force: true });
run(tool, ['--target', 'web', '--no-typescript', '--remove-name-section', '--remove-producers-section', '--out-dir', out, '--out-name', 'trixdb',
  join(target, 'wasm32-unknown-unknown/release/trixdb_playground.wasm')]);
console.log(`${(statSync(join(out, 'trixdb_bg.wasm')).size / 1e6).toFixed(1)} MB`);
