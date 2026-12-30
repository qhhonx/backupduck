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
  assert.doesNotMatch(html, /autoplay|demo-(en|zh)-v1/);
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

test('feature panels have distinct screens and localized Pixel storage guidance', () => {
  const html = readFileSync(new URL('../index.html', import.meta.url), 'utf8');
  const panels = [...html.matchAll(/<details[^>]* name="feature" data-screen="([^"]+)">([\s\S]*?)<\/details>/g)];
  const screens = [...html.matchAll(/<div class="slide[^"]*" data-screen="([^"]+)">/g)];
  assert.deepEqual(panels.map(p => p[1]), ['backup', 'storage', 'live', 'folders', 'gallery']);
  assert.deepEqual(screens.map(s => s[1]).sort(), panels.map(p => p[1]).sort());
  const cleanup = panels[1][2];
  for (const phrase of ['Auto cleanup (experimental)', 'Accessibility access', '自动回收（实验）', '无障碍权限']) {
    assert.ok(cleanup.includes(phrase));
  }
  for (const lang of ['zh', 'en']) {
    const asset = 'media/pixel-storage-' + lang + '.webp';
    assert.ok(html.includes((lang === 'en' ? 'data-src' : 'src') + '="' + asset + '"'));
    assert.ok(existsSync(new URL('../' + asset, import.meta.url)));
  }
});

test('Live Photos compare motion and Mac folders show the localized folder browser', () => {
  const html = readFileSync(new URL('../index.html', import.meta.url), 'utf8');
  const live = html.match(/<div class="slide motion" data-screen="live">([\s\S]*?)<\/video>/)[1];
  assert.match(live, /<video[^>]*playsinline muted preload="none"/);
  assert.match(live, /poster="media\/live-pair\.webp" src="media\/live-pair\.mp4"/);
  assert.match(html, /<button[^>]+aria-controls="motion-pair"/);
  const folders = html.match(/<div class="slide" data-screen="folders">([\s\S]*?)<\/div>/)[1];
  for (const [prefix, lang] of [['', 'zh'], ['data-', 'en']]) {
    const path = 'media/mac-folders-' + lang + '.webp';
    assert.ok(folders.includes(prefix + 'src="' + path + '"'));
    assert.ok(folders.includes(prefix + 'href="' + path + '"'));
  }
  assert.match(html, /data-tour="library".*library-zh\.webp/);
});
