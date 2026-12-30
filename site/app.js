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
  document.title = choose(title, "BackupDuck — Photo backup from iPhone and Mac to Pixel");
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

const slides = all(".exhibit .slide");
const chapters = all(".chapters details");
chapters.forEach((chapter,i) => {
  chapter.ontoggle = () => {
    if (!chapter.open) return;
    chapters.forEach(other => { if (chapter !== other) other.open = false; });
    slides.forEach((slide,j) => slide.classList.toggle("current",i === j));
  };
});

const dialog = one("dialog");
const story = [
  [0,"选择要备份的照片","Choose your photos","在图库里选择照片。想把以前的照片一起传过去，可以打开「备份」开始整批备份。","Select individual pictures in the library or start a backup of earlier photos from the Backup tab."],
  [1,"查看传输进度","Check the transfer","连好 Pixel 后，可以在「备份」里看正在传的照片。开启自动备份后，新照片也会加入。","After connecting your Pixel, check progress in Backup. Turn on automatic backup to include new photos."],
  [3,"确认已存进相册","Check the gallery","左边是 iPhone 上的备份详情，右边是 Pixel 相册里的同一张照片。云端备份进度请在 Google 相册中查看。","On the left, iPhone shows when the photo was saved. On the right, the same photo appears in the Pixel gallery. Check Google Photos for cloud backup."]
];
let current = 0;
function step(index) {
  current = index;
  const [image,zh,english,body,translation] = story[index];
  const slide = slides[image].cloneNode(true);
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
