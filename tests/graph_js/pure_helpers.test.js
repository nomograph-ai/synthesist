// Dependency-free checks of the pure helpers in assets/graph/graph.js
// (the block between `// pure:begin` and `// pure:end`), run with plain
// `node tests/graph_js/pure_helpers.test.js`. tests/integration.rs runs
// it when `node` is on PATH. The DOM-facing code is verified in a browser.
"use strict";
const fs = require("fs");
const path = require("path");
const vm = require("vm");
const assert = require("assert");

const src = fs.readFileSync(path.join(__dirname, "../../assets/graph/graph.js"), "utf8");
const begin = src.indexOf("// pure:begin"), end = src.indexOf("// pure:end");
assert(begin > 0 && end > begin, "pure:begin / pure:end markers present");
const names = ["esc", "glyph", "word", "taskKey", "taskClass", "specBucket", "bucket", "encodeList", "decodeList",
  "parseCap", "layKey", "searchRes", "hiWith", "TASK_ST", "SPEC_ST", "UNKNOWN"];
const ctx = vm.createContext({});
vm.runInContext(src.slice(begin, end) + `\n;globalThis.__x = {${names.join(", ")}};`, ctx);
const X = ctx.__x;
// Values from the vm context have that realm's prototypes; compare plain copies.
const plain = v => v === null || v === undefined ? v : JSON.parse(JSON.stringify(v));

const HOSTILE = [
  'x" onfocus="document.title=\'XSS-STATUS\'" autofocus="', "</script><script>alert(1)</script>",
  "__proto__", "constructor", "toString", "hasOwnProperty", "valueOf", "prototype", "", "unknown", "st-done",
  "done ", "DONE", "in progress", "a b", "x:::y", "%%", " ", null, undefined, 0, {}, [],
];

// 1. Class names and filter keys come from a closed set.
const taskClasses = new Set(X.TASK_ST.map(s => "st-" + s).concat(["st-unknown"]));
const specBuckets = new Set(X.SPEC_ST.concat([X.UNKNOWN]));
for (const s of X.TASK_ST) assert.strictEqual(X.taskClass(s), "st-" + s);
for (const h of HOSTILE) {
  assert(taskClasses.has(X.taskClass(h)), `taskClass(${JSON.stringify(h)}) = ${X.taskClass(h)}`);
  assert.strictEqual(X.taskClass(h), "st-unknown", `hostile ${JSON.stringify(h)} is unknown`);
  assert.strictEqual(X.taskKey(h), h === "unknown" ? "unknown" : X.UNKNOWN);
  assert.strictEqual(X.bucket({status: h}), "unk");
  if (h !== null && h !== undefined && h !== "" && typeof h === "string") {
    assert(specBuckets.has(X.specBucket({status: h})));
    assert.strictEqual(X.specBucket({status: h}), X.UNKNOWN, `spec status ${JSON.stringify(h)}`);
    assert.strictEqual(X.specBucket({status: "active", effective_state: h}), X.UNKNOWN);
  }
}
// 2. Prototype-named keys are ordinary: no functions, no "[object Object]".
for (const k of ["toString", "constructor", "__proto__", "hasOwnProperty", "valueOf"]) {
  assert.strictEqual(X.glyph(k), "?");
  assert.strictEqual(typeof X.glyph(k), "string");
}
assert.strictEqual(X.specBucket({status: "toString"}), "unknown", "a spec with status toString is visible as unknown");
assert.strictEqual(X.specBucket({}), "active", "no status: active bucket");
assert.strictEqual(X.specBucket({status: "draft", effective_state: "deferred"}), "draft");
assert.strictEqual(X.word(""), "no status");
assert.strictEqual(X.word("in_progress"), "in progress");

// 3. URL-hash lists survive commas and other separators.
for (const items of [["a,b", "c"], ["x y#z\nw", "%2C", "[", ""], [], ["__proto__", "toString"]]) {
  const hs = new URLSearchParams();
  hs.set("open", X.encodeList(items));
  const back = new URLSearchParams(hs.toString()).get("open");
  assert.deepStrictEqual(plain(X.decodeList(back)), items, JSON.stringify(items));
}
assert.deepStrictEqual(plain(X.decodeList("pending,done")), ["pending", "done"], "legacy comma form");
assert.strictEqual(X.decodeList(null), null);
assert.deepStrictEqual(plain(X.decodeList("[1,\"a\"]")), ["a"], "non-strings dropped");

// 4. cap: positive integers only.
for (const bad of ["0", "-5", "NaN", "abc", "", "  ", "Infinity", "-Infinity", "1e400", null]) assert.strictEqual(X.parseCap(bad, 1500), 1500, String(bad));
assert.strictEqual(X.parseCap("10", 1500), 10);
assert.strictEqual(X.parseCap("2.7", 1500), 2);

// 5. Layout cache keys do not collide.
assert.notStrictEqual(X.layKey("s", ["a,b"]), X.layKey("s", ["a", "b"]));
assert.notStrictEqual(X.layKey("s|a", ["b"]), X.layKey("s", ["a|b"]));

// 6. Highlighting finds matches on the original text.
const re = X.searchRes("stan");
assert.strictEqual(X.hiWith("İstanbul", re), "İ<mark>stan</mark>bul");
assert.strictEqual(X.hiWith("İİ stAN", re), "İİ <mark>stAN</mark>");
assert.strictEqual(X.hiWith('<b x="1">', X.searchRes("x=")), '&lt;b <mark>x=</mark>&quot;1&quot;&gt;');
assert.strictEqual(X.hiWith("a.b*c", X.searchRes(".b*")), "a<mark>.b*</mark>c", "regex metacharacters are literal");
assert.strictEqual(X.hiWith("x", null), "x");
for (const q of ["(", "[", "\\", "/", "-", "{2}", "$", "^", "|"]) X.searchRes(q).test.test("abc"); // no SyntaxError

// 7. esc covers attribute and text contexts.
assert.strictEqual(X.esc(`<a href="x" title='y'>&`), "&lt;a href=&quot;x&quot; title=&#39;y&#39;&gt;&amp;");
assert.strictEqual(X.esc(null), "");

console.log("graph.js pure helpers: ok");
