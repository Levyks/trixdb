// Quiet on purpose: names in plain text, and colour only for what one scans for.
const theme = (name, type, c) => ({
  name,
  type,
  colors: { 'editor.background': c.back, 'editor.foreground': c.text },
  tokenColors: [
    { settings: { foreground: c.text } },
    { scope: ['comment', 'punctuation.definition.comment'], settings: { foreground: c.comment } },
    { scope: ['string', 'constant.character', 'punctuation.definition.string'], settings: { foreground: c.string } },
    { scope: ['constant.numeric', 'constant.language', 'entity.name.type.enum'], settings: { foreground: c.number } },
    { scope: ['keyword', 'storage', 'keyword.other'], settings: { foreground: c.keyword } },
    { scope: ['keyword.operator', 'punctuation', 'meta.brace'], settings: { foreground: c.dim } },
    { scope: ['entity.name.function', 'support.function', 'entity.name.function.macro'], settings: { foreground: c.call } },
    { scope: ['entity.name.type', 'support.type', 'entity.name.section', 'support.type.property-name'], settings: { foreground: c.type } },
  ],
});

export const codeLight = theme('trixdb-light', 'light', {
  back: '#ffffff', text: '#17171b', dim: '#75767f', comment: '#80818b',
  keyword: '#1d5bbf', string: '#9a5a12', number: '#9a5a12', call: '#6a3fa0', type: '#17171b',
});
export const codeDark = theme('trixdb-dark', 'dark', {
  back: '#1f1f25', text: '#e9e9ef', dim: '#9695a3', comment: '#83828f',
  keyword: '#93bbff', string: '#e8b06b', number: '#e8b06b', call: '#c9b0f2', type: '#e9e9ef',
});
