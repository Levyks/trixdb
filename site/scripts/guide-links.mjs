// The guides are written to be read on GitHub too, so their links point at
// files. This turns them into links of the site, or of the repository.
import { posix } from 'node:path';

/** Where the guides are, from the root of the repository. */
export const folder = 'docs';
const repo = 'https://github.com/Levyks/trixdb/blob/master/';

export function guideLinks({ base }) {
  const root = base.endsWith('/') ? base : `${base}/`;
  const link = (url) => {
    if (/^(playground|performance)$/.test(url)) return `${root}${url}/`;
    const guide = url.match(/^(?:\.\/)?([\w.-]+)\.md(#.*)?$/);
    if (!guide) return repo + posix.join(folder, url);
    return `${root}guides/${slug(guide[1])}/${guide[2] ?? ''}`;
  };
  const visit = (node, at, parent) => {
    // Lines that only `cargo test` needs.
    if (node.type === 'code' && node.lang?.startsWith('rust')) node.value = node.value.replace(/^# .*\n?|^#\n?/gm, '');
    // A block of SQL can be tried, in the dialect that follows its language.
    if (node.type === 'code' && node.lang === 'sql' && node.meta) {
      const href = `${root}playground/#${node.meta}:${encodeURIComponent(node.value)}`;
      const name = { mysql: 'MySQL', oracle: 'Oracle' }[node.meta];
      parent.children.splice(at + 1, 0, { type: 'html', value: `<p class="try"><a href="${href}">Run it in the playground</a><span>${name}</span></p>` });
    }
    if (node.type === 'link' && !/^(https?:|#|mailto:)/.test(node.url)) node.url = link(node.url);
    // `rust,ignore` means something to rustdoc and nothing to a reader.
    if (node.type === 'code' && node.lang) node.lang = node.lang.split(',')[0];
    for (let i = 0; i < (node.children?.length ?? 0); i++) visit(node.children[i], i, node);
  };
  return (tree) => visit(tree);
}

export const slug = (name) => name.replaceAll('.', '-').toLowerCase();
