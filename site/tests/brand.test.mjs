import test from 'node:test';
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {createHash} from 'node:crypto';

const read = path => readFileSync(new URL(path, import.meta.url));
test('site branding uses the native app icon and leaves the photo cover intact', () => {
  const icon = read('../icon.png');
  assert.deepEqual(icon, read('../../apps/macos/BackupDuck/Assets.xcassets/AppIcon.appiconset/icon-256@1x.png'));
  const src = 'icon.png?v=' + createHash('sha256').update(icon).digest('hex').slice(0, 10);
  for (const file of ['index.html', 'privacy.html', 'subscription-terms.html']) {
    const html = read('../' + file).toString();
    const favicon = html.match(/<link rel="icon"[^>]*href="([^"]+)"/);
    assert.equal(favicon?.[1], src, file);
  }
  const home = read('../index.html').toString();
  for (const region of ['header', 'footer']) {
    const section = home.split('<' + region)[1].split('</' + region + '>')[0];
    assert.equal(section.match(/class="brand"[^>]*><img src="([^"]+)"/)?.[1], src);
  }
  assert.match(home, /class="current" src="media\/alps\.webp"/);
});
