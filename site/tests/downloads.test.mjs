import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';

const html = readFileSync(new URL('../index.html', import.meta.url), 'utf8');
const cards = [...html.matchAll(/<article>([\s\S]*?)<\/article>/g)].map(match => match[1]);

test('iPhone and Mac offer the shared store listing and public beta without JavaScript', () => {
  for (const platform of ['iPhone', 'Mac']) {
    const card = cards.find(section => section.includes('<h3>' + platform + '</h3>'));
    assert.ok(card.includes('class="action" href="https://apps.apple.com/app/backupduck/id6818351180"'));
    assert.ok(card.includes('href="https://testflight.apple.com/join/wGBxuQKT"'));
    assert.equal(card.includes('id="download-mac"'), platform === 'Mac');
  }
});
test('direct installers retain their own release fallbacks and guide', () => {
  for (const platform of ['mac','android']) {
    const matches = cards.filter(card => card.includes('id="download-' + platform + '"'));
    assert.equal(matches.length, 1);
    assert.ok(matches[0].includes('href="https://github.com/qhhonx/backupduck/releases"'));
  }
  assert.ok(html.includes('https://github.com/qhhonx/backupduck/blob/main/docs/installation.md'));
});
