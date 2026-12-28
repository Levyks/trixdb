export type Result = {
  sql?: string; ms?: number; affected?: number; output?: string[];
  columns?: { name: string; number: boolean }[]; rows?: (string | null)[][]; more?: boolean;
  error?: { code: number; state: string | null; text: string };
};
export type Table = { name: string; columns: string[]; partitions: string[] };
export type Done = { done: { results: Result[]; unsaved: boolean }; tables: Table[] };

/** One database in a worker. Stopping it is the only way to stop a query, and takes the data along. */
export class Engine {
  #worker?: Worker;
  #ready?: Promise<void>;
  #finish?: (value: Done | Error) => void;

  start() {
    return (this.#ready ??= new Promise((done, fail) => {
      const worker = (this.#worker = new Worker(new URL('./worker.ts', import.meta.url), { type: 'module' }));
      const failed = (why: string) => {
        this.stop(new Error(why));
        fail(new Error(why));
      };
      worker.onerror = (e) => failed(e.message || 'The database could not be loaded.');
      worker.onmessage = ({ data }) => {
        if (data.ready) done();
        else if (data.failed) failed(data.failed);
        else this.#settle(data);
      };
    }));
  }

  async run(mysql: boolean, sql: string): Promise<Done> {
    await this.start();
    const answer = new Promise<Done | Error>((done) => (this.#finish = done));
    this.#worker!.postMessage({ mysql, sql });
    const value = await answer;
    if (value instanceof Error) throw value;
    return value;
  }

  stop(why = new Error('Stopped.')) {
    this.#worker?.terminate();
    this.#worker = this.#ready = undefined;
    this.#settle(why);
  }

  #settle(value: Done | Error) {
    this.#finish?.(value);
    this.#finish = undefined;
  }
}
