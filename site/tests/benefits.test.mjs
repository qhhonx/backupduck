import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';

const html = readFileSync(new URL('../index.html', import.meta.url), 'utf8').replaceAll('\u00a0', ' ');
const cover = html.match(/<a href="#benefits"[^>]*>([\s\S]*?)<\/a>/)[1];
const rows = html.match(/id="benefits"[\s\S]*?<dl>([\s\S]*?)<\/dl>/)[1];

test('the cover and comparison share three Pixel groups in both languages', () => {
  assert.equal((rows.match(/<dt\b/g) || []).length, 3);
  for (const part of [cover, rows]) {
    assert.match(part, /Pixel 2 至 5/);
    assert.match(part, /Pixel 2–5/);
    assert.match(part, /Pixel 5a/);
    assert.doesNotMatch(part, /Pixel 3a|Pixel 2 \/ 3/);
  }
  assert.match(cover, /Free unlimited backups.*Original quality.*Storage saver/);
  assert.match(cover, /初代 Pixel.*原始画质.*省空间模式.*免费不限量/);
  assert.match(rows, /Pixel \/ Pixel XL.*Original quality · Free and unlimited.*原始画质 · 免费不限量/);
  assert.match(rows, /Pixel 2–5.*Storage saver · Free and unlimited.*省空间模式 · 免费不限量/);
  assert.match(rows, /Pixel 5a and later.*Both use account storage.*两种画质都占用账号空间/);
});
