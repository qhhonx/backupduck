document.documentElement.classList.add("js");
const one = selector => document.querySelector(selector);
const all = selector => Array.from(document.querySelectorAll(selector));
const localized = all("[data-en]").map(element => [element, element.textContent]);
const attributes = [["label","aria-label"], ["src","src"], ["alt","alt"], ["href","href"]].flatMap(
  ([key, attr]) => all("[data-" + key + "]").map(element => [element, attr, element.getAttribute(attr), element.dataset[key]])
);
let en = false;
const title = document.title;
const choose = (zh, english) => en ? english : zh;
let release;
function showDownloads() {
  if (!release) return;
  const {version, mac, android} = release;
  for (const [id, href, text] of [
    ["mac",mac,choose("下载 ZIP","Download ZIP")],
    ["android",android,choose("下载 APK","Download APK")]
  ]) {
    const link = one("#download-" + id);
    link.href = href;
    link.querySelector("span").textContent = text;
  }
  one("#release-status").textContent = choose("Mac ZIP 与 Android APK · v","Mac ZIP and Android APK · v") + version;
}
function render() {
  document.documentElement.lang = choose("zh-Hans", "en");
  document.title = choose(title, "BackupDuck — Back up photos and videos from iPhone or Mac to Pixel");
  for (const [element, chinese] of localized) element.textContent = choose(chinese, element.dataset.en);
  for (const [element, attr, zh, english] of attributes) element.setAttribute(attr, choose(zh, english));
  one("#language").setAttribute("aria-label", choose("Switch to English","切换至简体中文"));
  one("#terms").href = "subscription-terms.html" + choose("#zh-hans","");
  showDownloads();
}
try {
  const locale = new URLSearchParams(location.search).get("lang") || localStorage.getItem("language");
  en = locale ? locale === "en" : location.protocol !== "file:" && !navigator.language.startsWith("zh");
} catch {}
one("#language").onclick = () => {
  en = !en;
  try { localStorage.setItem("language", choose("zh", "en")); } catch {}
  render();
};
render();

async function loadRelease() {
  try {
    const offline = location.protocol === "file:";
    const meta = offline ? {version:one('[name="release-version"]')?.content} :
      await fetch("releases.json", {signal:AbortSignal.timeout(8000)}).then(response => response.json());
    if (!/^\d+\.\d+\.\d+(?:-(alpha|beta|rc)\.\d+)?$/.test(meta.version)) return;
    const prefix = "https://github.com/qhhonx/backupduck/releases/download/v" + meta.version + "/BackupDuck-" + meta.version + "-arm64.";
    const mac = prefix + "zip", android = prefix + "apk";
    if (!offline && (meta.mac !== mac || meta.android !== android)) return;
    release = {version: meta.version, mac, android};
    showDownloads();
  } catch { /* Keep the public release links when metadata is unavailable. */ }
}
loadRelease();

const toggle = one(".menu");
function menu(open) {
  toggle.setAttribute("aria-expanded", String(open));
  one("nav").classList.toggle("open",open);
}
toggle.onclick = () => menu(toggle.getAttribute("aria-expanded") !== "true");
document.addEventListener("click", event => {
  if (!toggle.contains(event.target)) menu(false);
});
document.addEventListener("keydown", event => {
  if (event.key === "Escape" && one("nav.open")) { menu(false); toggle.focus(); }
});

const previews = all(".album button"), photos = all(".landscapes img");
let selection = 0;
async function selectPhoto(index) {
  const photo = photos[index];
  selection = index;
  if (!photo.hasAttribute("src")) photo.src = photo.dataset.path;
  try { await photo.decode(); } catch { return; }
  if (index !== selection) return;
  previews.forEach((button,i) => {
    button.setAttribute("aria-pressed", String(index === i));
    photos[i].classList.toggle("current",i === index);
  });
}
previews.forEach((button,i) => {
  button.onclick = () => selectPhoto(i);
  button.onkeydown = event => {
    if (!["ArrowRight","ArrowLeft"].includes(event.key)) return;
    const next = (i + (event.key === "ArrowRight" ? 1 : -1) + previews.length) % previews.length;
    previews[next].focus();
    selectPhoto(next);
  };
});

const motion = one("#motion-pair");
const playback = one(".playback");
function playComparison() {
  motion.play().catch(error => {
    if (error.name !== "AbortError" && motion.error) showVideoLink();
  });
}
function showVideoLink() {
  playback.hidden = true;
  one(".motion-file").classList.add("visible");
}
motion.onerror = showVideoLink;
motion.onplay = () => playback.dataset.state = "pause";
motion.onpause = () => playback.dataset.state = motion.currentTime ? "resume" : "play";
motion.onended = () => playback.dataset.state = "replay";
playback.onclick = () => motion.paused ? playComparison() : motion.pause();
motion.onclick = () => playback.click();
document.addEventListener("visibilitychange", () => {
  if (document.hidden) motion.pause();
});

const slides = all(".exhibit .slide");
const chapters = all(".chapters details");
chapters.forEach(chapter => {
  chapter.ontoggle = () => {
    if (chapter.dataset.screen === "live") {
      if (!chapter.open) {
        motion.pause();
        if (motion.currentTime) motion.currentTime = 0;
        playback.dataset.state = "play";
      } else if (!matchMedia("(prefers-reduced-motion: reduce)").matches) {
        playComparison();
      }
    }
    if (!chapter.open) return;
    chapters.forEach(other => { if (chapter !== other) other.open = false; });
    slides.forEach(slide => slide.classList.toggle("current", slide.dataset.screen === chapter.dataset.screen));
  };
});

const dialog = one("dialog");
const story = [
  ["library","选择照片和视频","Choose photos and videos","在图库里选择要传的照片和视频，或在「备份」页批量备份以前的照片。","Select photos and videos in your library, or open Backup to send earlier photos in a batch."],
  ["backup","查看传输进度","Track transfers","在「备份」页查看正在传输的照片和视频。开启自动备份后，新照片和视频会自动加入。","Open Backup to see what’s transferring. Turn on automatic backup to include new photos and videos."],
  ["gallery","查看 Pixel 相册","Check your Pixel gallery","左边是 iPhone 的备份记录，右边是 Pixel 相册里的同一张照片。云端备份进度请看 Google 相册。","The iPhone on the left shows the backup record. The Pixel on the right shows the same photo in its gallery. Check Google Photos for cloud backup status."]
];
let current = 0;
function step(index) {
  current = index;
  const [image,zh,english,body,translation] = story[index];
  const source = one('[data-tour="' + image + '"]') || slides.find(item => item.dataset.screen === image);
  const slide = source.cloneNode(true);
  slide.classList.add("current");
  slide.querySelectorAll("img").forEach(img => img.loading = "eager");
  one(".screen").replaceChildren(slide);
  one(".count").textContent = choose("界面示例","App tour") + "   ·   0" + (index+1) + " / 03";
  one("#demo-title").textContent = choose(zh,english);
  one(".story p").textContent = choose(body,translation);
  one(".back").disabled = index === 0;
  one(".next").textContent = index === story.length-1 ? choose("完成","Done") : choose("下一步","Next");
}
one(".tour").onclick = event => {
  if (!dialog.showModal) return;
  event.preventDefault();
  motion.pause();
  step(0);
  dialog.showModal();
};
one(".next").onclick = () => current === story.length-1 ? dialog.close() : step(current+1);
one(".back").onclick = () => step(current-1);
one(".close").onclick = () => dialog.close();
dialog.onkeydown = event => {
  if (event.key === "ArrowLeft" && current) step(current-1);
  if (event.key === "ArrowRight" && current < story.length-1) step(current+1);
};
dialog.onclick = event => { if (event.target === dialog) dialog.close(); };
