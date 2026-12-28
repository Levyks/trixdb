// The database runs here, so a slow query never holds up the page.
// @ts-ignore: made by scripts/engine.mjs
import init, { Playground } from '../engine/trixdb.js';
// @ts-ignore
import wasm from '../engine/trixdb_bg.wasm?url';

const ready = init({ module_or_path: wasm }).then(() => new Playground());

ready.then(() => postMessage({ ready: true }), (error) => postMessage({ failed: String(error) }));

onmessage = async ({ data }: MessageEvent<{ mysql: boolean; sql: string }>) => {
  const database = await ready;
  try {
    const done = JSON.parse(database.run(data.mysql, data.sql));
    postMessage({ done, tables: JSON.parse(database.tables()) });
  } catch (error) {
    // After a panic nothing in its memory can be trusted.
    postMessage({ failed: String(error) });
  }
};
