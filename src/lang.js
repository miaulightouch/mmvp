// Whether the UI is in Traditional Chinese: the language button's choice (localStorage "lang") if there is
// one, else the system language; any Chinese locale counts. The one rule for the app (src/) and the voice
// site's landing page (src-tauri/dumper/site/), which the dumper publishes this file with.
function isZh() {
  return (localStorage.getItem("lang") ?? navigator.language).toLowerCase().startsWith("zh");
}
