import test from 'node:test';
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { updateDemoLanguage } from '../lib/demo.js';

function player() {
  return { src: '', poster: '', pauses: 0, loads: 0,
    getAttribute(key) { return this[key]; },
    setAttribute(key, value) { this[key] = value; },
    pause() { this.pauses++; }, load() { this.loads++; } };
}
test('language switch selects matching media without autoplay or unrelated reloads', () => {
  const video = player();
  for (const language of ['en', 'zh', 'en']) {
    updateDemoLanguage(video, language);
    assert.equal(video.src, `/media/demo-${language}-v1.mp4`);
    assert.equal(video.poster, `/media/demo-${language}-v1.jpg`);
    for (const asset of [video.src, video.poster]) {
      assert.ok(existsSync(new URL(`..${asset}`, import.meta.url)));
    }
    const loads = video.loads;
    updateDemoLanguage(video, language);
    assert.equal(video.loads, loads, 'release refresh must not reset playback');
  }
  assert.equal(video.pauses, 3);
  assert.equal(video.loads, 3);
});
test('unknown language falls back to English, missing player is harmless', () => {
  const video = player();
  updateDemoLanguage(video, 'fr');
  assert.equal(video.src, '/media/demo-en-v1.mp4');
  assert.doesNotThrow(() => updateDemoLanguage(null, 'zh'));
});

test('the bilingual tour uses local screens and waits for user interaction', () => {
  const html = readFileSync(new URL('../index.html', import.meta.url), 'utf8');
  assert.match(html, /<dialog aria-labelledby="demo-title">/);
  assert.match(html, /class="tour".*data-en="App tour">查看演示/);
  assert.doesNotMatch(html, /autoplay|icon[.]png|demo-(en|zh)-v1/);
  const localMedia = [...html.matchAll(/(?:src|srcset|data-path)="(media[\/][^"]+)"/g)];
  assert.ok(localMedia.length >= 15);
  for (const [, asset] of localMedia) assert.ok(existsSync(new URL('../' + asset, import.meta.url)), asset);
  for (const id of ['features', 'demo', 'how', 'download', 'questions']) {
    assert.ok(html.includes('id="' + id + '"'));
  }
});
test('the website uses the shared generated design values', () => {
  assert.equal(readFileSync(new URL('../media/tokens.css', import.meta.url), 'utf8'),
    readFileSync(new URL('../../crates/native/src/dashboard/tokens.css', import.meta.url), 'utf8'));
});
