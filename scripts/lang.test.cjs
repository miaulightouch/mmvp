// src/lang.js, the language rule of the app and the voice site: node --test scripts/lang.test.cjs
const test = require("node:test");
const assert = require("node:assert");
const vm = require("node:vm");
const src = require("node:fs").readFileSync(require("node:path").join(__dirname, "..", "src", "lang.js"), "utf8");

const isZh = (saved, system) => {
  const ctx = { localStorage: { getItem: (k) => (k === "lang" ? saved : null) }, navigator: { language: system } };
  vm.runInNewContext(`${src}\nresult = isZh();`, ctx);
  return ctx.result;
};

test("the system language decides until the button picks one", () => {
  assert.strictEqual(isZh(null, "zh-TW"), true);
  assert.strictEqual(isZh(null, "ZH-cn"), true);
  assert.strictEqual(isZh(null, "en-US"), false);
  assert.strictEqual(isZh(null, "ja-JP"), false);
});

test("the button's choice wins, in the app's and the site's spelling", () => {
  assert.strictEqual(isZh("en", "zh-TW"), false);
  assert.strictEqual(isZh("zh", "en-US"), true); // app
  assert.strictEqual(isZh("zh-Hant", "en-US"), true); // voice site
});
