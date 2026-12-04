// 把扩展的内容脚本拼成等价的油猴脚本：node browser-ext/tools/build-userscript.mjs [--check]
import { readFileSync, writeFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
export const PARTS = ['core/normalize.js', 'core/layout.js', 'core/timeline.js', 'content/overlay.js', 'userscript/entry.js'];
export const OUT = join(root, 'dist', 'danmaku-companion.user.js');

// 统一换行，避免 git autocrlf 检出后误报过期。
export const lf = (s) => s.replace(/\r\n/g, '\n');

export function buildUserscript() {
  const header = lf(readFileSync(join(root, 'userscript', 'header.js'), 'utf8')).trimEnd();
  const body = PARTS.map((p) => `// ---- ${p} ----\n` + lf(readFileSync(join(root, p), 'utf8')).trimEnd()).join('\n\n');
  return `${header}\n// 本文件由 browser-ext/tools/build-userscript.mjs 生成，请改源文件后重新生成。\n\n${body}\n`;
}

if (process.argv[1] && fileURLToPath(import.meta.url) === process.argv[1]) {
  const text = buildUserscript();
  if (process.argv.includes('--check')) {
    if (lf(readFileSync(OUT, 'utf8')) !== text) {
      console.error('dist/danmaku-companion.user.js 过期，请重新运行 build-userscript.mjs');
      process.exit(1);
    }
    console.log('userscript up to date');
  } else {
    writeFileSync(OUT, text);
    console.log('wrote', OUT);
  }
}
