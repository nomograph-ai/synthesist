"use strict";
// synthesist graph page: reads the synthesist.graph/1 document inlined in
// #graph-data and renders an Overview (spec cards with roll-up bars) and a
// Layered DAG (left to right by dependency depth). No network access.
//
// Document text is data. Rules this file keeps:
// - class names, data-* flags and lookup keys derived from a status come
//   from the closed tables below (anything else is "unknown"), never from
//   the document string itself;
// - every lookup keyed by document text is a Map or Set, never a plain
//   object (names like `__proto__` or `toString` are ordinary keys);
// - the SVG graph is built with DOM APIs (setAttribute / text nodes);
//   HTML fragments pass every document value through esc() or hi();
// - no inline style or event-handler attributes (the page's CSP forbids
//   them): styles are set through the CSSOM, handlers with
//   addEventListener.

// Errors are shown on the page and counted on <body data-errors>.
(function () {
  const show = msg => {
    document.body.dataset.errors = String((+document.body.dataset.errors || 0) + 1);
    const el = document.getElementById("errors");
    if (el) { el.hidden = false; el.textContent += (el.textContent ? "\n" : "") + "Page error: " + msg; }
  };
  window.addEventListener("error", e => show(e.message + (e.lineno ? " (line " + e.lineno + ")" : "")));
  window.addEventListener("unhandledrejection", e => show(String(e.reason)));
})();

const T0 = performance.now();

// pure:begin -- helpers with no DOM or document access (tests/graph_js runs these in node).
const ESC = new Map([["&", "&amp;"], ["<", "&lt;"], [">", "&gt;"], ['"', "&quot;"], ["'", "&#39;"]]);
const esc = s => String(s ?? "").replace(/[&<>"']/g, c => ESC.get(c));
const flat = s => String(s ?? "").replace(/\s+/g, " ").trim();
const trunc = (s, k) => { s = flat(s); return s.length > k ? s.slice(0, k - 1).trimEnd() + "…" : s; };
const plural = (n, w, p) => `${n} ${n === 1 ? w : (p || w + "s")}`;

// ---------- vocabulary: closed tables ----------
const UNKNOWN = "unknown";
const TASK_ST = Object.freeze(["pending", "in_progress", "done", "blocked", "waiting", "cancelled"]);
const SPEC_ST = Object.freeze(["draft", "active", "done", "superseded"]);
const TASK_SET = new Set(TASK_ST);
const GLYPH = new Map([["pending", "○"], ["in_progress", "▶"], ["done", "✓"], ["blocked", "⊘"], ["waiting", "‖"],
  ["cancelled", "✕"], ["draft", "✎"], ["active", "●"], ["superseded", "↷"], ["completed", "✓"], ["abandoned", "✕"],
  ["deferred", "‖"], ["superseded_by", "↷"]]);
const glyph = s => GLYPH.get(s) ?? "?";
const word = s => typeof s === "string" && s ? s.replace(/_/g, " ") : "no status";
// A task status as a filter / class key: one of TASK_ST, else "unknown".
const taskKey = s => TASK_SET.has(s) ? s : UNKNOWN;
// CSS class token for a task status. Output set: st-<TASK_ST> | st-unknown.
const TASK_CLASS = new Map(TASK_ST.map(s => [s, "st-" + s]).concat([[UNKNOWN, "st-unknown"]]));
const taskClass = s => TASK_CLASS.get(taskKey(s));
// The spec filter matches effective_state (the outcome when there is one)
// mapped onto the four spec statuses; anything else is "unknown".
const SPEC_BUCKET = new Map([["draft", "draft"], ["active", "active"], ["done", "done"], ["superseded", "superseded"],
  ["completed", "done"], ["abandoned", "done"], ["deferred", "draft"], ["superseded_by", "superseded"]]);
const SPEC_BUCKET_HELP = new Map([["draft", "draft, or outcome deferred"], ["active", "active, or no status"],
  ["done", "done, or outcome completed / abandoned"], ["superseded", "superseded, or outcome superseded_by"],
  [UNKNOWN, "a status or outcome outside the schema"]]);
const specState = s => s.effective_state || s.status || null;
// Output set: SPEC_ST | unknown.
const specBucket = s => { const st = specState(s); return st === null ? "active" : (SPEC_BUCKET.get(st) ?? UNKNOWN); };
// Roll-up buckets for a task, in bar order.
const BUCKETS = Object.freeze([
  ["done", "done", "✓"], ["prog", "in flight", "▶"], ["ready", "ready", "○"], ["gated", "gated (human)", "⚑"],
  ["wait", "waiting", "‖"], ["blk", "blocked / open deps", "⊘"], ["unk", "unknown status", "?"], ["canc", "cancelled", "✕"]]);
function bucket(n) {
  if (!TASK_SET.has(n.status)) return "unk";
  if (n.status === "done") return "done";
  if (n.status === "cancelled") return "canc";
  if (n.status === "in_progress") return "prog";
  if (n.gated) return "gated";
  if (n.status === "pending" && n.ready) return "ready";
  if (n.status === "waiting") return "wait";
  return "blk";
}

// ---------- URL-hash values ----------
// Lists are JSON arrays (ids and statuses may contain commas); an older
// comma-joined value is still read.
const encodeList = items => JSON.stringify([...items]);
function decodeList(raw) {
  if (raw === null || raw === undefined) return null;
  if (raw.startsWith("[")) {
    try { const v = JSON.parse(raw); if (Array.isArray(v)) return v.filter(x => typeof x === "string"); } catch (_) { /* fall through */ }
  }
  return raw.split(",").filter(Boolean);
}
// A node cap from the hash: a positive integer, else the default.
function parseCap(raw, dflt) {
  if (raw === null || raw === undefined || raw.trim() === "") return dflt;
  const n = Number(raw);
  return Number.isFinite(n) && n >= 1 ? Math.floor(n) : dflt;
}
// Collision-free layout cache key.
const layKey = (sid, ids) => JSON.stringify([sid, ids]);

// ---------- search ----------
// Case-insensitive matching on the original text: no lower-casing, which
// can change a string's length and misplace highlights.
const escRe = s => s.replace(/[\\^$.*+?()[\]{}|/]/g, "\\$&");
const searchRes = q => q ? {test: new RegExp(escRe(q), "iu"), all: new RegExp(escRe(q), "giu")} : null;
function hiWith(s, re) {
  s = String(s ?? "");
  if (!re) return esc(s);
  let out = "", i = 0;
  for (const m of s.matchAll(re.all)) { out += esc(s.slice(i, m.index)) + "<mark>" + esc(m[0]) + "</mark>"; i = m.index + m[0].length; }
  return out + esc(s.slice(i));
}
// pure:end

const $ = s => document.querySelector(s);
const DOC = JSON.parse(document.getElementById("graph-data").textContent);

// ---------- index (Maps only: keys are document text) ----------
const N = new Map(), kids = new Map(), din = new Map(), dout = new Map(), edgeOf = new Map(), specLinks = [];
const push = (m, k, v) => { let a = m.get(k); if (!a) m.set(k, a = []); a.push(v); };
for (const n of DOC.nodes) { N.set(n.id, n); if (n.parent) push(kids, n.parent, n); }
for (const e of DOC.edges) {
  if (e.kind === "depends_on") {
    push(din, e.target, e.source); push(dout, e.source, e.target);
    edgeOf.set(JSON.stringify([e.source, e.target]), e);
  } else if (e.kind === "superseded_by" || e.kind === "blocked_by") specLinks.push(e);
}
const trees = DOC.nodes.filter(n => n.kind === "tree");
const specs = DOC.nodes.filter(n => n.kind === "spec");
const tasksOf = id => (kids.get(id) || []).filter(n => n.kind === "task" && !n.ghost);
const discsOf = id => (kids.get(id) || []).filter(n => n.kind === "discovery");
const nTasks = DOC.nodes.filter(n => n.kind === "task" && !n.ghost).length;
const nDisc = DOC.nodes.filter(n => n.kind === "discovery").length;
const lastSeg = id => { const s = id.slice(id.lastIndexOf("/") + 1); try { return decodeURIComponent(s); } catch (_) { return s; } };
const taskId = n => n.task_id || lastSeg(n.id);
const nameOf = n => n.kind === "task" ? (n.ghost ? taskId(n) : `${trunc(n.label, 60)} (${n.task_id})`) : trunc(n.label, 80);
const hay = new Map();
for (const n of DOC.nodes) {
  if (n.ghost) continue;
  const d = n.detail || {};
  const parts = [n.label, n.task_id, d.description, d.goal, d.constraints, d.decisions, d.finding, d.impact, d.action];
  if (n.outcome) parts.push(n.outcome.note);
  if (n.campaign) parts.push(n.campaign.title, n.campaign.summary);
  for (const f of d.files || []) parts.push(f);
  for (const a of d.acceptance || []) parts.push(a.criterion, a.verify_cmd);
  hay.set(n.id, parts.filter(x => typeof x === "string" && x).join("\n"));
}
// Filter keys: the schema's statuses, plus "unknown" when the document has any.
const anyUnknownTask = DOC.nodes.some(n => n.kind === "task" && !n.ghost && taskKey(n.status) === UNKNOWN);
const TASK_KEYS = anyUnknownTask ? TASK_ST.concat([UNKNOWN]) : TASK_ST.slice();
const anyUnknownSpec = specs.some(s => specBucket(s) === UNKNOWN);
const SPEC_KEYS = anyUnknownSpec ? SPEC_ST.concat([UNKNOWN]) : SPEC_ST.slice();
const OPEN_SPECS = anyUnknownSpec ? ["draft", "active", UNKNOWN] : ["draft", "active"];

// ---------- state (initial values from the URL hash, then the document) ----------
const H = new URLSearchParams(location.hash.slice(1));
const F = DOC.filters || {};
const list = (k, allowed) => { const v = decodeList(H.get(k)); return v && allowed ? v.filter(x => allowed.includes(x)) : v; };
const docNarrowedSpecs = (F.spec || []).length || (F.tree || []).length || (F.spec_status || []).length;
const VIEWS = ["overview", "dag"];
const S = {
  view: VIEWS.includes(H.get("view")) ? H.get("view") : (nTasks > 300 ? "overview" : "dag"),
  q: H.has("q") ? H.get("q") : (typeof F.search === "string" ? F.search.trim() : ""),
  hide: H.get("hide") === "1",
  disc: H.get("disc") === "1",
  tst: new Set(list("tasks", TASK_KEYS) || TASK_KEYS),
  // Default: active + draft (+ unknown) specs; everything when the
  // document was already narrowed to particular specs or spec statuses.
  sst: new Set(list("specs", SPEC_KEYS) || (docNarrowedSpecs ? SPEC_KEYS : OPEN_SPECS)),
  open: new Set(list("open") || []),
  focus: H.get("focus") || null,
  sel: H.get("sel") || null,
  zoom: 1,
  cap: parseCap(H.get("cap"), 1500),
};
$("#q").value = S.q; $("#hide").checked = S.hide; $("#disc").checked = S.disc;
if (nDisc) $("#disc-wrap").hidden = false;

// ---------- visibility ----------
let V;
function compute() {
  const q = S.q.trim(), re = searchRes(q);
  const match = new Set();
  let nodeMatches = 0, discMatches = 0;
  if (re) for (const [id, h] of hay) {
    if (!re.test.test(h)) continue;
    if (N.get(id).kind === "discovery") { discMatches++; if (S.disc) match.add(id); }
    else { nodeMatches++; match.add(id); }
  }
  const vis = new Map();
  let shownTasks = 0, hiddenSpecs = 0;
  for (const s of specs) {
    if (!S.sst.has(specBucket(s))) { hiddenSpecs++; continue; }
    const ts = tasksOf(s.id);
    const specHit = match.has(s.id);
    const discHits = S.disc ? discsOf(s.id).filter(d => match.has(d.id)).length : 0;
    const keep = new Set();
    let tm = 0;
    for (const n of ts) {
      if (!S.tst.has(taskKey(n.status))) continue;
      const m = match.has(n.id);
      if (m) tm++;
      if (q && S.hide && !m && !specHit) continue;
      keep.add(n.id);
    }
    const hit = specHit || tm > 0 || discHits > 0;
    if (q && S.hide && !hit) { hiddenSpecs++; continue; }
    if (keep.size === 0 && ts.length > 0 && !(q && hit)) { hiddenSpecs++; continue; }
    // Context: one-hop neighbours not kept (document ghosts, or tasks the
    // filters above removed) are drawn as ghosts.
    const ghosts = new Set();
    for (const id of keep) for (const o of (din.get(id) || []).concat(dout.get(id) || [])) if (!keep.has(o) && N.has(o)) ghosts.add(o);
    vis.set(s.id, {keep, ghosts, specHit, tm, discHits, hit});
    shownTasks += keep.size;
  }
  V = {q, re, match, vis, shownTasks, hiddenSpecs, nodeMatches, discMatches};
}
const hi = s => hiWith(s, V.re);

// ---------- header, warnings, legend ----------
function header() {
  const c = DOC.counts, k = c.by_kind || {};
  $("#meta").textContent = [`generated ${DOC.generated_at}`, `synthesist ${DOC.synthesist_version}`,
    plural(k.tree || 0, "tree"), plural(k.spec || 0, "spec"), plural(k.task || 0, "task"),
    plural(c.ghosts, "ghost"), k.discovery ? plural(k.discovery, "finding") : null, plural(c.edges, "edge")]
    .filter(Boolean).join(" · ");
  const gf = [];
  for (const [key, v] of Object.entries(F)) {
    if (key === "format" || key === "detail" || v === null || v === false || (Array.isArray(v) && !v.length)) continue;
    const flag = "--" + key.replace(/_/g, "-");
    gf.push(v === true ? flag : `${flag} ${Array.isArray(v) ? v.join(",") : v}`);
  }
  if (gf.length) { const el = $("#genfilters"); el.hidden = false; el.textContent = "Generated with: " + gf.join("  "); }
  const e = DOC.estate || {}, a = c.anomalies || {}, w = [];
  const add = (n, one, many, why) => { if (n) w.push(`${n} ${n === 1 ? one : many}${why ? " " + why : ""}`); };
  add(e.unparsed_lines, "unparsed log line", "unparsed log lines");
  add(e.unreadable_logs, "unreadable log", "unreadable logs");
  add(e.skipped_records, "record", "records", "skipped (missing key field)");
  add(e.orphan_records, "record names", "records name", "a spec that does not exist");
  add(e.expanded_iri_types, "claim has", "claims have", "a full-IRI @type (not read as a graph record, as everywhere in the CLI)");
  add(e.expanded_iri_supersedes, "supersedes value is", "supersedes values are", "a full claim IRI (supersedes only an @id spelled the same way)");
  add(e.duplicate_claim_ids, "claim id appears", "claim ids appear", "on several lines with different content (last line wins)");
  add(a.conflict_nodes, "node has", "nodes have", "conflicting live heads (⚠)");
  add(a.duplicate_trees, "duplicate tree claim", "duplicate tree claims");
  add(a.implicit_trees, "implicit tree", "implicit trees", "(no Tree claim)");
  add(a.implicit_specs, "implicit spec", "implicit specs", "(tasks without a Spec claim)");
  add(a.cycle_edges, "dependency-cycle edge", "dependency-cycle edges", "(⟳)");
  add(a.dangling_edges, "dependency names", "dependencies name", "a missing task");
  add(a.unknown_task_statuses, "task has", "tasks have", "a status outside the schema (shown as ? unknown)");
  add(a.unknown_spec_statuses, "spec has", "specs have", "a status outside the schema (shown as unknown)");
  add(a.unknown_outcome_statuses, "outcome has", "outcomes have", "a status outside the schema (shown as unknown)");
  if (w.length) { const el = $("#warn"); el.hidden = false; el.textContent = "⚠ Data warnings: " + w.join(" · ") + "."; }
}
function legend() {
  // Constant markup only: no document text.
  const node = (cls, l1, l2, extra = "") => `<span class="lg"><svg class="g" width="124" height="44" viewBox="-6 -10 124 44" aria-hidden="true"><g class="n ${cls}"><rect class="box" width="112" height="30" rx="5"/>${extra}<text class="l1" x="6" y="13">${l1}</text><text class="l2" x="6" y="25">${l2}</text></g></svg></span>`;
  const gate = `<rect class="gate-ring" x="-4" y="-4" width="120" height="38" rx="8"/><g class="tag"><rect x="70" y="-9" width="44" height="15" rx="7"/><text x="75" y="2">⚑ gate</text></g>`;
  const flag = g => `<g class="flagb"><circle cx="-1" cy="-1" r="7"/><text x="-1" y="3" text-anchor="middle">${g}</text></g>`;
  $("#legend-body").innerHTML =
    `<span class="mut">bars:</span>` + BUCKETS.filter(([k]) => k !== "unk" || anyUnknownTask).map(([k, w, g]) => `<span class="lg"><i class="sw b-${k}"></i>${g} ${w}</span>`).join("") +
    `<span class="mut">tasks:</span>` +
    node("st-pending", "○ ready", "pending, deps done") + node("st-pending notready", "○ not ready", "pending, dashed") +
    node("st-in_progress", "▶ in progress", "thick border") + node("st-done", "✓ done", "") +
    node("st-blocked", "⊘ blocked", "heavy border") + node("st-waiting", "‖ waiting", "dotted border") +
    node("st-cancelled", "✕ cancelled", "struck through") +
    (anyUnknownTask ? node("st-unknown", "? unknown", "status not in schema") : "") +
    node("st-pending", "human gate", "ring + tag", gate) +
    node("st-pending ghost", "ghost", "context only") + node("st-pending", "⚠ conflict", "⟳ cycle", flag("!"));
}

// ---------- controls ----------
const bump = (m, k) => m.set(k, (m.get(k) || 0) + 1);
function chips() {
  const tc = new Map(), sc = new Map();
  for (const s of specs) {
    const b = specBucket(s);
    bump(sc, b);
    if (S.sst.has(b)) for (const n of tasksOf(s.id)) bump(tc, taskKey(n.status));
  }
  $("#tf").innerHTML = `<span class="mut">tasks</span>` + TASK_KEYS.map(k =>
    `<button type="button" class="chip" data-t="${esc(k)}" aria-pressed="${S.tst.has(k)}">${glyph(k)} ${esc(word(k))} <span class="cnt">${tc.get(k) || 0}</span></button>`).join("");
  $("#sf").innerHTML = `<span class="mut">specs</span>` + SPEC_KEYS.map(k =>
    `<button type="button" class="chip" data-s="${esc(k)}" aria-pressed="${S.sst.has(k)}" title="${esc(SPEC_BUCKET_HELP.get(k))}">${glyph(k)} ${esc(k)} <span class="cnt">${sc.get(k) || 0}</span></button>`).join("");
  for (const b of document.querySelectorAll("button.view")) b.setAttribute("aria-pressed", String(b.dataset.view === S.view));
  const q = V.q;
  $("#qcount").textContent = q ? `${plural(V.nodeMatches, "match", "matches")}` : "";
  $("#disccount").textContent = q ? `(${plural(V.discMatches, "match", "matches")})` : `(${nDisc})`;
}
const toggle = (set, k) => { set.has(k) ? set.delete(k) : set.add(k); };
document.querySelector("header").addEventListener("click", e => {
  const b = e.target.closest("button");
  if (!b) return;
  if (b.dataset.t && TASK_KEYS.includes(b.dataset.t)) toggle(S.tst, b.dataset.t);
  else if (b.dataset.s && SPEC_KEYS.includes(b.dataset.s)) toggle(S.sst, b.dataset.s);
  else if (b.dataset.view && VIEWS.includes(b.dataset.view)) { S.view = b.dataset.view; S.focus = null; }
  else if (b.id === "openwork") { S.tst = new Set(TASK_KEYS.filter(k => k !== "done" && k !== "cancelled")); S.sst = new Set(OPEN_SPECS); }
  else if (b.id === "showall") { S.tst = new Set(TASK_KEYS); S.sst = new Set(SPEC_KEYS); S.q = ""; $("#q").value = ""; S.focus = null; }
  else return;
  render();
});
let deb;
$("#q").addEventListener("input", e => { clearTimeout(deb); deb = setTimeout(() => { S.q = e.target.value; render(); }, 150); });
$("#hide").addEventListener("change", e => { S.hide = e.target.checked; render(); });
$("#disc").addEventListener("change", e => { S.disc = e.target.checked; render(); });
document.addEventListener("keydown", e => {
  const typing = /^(INPUT|TEXTAREA|SELECT)$/.test(document.activeElement?.tagName || "");
  if (e.key === "/" && !typing) { e.preventDefault(); $("#q").focus(); }
  else if (e.key === "Escape" && S.sel) { const was = S.sel; S.sel = null; panel(); markSel(); syncHash(); focusNode(was); }
});

// ---------- render dispatch ----------
const perf = {};
function render() {
  const t0 = performance.now();
  compute(); chips();
  const st = $("#stage");
  if (S.view === "overview") overview(st); else dagView(st);
  panel();
  document.body.offsetHeight; // include style + layout in the timing
  perf.last_render_ms = +(performance.now() - t0).toFixed(1);
  syncHash();
  return perf.last_render_ms;
}
// Mirror the state into the URL hash (a deep link to this view).
function syncHash() {
  const hs = new URLSearchParams();
  hs.set("view", S.view);
  if (S.q) hs.set("q", S.q);
  if (S.hide) hs.set("hide", "1");
  if (S.disc) hs.set("disc", "1");
  hs.set("tasks", encodeList(S.tst)); hs.set("specs", encodeList(S.sst));
  if (S.open.size) hs.set("open", encodeList(S.open));
  if (S.focus) hs.set("focus", S.focus);
  if (S.sel) hs.set("sel", S.sel);
  if (S.cap !== 1500) hs.set("cap", String(S.cap));
  try { history.replaceState(null, "", "#" + hs); } catch (_) { /* file:// in some browsers */ }
}
function hiddenNote() {
  return V.hiddenSpecs ? ` ${plural(V.hiddenSpecs, "spec")} hidden by the filters above.` : "";
}
function matchNote() {
  if (!V.q) return "";
  let s = ` <b>${V.nodeMatches}</b> ${V.nodeMatches === 1 ? "node matches" : "nodes match"} “${esc(V.q)}”`;
  if (nDisc) s += S.disc ? `, plus <b>${V.discMatches}</b> findings` : ` (${plural(V.discMatches, "finding")} also match; tick “search findings” to include them)`;
  return s + ".";
}

// ---------- overview ----------
function rollBar(s) {
  const all = tasksOf(s.id), ts = all.filter(n => S.tst.has(taskKey(n.status)));
  const c = new Map(BUCKETS.map(([k]) => [k, 0]));
  for (const n of ts) bump(c, bucket(n));
  const tot = ts.length || 1;
  const words = BUCKETS.filter(([k]) => c.get(k)).map(([k, w, g]) => `${g} ${c.get(k)} ${w}`);
  // Widths are applied through the CSSOM by applyBarWidths (no style attributes).
  const bar = `<div class="bar" role="img" aria-label="${esc(words.join(", ") || "no tasks")}">` +
    BUCKETS.map(([k]) => c.get(k) ? `<i class="b-${k}" data-w="${(100 * c.get(k) / tot).toFixed(2)}"></i>` : "").join("") + `</div>`;
  let text = ts.length ? words.join(" · ") : (all.length ? "no tasks under the current task filter" : "no tasks");
  if (s.rollup && all.length < s.rollup.total) text += ` · document holds ${all.length} of ${s.rollup.total} tasks`;
  return {bar, text};
}
function applyBarWidths(root) {
  for (const i of root.querySelectorAll(".bar i[data-w]")) i.style.setProperty("width", `${+i.dataset.w}%`);
}
function openWork(s) { return tasksOf(s.id).filter(n => n.status !== "done" && n.status !== "cancelled").length; }
function overview(st) {
  let h = "", nspec = 0;
  for (const tr of trees) {
    const ss = (kids.get(tr.id) || []).filter(s => s.kind === "spec" && V.vis.has(s.id));
    if (!ss.length) continue;
    ss.sort((a, b) => (V.q ? (V.vis.get(b.id).hit - V.vis.get(a.id).hit) : 0) || openWork(b) - openWork(a) || a.label.localeCompare(b.label));
    const r = tr.rollup, tm = V.match.has(tr.id);
    const flags = [tr.status && tr.status !== "active" ? tr.status : "", tr.implicit ? "implicit (no Tree claim)" : "", tr.duplicate ? "⚠ duplicate tree claims" : ""].filter(Boolean).join(" · ");
    h += `<details class="tree${tm ? " match" : ""}" data-id="${esc(tr.id)}" open><summary><span class="tname">${hi(tr.label)}</span> <span class="cnt">${plural(ss.length, "spec")} shown · ${+r.total} tasks · ${Math.round(100 * r.done_ratio)}% done · ${+r.ready} ready · ${+r.gated} gated${flags ? " · " + esc(flags) : ""}</span></summary><div class="cards">`;
    for (const s of ss) {
      nspec++;
      const v = V.vis.get(s.id), rb = rollBar(s), state = specState(s), open = S.open.has(s.id), sb = specBucket(s);
      const m = V.q && v.hit;
      const cls = `card b-${sb}${s.implicit ? " implicit" : ""}${m ? " match" : ""}${V.q && !m ? " dim" : ""}${open ? " open" : ""}${S.sel === s.id ? " sel" : ""}`;
      const flags = [s.implicit ? "implicit spec (tasks without a Spec claim)" : "", s.conflict ? "⚠ conflicting live heads" : "",
        s.discovery_count ? plural(+s.discovery_count, "finding") : ""].filter(Boolean);
      let mtxt = "";
      if (m) mtxt = ` · <b>${[v.tm ? plural(v.tm, "task match", "task matches") : "", v.specHit ? "spec matches" : "", v.discHits ? plural(v.discHits, "finding match", "finding matches") : ""].filter(Boolean).join(", ")}</b>`;
      h += `<div class="${cls}" data-spec="${esc(s.id)}">` +
        `<div class="card-h" role="button" tabindex="0" aria-expanded="${open}" data-toggle="${esc(s.id)}" title="${esc(open ? "Collapse" : "Expand the task DAG")}">` +
        `<span><span class="tw" aria-hidden="true">${open ? "▾" : "▸"}</span>${hi(s.label)}</span>` +
        `<span class="st ${sb}">${glyph(state)} ${esc(word(state))}</span></div>${rb.bar}` +
        `<div class="sub">${esc(rb.text)}${flags.length ? " · " + esc(flags.join(" · ")) : ""}${mtxt}</div>` +
        (open ? `<div class="acts"><button type="button" class="lnk" data-go="${esc(s.id)}">spec details</button> · <button type="button" class="lnk" data-focus="${esc(s.id)}">open in Layered DAG</button></div><div class="inline" data-inline="${esc(s.id)}"></div>` : "") +
        `</div>`;
    }
    h += `</div></details>`;
  }
  st.innerHTML = nspec ? h : `<div class="empty">Nothing matches the current filters.${esc(hiddenNote())}</div>`;
  applyBarWidths(st);
  for (const box of st.querySelectorAll(".inline")) {
    const lay = layoutSpecs([box.dataset.inline], S.cap);
    if (!lay.boxes[0] || !lay.boxes[0].l.xy.size) { box.innerHTML = `<div class="empty">No tasks to draw under the current filters.</div>`; continue; }
    drawSvg(box, lay, 1);
  }
  $("#notice").innerHTML = `<b>${nspec}</b> specs, <b>${V.shownTasks}</b> tasks shown.${matchNote()}${esc(hiddenNote())} Click or press Enter on a card to expand its task DAG.`;
}
const stage = $("#stage");
stage.addEventListener("click", e => {
  const a = e.target.closest("[data-go],[data-focus],[data-toggle]");
  if (a) {
    e.preventDefault();
    if (a.dataset.go) select(a.dataset.go);
    else if (a.dataset.focus) { S.focus = a.dataset.focus; S.view = "dag"; S.sel = a.dataset.focus; render(); }
    else if (a.dataset.toggle) { const id = a.dataset.toggle; S.open.has(id) ? S.open.delete(id) : S.open.add(id); S.sel = id; render(); focusCard(id); }
    return;
  }
  const g = e.target.closest(".n,.sbox");
  if (g && g.dataset.id) select(g.dataset.id, false);
});
stage.addEventListener("keydown", e => {
  if (e.key !== "Enter" && e.key !== " ") return;
  const t = e.target;
  if (t.tagName === "BUTTON") return; // native activation
  if (t.matches("[data-toggle],.n,.sbox")) { e.preventDefault(); t.dispatchEvent(new MouseEvent("click", {bubbles: true})); }
});
function focusCard(id) { const el = stage.querySelector(`[data-toggle="${CSS.escape(id)}"]`); if (el) el.focus({preventScroll: true}); }

// ---------- layered layout ----------
const NW = 210, NH = 40, GX = 58, GY = 14, PAD = 16, TITLE = 30;
function specNodes(sid) { const v = V.vis.get(sid); return v ? [...v.keep, ...v.ghosts] : []; }
function layerSpec(ids) {
  const set = new Set(ids), L = new Map(), onStack = new Set();
  const visit = id => { // longest path from a root; a back edge (cycle) is ignored
    if (L.has(id)) return L.get(id);
    if (onStack.has(id)) return -1;
    onStack.add(id);
    let d = 0;
    for (const p of din.get(id) || []) if (set.has(p)) d = Math.max(d, visit(p) + 1);
    onStack.delete(id); L.set(id, d);
    return d;
  };
  ids.forEach(visit);
  const layers = [];
  for (const id of ids) (layers[L.get(id)] ||= []).push(id);
  for (let i = 0; i < layers.length; i++) layers[i] ||= [];
  const pos = new Map();
  const natural = (a, b) => a.localeCompare(b, undefined, {numeric: true});
  layers[0].sort(natural); layers[0].forEach((id, i) => pos.set(id, i));
  for (let i = 1; i < layers.length; i++) { // order by barycentre of predecessors
    const bc = id => { const ps = (din.get(id) || []).filter(p => pos.has(p)); return ps.length ? ps.reduce((a, p) => a + pos.get(p), 0) / ps.length : 1e9; };
    layers[i].sort((a, b) => bc(a) - bc(b) || natural(a, b)); layers[i].forEach((id, k) => pos.set(id, k));
  }
  for (let i = layers.length - 2; i >= 0; i--) { // one backward sweep by successors
    const bc = id => { const ss = (dout.get(id) || []).filter(p => set.has(p)); return ss.length ? ss.reduce((a, p) => a + pos.get(p), 0) / ss.length : pos.get(id); };
    layers[i].sort((a, b) => bc(a) - bc(b)); layers[i].forEach((id, k) => pos.set(id, k));
  }
  const rows = Math.max(1, ...layers.map(l => l.length)), xy = new Map();
  layers.forEach((l, i) => { const off = (rows - l.length) * (NH + GY) / 2; l.forEach((id, k) => xy.set(id, [i * (NW + GX), off + k * (NH + GY)])); });
  return {xy, w: Math.max(1, layers.length) * (NW + GX) - GX, h: rows * (NH + GY) - GY};
}
const layCache = new Map();
// Lay out spec boxes; cap > 0 stops adding specs once that many task nodes
// are placed, and truncates a spec that alone exceeds it when nothing has
// been placed yet (so one huge spec is drawn cut, with a notice, rather
// than unbounded).
function layoutSpecs(sids, cap) {
  const boxes = [];
  let drawn = 0, skipped = 0;
  for (const sid of sids) {
    let ids = specNodes(sid), total = 0;
    if (cap > 0 && drawn > 0 && drawn + ids.length > cap) { skipped++; continue; }
    if (cap > 0 && ids.length > cap) { total = ids.length; ids = ids.slice(0, cap); }
    const key = layKey(sid, ids);
    let l = layCache.get(key);
    if (!l) { l = ids.length ? layerSpec(ids) : {xy: new Map(), w: 240, h: 0}; layCache.set(key, l); }
    boxes.push({sid, l, total, w: Math.max(l.w, 240) + 2 * PAD, h: l.h + 2 * PAD + TITLE});
    drawn += ids.length;
  }
  const maxW = Math.max(900, (stage.clientWidth - 40) / S.zoom);
  let cx = 0, cy = 0, rowH = 0, W = 0, lastTree = null;
  const heads = [];
  for (const b of boxes) { // shelf packing, a heading row whenever the tree changes
    const tr = N.get(b.sid).parent;
    if (tr !== lastTree && sids.length > 1) { if (cx) cy += rowH + 24; cx = 0; rowH = 0; heads.push([tr, cy + 18]); cy += 30; lastTree = tr; }
    if (cx && cx + b.w > maxW) { cx = 0; cy += rowH + 20; rowH = 0; }
    b.x = cx; b.y = cy; cx += b.w + 20; rowH = Math.max(rowH, b.h); W = Math.max(W, cx - 20);
  }
  return {boxes, heads, w: W, h: cy + rowH, drawn, skipped, truncated: boxes.filter(b => b.total)};
}
function dagView(st) {
  let sids = S.focus && V.vis.has(S.focus) ? [S.focus] : [...V.vis.keys()];
  if (!S.focus && V.q) sids.sort((a, b) => V.vis.get(b).hit - V.vis.get(a).hit);
  const t0 = performance.now();
  const lay = layoutSpecs(sids, S.cap);
  perf.layout_ms = +(performance.now() - t0).toFixed(1);
  st.innerHTML = "";
  if (!lay.boxes.length) st.innerHTML = `<div class="empty">Nothing matches the current filters.${esc(hiddenNote())}</div>`;
  else drawSvg(st, lay, S.zoom);
  const trunc1 = lay.truncated.map(b => ` <b>${esc(trunc(N.get(b.sid).label, 60))}</b> is truncated: ${b.l.xy.size} of ${b.total} task nodes drawn (limit ${S.cap});`).join("");
  $("#notice").innerHTML = `<span class="zoom" role="group" aria-label="Zoom"><button type="button" data-zoom="out" aria-label="Zoom out">−</button><button type="button" data-zoom="reset" aria-label="Zoom to 100%">${Math.round(S.zoom * 100)}%</button><button type="button" data-zoom="in" aria-label="Zoom in">+</button><button type="button" data-zoom="fit">fit width</button></span> ` +
    (S.focus ? `Showing one spec. <button type="button" class="lnk" data-unfocus>show all specs</button>. ` : "") +
    `<b>${lay.boxes.length}</b> specs, <b>${lay.drawn}</b> task nodes drawn` +
    (lay.skipped ? `; <b>${lay.skipped}</b> more specs not drawn (limit ${S.cap} nodes): narrow with search or the filters above, or use Overview.` : ".") +
    (trunc1 ? trunc1 + " narrow with search or the task filters to see the rest." : "") +
    matchNote() + esc(hiddenNote()) + " Scroll or drag to pan; Tab moves between specs, arrow keys between tasks.";
}
$("#notice").addEventListener("click", e => {
  const a = e.target.closest("[data-zoom],[data-unfocus]");
  if (!a) return;
  e.preventDefault();
  if (a.dataset.zoom) zoomBy(a.dataset.zoom); else { S.focus = null; render(); }
});
function zoomBy(how) {
  const svg = stage.querySelector("svg.g");
  if (how === "in") S.zoom = Math.min(2.5, S.zoom * 1.25);
  else if (how === "out") S.zoom = Math.max(0.2, S.zoom / 1.25);
  else if (how === "reset") S.zoom = 1;
  else if (how === "fit" && svg) S.zoom = Math.min(1.5, Math.max(0.2, (stage.clientWidth - 20) / svgMeta.get(svg).w));
  render();
}

// ---------- svg drawing (DOM APIs: document text only via setAttribute / text nodes) ----------
const SVGNS = "http://www.w3.org/2000/svg";
// cls(...tokens): join class tokens. Every caller passes literals or the
// closed-table outputs taskClass() / specBucket().
const cls = (...t) => t.filter(Boolean).join(" ");
function svgEl(tag, attrs, ...children) {
  const e = document.createElementNS(SVGNS, tag);
  if (attrs) for (const [k, v] of Object.entries(attrs)) if (v !== null && v !== undefined && v !== false) e.setAttribute(k, String(v));
  for (const c of children) if (c !== null && c !== undefined && c !== "") e.append(c);
  return e;
}
const svgMeta = new WeakMap(); // svg -> {pos, zoom, pad, w}
const nodeXY = new WeakMap();  // task <g> -> [x, y] inside its spec box
function nodeSvg(id, x, y, v, sid) {
  const n = N.get(id);
  if (!n) return null;
  const ghost = !!n.ghost || v.ghosts.has(id), m = V.match.has(id) && !ghost;
  const st = n.status;
  const stCls = n.ghost && !st ? null : taskClass(st);
  const known = TASK_SET.has(st);
  let l1, l2, title;
  if (n.ghost) {
    const why = n.ghost === "missing" ? "missing: no task with this id" : `filtered out of this document${st ? ": " + word(st) : ""}`;
    l1 = `${st ? glyph(st) + " " : ""}${trunc(taskId(n), 28)}`; l2 = n.ghost === "missing" ? "ghost · missing" : "ghost · " + word(st);
    title = `Ghost task ${taskId(n)} (${why})`;
  } else {
    l1 = `${glyph(st)} ${trunc(n.label, 30)}`;
    l2 = [trunc(n.task_id, 14), known ? word(st) : "unknown: " + trunc(word(st), 12), n.ready ? "ready" : "", ghost ? "hidden by filter" : ""].filter(Boolean).join(" · ");
    title = `${n.label}\n${n.task_id} · ${known ? word(st) : "unknown status: " + word(st)}${n.ready ? " · ready" : ""}${n.gated ? " · human gate" : ""}${ghost ? "\n(context: hidden by the current filters)" : ""}`;
  }
  const why = [];
  if (n.cycle) why.push("on a dependency cycle: can never become ready until the cycle is broken");
  if (n.conflict) why.push(`conflicting live heads: ${(n.claim_iris || []).length} unsuperseded claims for this task; the newest is shown`);
  if (why.length) title += "\n⚠ " + why.join("\n⚠ ");
  const label = `${ghost ? "ghost " : ""}${n.gated ? "human-gated " : ""}${known || n.ghost ? word(st) : "unknown status " + word(st)} task ${n.ghost ? taskId(n) : n.task_id}: ${n.ghost ? "" : trunc(n.label, 80)}${why.length ? " (warning: " + why.join("; ") + ")" : ""}`;
  const g = svgEl("g", {
    class: cls("n", stCls, st === "pending" && !n.ready && "notready", ghost && "ghost", m && "match", V.q && !m && !ghost && "dim", S.sel === id && "sel"),
    "data-id": id, "data-spec": sid, tabindex: "-1", role: "button", "aria-label": label,
    transform: `translate(${x.toFixed(1)},${y.toFixed(1)})`,
  }, svgEl("title", null, title), svgEl("rect", {class: "box", width: NW, height: NH, rx: 5}));
  if (n.gated) g.append(svgEl("rect", {class: "gate-ring", x: -4, y: -4, width: NW + 8, height: NH + 8, rx: 8}),
    svgEl("g", {class: "tag"}, svgEl("rect", {x: NW - 50, y: -10, width: 52, height: 16, rx: 8}), svgEl("text", {x: NW - 44, y: 2}, "⚑ gate")));
  if (why.length) g.append(svgEl("g", {class: "flagb"}, svgEl("circle", {cx: 0, cy: 0, r: 8}), svgEl("text", {x: 0, y: 4, "text-anchor": "middle"}, n.cycle ? "⟳" : "!")));
  g.append(svgEl("text", {class: "l1", x: 8, y: 16}, l1), svgEl("text", {class: "l2", x: 8, y: 31}, l2));
  nodeXY.set(g, [x, y]);
  return g;
}
function drawSvg(host, lay, zoom) {
  const pos = new Map(), q = V.q;
  const pad = 20, W = lay.w + 2 * pad, Hh = lay.h + 2 * pad;
  const arrow = (id, fill) => svgEl("marker", {id, viewBox: "0 0 10 10", refX: 9, refY: 5, markerWidth: 7, markerHeight: 7, orient: "auto"},
    svgEl("path", {d: "M0,0L10,5L0,10z", fill}));
  const svg = svgEl("svg", {class: "g", width: (W * zoom).toFixed(0), height: (Hh * zoom).toFixed(0), viewBox: `${-pad} ${-pad} ${W} ${Hh}`, role: "group", "aria-label": "task dependency graph"},
    svgEl("defs", null, arrow("ah", "currentColor"), arrow("ahr", "#c0392b")));
  for (const [tr, y] of lay.heads || []) svg.append(svgEl("text", {class: cls("tree-t", V.match.has(tr) && "match"), "data-id": tr, x: 0, y}, N.get(tr).label));
  for (const b of lay.boxes) {
    const s = N.get(b.sid), v = V.vis.get(b.sid), ox = b.x + PAD, oy = b.y + PAD + TITLE, r = s.rollup || {by_status: {}, total: 0};
    const state = specState(s), sb = specBucket(s);
    const done = Object.hasOwn(r.by_status, "done") ? +r.by_status.done : 0;
    const flags = [s.implicit ? "implicit" : "", s.conflict ? "⚠ conflict" : "", v.discHits ? plural(v.discHits, "finding match", "finding matches") : "",
      b.total ? `truncated: ${b.l.xy.size} of ${b.total} drawn` : ""].filter(Boolean).join(" · ");
    const t = `${glyph(state)} ${trunc(s.label, Math.max(18, b.w / 7.4 - 26))} · ${word(state)} · ${done}/${+r.total} done${flags ? " · " + flags : ""}`;
    pos.set(b.sid, [b.x + b.w / 2, b.y + b.h / 2]);
    svg.append(svgEl("g", {class: cls("sbox", "b-" + sb, s.implicit && "implicit", v.specHit && q && "match", S.sel === b.sid && "sel"),
      "data-id": b.sid, tabindex: "0", role: "button", "aria-label": `spec ${s.label}, ${word(state)}${b.l.xy.size ? `, ${b.l.xy.size} tasks: arrow keys move between them` : ""}`},
    svgEl("title", null, `spec ${s.label} (${word(state)})${s.implicit ? "\nimplicit: tasks exist but no Spec claim" : ""}${s.conflict ? "\n⚠ conflicting live heads" : ""}`),
    svgEl("rect", {class: "frame", x: b.x, y: b.y, width: b.w, height: b.h, rx: 9}),
    svgEl("text", {class: "title", x: b.x + 10, y: b.y + 20}, t)));
    const P = id => { const p = b.l.xy.get(id); return [ox + p[0], oy + p[1]]; };
    for (const id of b.l.xy.keys()) for (const tgt of dout.get(id) || []) {
      if (!b.l.xy.has(tgt)) continue;
      const [x1, y1] = P(id), [x2, y2] = P(tgt), e = edgeOf.get(JSON.stringify([id, tgt])) || {};
      let d;
      if (x2 > x1 + NW / 2) { const sx = x1 + NW, sy = y1 + NH / 2, tx = x2, ty = y2 + NH / 2, mx = (sx + tx) / 2; d = `M${sx},${sy}C${mx},${sy} ${mx},${ty} ${tx - 3},${ty}`; }
      else { const sx = x1 + NW / 2, sy = y1 + NH, tx = x2 + NW / 2, ty = y2; d = `M${sx},${sy}C${sx + 60},${sy + 40} ${tx + 60},${ty - 40} ${tx},${ty - 3}`; } // back edge (cycle)
      const gh = v.ghosts.has(id) || v.ghosts.has(tgt) || N.get(id).ghost || N.get(tgt).ghost;
      const bad = e.cycle ? "cycle" : e.dangling ? "dangling" : null;
      svg.append(svgEl("path", {class: cls("e", gh && "ghost", bad, q && !bad && !(V.match.has(id) || V.match.has(tgt)) && "dim"), d,
        "marker-end": bad ? "url(#ahr)" : "url(#ah)", "data-s": id, "data-t": tgt},
      svgEl("title", null, e.cycle ? "dependency on a cycle" : e.dangling ? "dependency on a missing task" : "prerequisite → dependent")));
    }
    for (const id of b.l.xy.keys()) { const [x, y] = P(id); pos.set(id, [x + NW / 2, y + NH / 2]); const g = nodeSvg(id, x, y, v, b.sid); if (g) svg.append(g); }
  }
  host.append(svg);
  svgMeta.set(svg, {pos, zoom, pad, w: W});
  hover(svg); dragPan(svg, host);
}
function hover(svg) {
  let on = [];
  const clear = () => { svg.classList.remove("hovering"); on.forEach(el => el.classList.remove("hl")); on = []; };
  const enter = g => {
    clear();
    const id = g.dataset.id, nb = new Set([id, ...(din.get(id) || []), ...(dout.get(id) || [])]);
    for (const el of svg.querySelectorAll(".n")) if (nb.has(el.dataset.id)) { el.classList.add("hl"); on.push(el); }
    for (const el of svg.querySelectorAll(".e")) if (el.dataset.s === id || el.dataset.t === id) { el.classList.add("hl"); on.push(el); }
    svg.classList.add("hovering");
  };
  svg.addEventListener("pointerover", e => { const g = e.target.closest(".n"); if (g) enter(g); });
  svg.addEventListener("pointerout", e => { if (e.target.closest(".n") && !e.relatedTarget?.closest?.(".n")) clear(); });
  svg.addEventListener("focusin", e => { const g = e.target.closest(".n"); if (g) enter(g); });
  svg.addEventListener("focusout", clear);
}
function dragPan(svg, scroller) {
  let drag = null;
  svg.addEventListener("pointerdown", e => {
    if (e.button !== 0 || e.target.closest(".n,.sbox")) return;
    drag = [e.clientX, e.clientY, scroller.scrollLeft, scroller.scrollTop]; svg.setPointerCapture(e.pointerId);
  });
  svg.addEventListener("pointermove", e => { if (drag) { scroller.scrollLeft = drag[2] - (e.clientX - drag[0]); scroller.scrollTop = drag[3] - (e.clientY - drag[1]); } });
  svg.addEventListener("pointerup", () => { drag = null; });
}
// Keyboard: one tab stop per spec box; arrow keys move between its tasks
// (up/down within a layer, left/right to the nearest task of the adjacent
// layer), Home returns to the spec box.
stage.addEventListener("keydown", e => {
  const t = e.target;
  if (!(t instanceof SVGElement) || !["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End"].includes(e.key)) return;
  const svg = t.closest("svg.g");
  if (!svg) return;
  const sid = t.classList.contains("sbox") ? t.dataset.id : t.dataset.spec;
  const nodes = [...svg.querySelectorAll(".n")].filter(g => g.dataset.spec === sid);
  if (!nodes.length) return;
  e.preventDefault();
  let next = null;
  if (e.key === "Home") next = [...svg.querySelectorAll(".sbox")].find(g => g.dataset.id === sid);
  else if (e.key === "End") next = nodes[nodes.length - 1];
  else if (!t.classList.contains("n")) next = nodes[0];
  else {
    const [x, y] = nodeXY.get(t);
    const cand = nodes.filter(g => g !== t).map(g => [g, ...nodeXY.get(g)]);
    let pool;
    if (e.key === "ArrowUp") pool = cand.filter(([, cx, cy]) => cx === x && cy < y).sort((a, b) => b[2] - a[2]);
    else if (e.key === "ArrowDown") pool = cand.filter(([, cx, cy]) => cx === x && cy > y).sort((a, b) => a[2] - b[2]);
    else {
      const side = cand.filter(([, cx]) => e.key === "ArrowLeft" ? cx < x : cx > x);
      const lx = side.length ? (e.key === "ArrowLeft" ? Math.max(...side.map(c => c[1])) : Math.min(...side.map(c => c[1]))) : null;
      pool = side.filter(c => c[1] === lx).sort((a, b) => Math.abs(a[2] - y) - Math.abs(b[2] - y));
    }
    next = pool.length ? pool[0][0] : null;
  }
  if (next) { next.focus({preventScroll: true}); next.scrollIntoView({block: "nearest", inline: "nearest"}); }
});
stage.addEventListener("keydown", e => {
  if (S.view !== "dag" || e.target.closest("input")) return;
  if (e.key === "+" || e.key === "=") zoomBy("in"); else if (e.key === "-") zoomBy("out"); else if (e.key === "0") zoomBy("reset");
});

// ---------- selection and reveal ----------
// Select a node: open the panel, then make sure it is drawn and scroll it
// into the middle of its scroller.
function select(id, reveal = true) {
  if (!N.has(id)) return;
  S.sel = id;
  if (reveal) revealNode(id); else { markSel(); panel(); }
  syncHash();
}
function specOf(n) { return n.kind === "spec" ? n.id : (n.kind === "task" || n.kind === "discovery") ? n.parent : null; }
const byDataId = (root, id) => root.querySelector(`[data-id="${CSS.escape(id)}"]`);
function revealNode(id) {
  const n = N.get(id), sid = specOf(n);
  let el = byDataId(stage, id);
  if (!el && sid && V.vis.has(sid)) {
    if (S.view === "overview") { if (n.kind !== "spec") S.open.add(sid); }
    else if (n.kind !== "tree") S.focus = sid;
    render();
    el = byDataId(stage, id);
  } else { markSel(); panel(); }
  if (!el && S.view === "overview" && sid) el = stage.querySelector(`.card[data-spec="${CSS.escape(sid)}"]`);
  if (!el) { $("#notice").insertAdjacentHTML("beforeend", ` <b>${esc(nameOf(n))}</b> is not shown under the current filters.`); return; }
  centerOn(el, id);
}
function centerOn(el, id) {
  const svg = el.closest("svg.g"), meta = svg && svgMeta.get(svg);
  if (meta && meta.pos.has(id)) {
    const [x, y] = meta.pos.get(id), z = meta.zoom, sc = svg.parentElement;
    const sr = svg.getBoundingClientRect(), cr = sc.getBoundingClientRect();
    const px = (x + meta.pad) * z + sr.left - cr.left + sc.scrollLeft;
    const py = (y + meta.pad) * z + sr.top - cr.top + sc.scrollTop;
    sc.scrollTo({left: px - sc.clientWidth / 2, top: py - sc.clientHeight / 2});
    const card = svg.closest(".card");
    if (card) card.scrollIntoView({block: "nearest"});
  } else el.scrollIntoView({block: "center", inline: "center"});
}
function markSel() {
  for (const el of stage.querySelectorAll(".sel")) el.classList.remove("sel");
  if (!S.sel) return;
  for (const el of stage.querySelectorAll(`[data-id="${CSS.escape(S.sel)}"]`)) el.classList.add("sel");
  const card = stage.querySelector(`.card[data-spec="${CSS.escape(S.sel)}"]`);
  if (card) card.classList.add("sel");
}
function focusNode(id) { const el = byDataId(stage, id) || stage.querySelector(`[data-toggle="${CSS.escape(id)}"]`); if (el) el.focus({preventScroll: true}); }

// ---------- detail panel ----------
function link(id) {
  const n = N.get(id);
  if (!n) return `<code>${esc(id)}</code> <span class="mut">(not in this document)</span>`;
  const g = n.kind === "task" && n.status ? glyph(n.status) + " " : "";
  return `${g}<button type="button" class="lnk" data-go="${esc(id)}">${esc(nameOf(n))}</button>${n.ghost ? ` <span class="mut">(ghost: ${esc(n.ghost)})</span>` : ""}`;
}
const section = (title, body) => body ? `<h3>${esc(title)}</h3>${body}` : "";
const para = s => s ? `<p>${hi(s)}</p>` : "";
function statusBadge(st) {
  const k = taskKey(st);
  return k === UNKNOWN
    ? `<span class="st unknown" title="Not a task status of the schema">? unknown: ${esc(word(st))}</span>`
    : `<span class="st ${k}">${glyph(k)} ${esc(word(k))}</span>`;
}
function panel() {
  const p = $("#panel"), n = S.sel && N.get(S.sel);
  if (!n) { p.hidden = true; return; }
  const d = n.detail || {};
  let h = `<button type="button" class="close" data-close aria-label="Close details (Escape)">✕</button><div class="mut">${esc(n.ghost ? "ghost task" : n.kind)}</div>`;
  h += `<h2>${n.ghost ? esc(taskId(n)) : hi(n.label)}</h2>`;
  const badges = [];
  if (n.kind === "spec") {
    const st = specState(n), sb = specBucket(n);
    badges.push(`<span class="st ${sb}">${sb === UNKNOWN ? "? unknown: " : glyph(st) + " "}${esc(word(st))}</span>`);
    if (n.status && n.status !== st) badges.push(`<span class="mut">spec status: ${esc(word(n.status))}</span>`);
  } else if (n.kind === "task" && (n.status !== undefined || !n.ghost)) badges.push(statusBadge(n.status));
  else if (n.status) badges.push(`<span class="st">${esc(word(n.status))}</span>`);
  if (n.gated) badges.push(`<span class="st gate">⚑ human gate</span>`);
  else if (n.gate) badges.push(`<span class="st">gate: ${esc(n.gate)}</span>`);
  if (n.ready) badges.push(`<span class="st pending">○ ready</span>`);
  if (n.cycle) badges.push(`<span class="st warnf" title="On a dependency cycle: it can never become ready until the cycle is broken.">⟳ cycle</span>`);
  if (n.conflict || n.duplicate) badges.push(`<span class="st warnf" title="More than one live (unsuperseded) claim exists for this key; the newest is shown.">⚠ ${n.duplicate ? "duplicate" : "conflict"}</span>`);
  if (n.implicit) badges.push(`<span class="st draft" title="No ${n.kind === "tree" ? "Tree" : "Spec"} claim exists; synthesised from its children.">implicit</span>`);
  h += `<p>${badges.join(" ")}</p>`;
  if (n.ghost) h += `<p>${n.ghost === "missing" ? "A dependency names this task id, but no such task exists in its spec." : "This task exists but was filtered out when the document was generated; it is shown as context for a neighbour."}</p>`;
  if (n.kind === "task" && !n.ghost) {
    if (n.owner) h += `<p><b>owner</b> ${esc(n.owner)}</p>`;
    h += para(d.description);
    const ins = din.get(n.id) || [], outs = dout.get(n.id) || [];
    h += section("blocked by (not done)", (n.blocked_by || []).length ? `<ul>${n.blocked_by.map(i => `<li>${link(i)}</li>`).join("")}</ul>` : "");
    h += section("depends on", ins.length ? `<ul>${ins.map(i => `<li>${link(i)}</li>`).join("")}</ul>` : "");
    h += section("unblocks", outs.length ? `<ul>${outs.map(i => `<li>${link(i)}</li>`).join("")}</ul>` : "");
    h += section("files", (d.files || []).length ? `<ul>${d.files.map(f => `<li><code>${hi(f)}</code></li>`).join("")}</ul>` : "");
    h += section("acceptance", (d.acceptance || []).length ? `<ul>${d.acceptance.map(a => `<li>${hi(a.criterion)}${a.verify_cmd ? `<br><code>${hi(a.verify_cmd)}</code>` : ""}</li>`).join("")}</ul>` : "");
  }
  if (n.kind === "spec") {
    const r = n.rollup;
    if (r) h += `<p>${+r.total} tasks · ${Math.round(100 * r.done_ratio)}% done · ${+r.ready} ready · ${+r.gated} gated<br><span class="mut">${Object.entries(r.by_status).map(([k, v]) => `${glyph(k)} ${+v} ${esc(word(k))}`).join(" · ")}</span></p>`;
    h += section("goal", para(d.goal)) + section("constraints", para(d.constraints)) + section("decisions", para(d.decisions));
    if (n.outcome) h += section("outcome", `<p>${glyph(n.outcome.status)} ${esc(word(n.outcome.status))}${n.outcome.linked_spec ? ` → ${specLinkTo(n.outcome)}` : ""}</p>${para(n.outcome.note)}`);
    if (n.campaign) h += section("campaign", `<p>${esc(n.campaign.kind || "")} ${n.campaign.title ? "· " + hi(n.campaign.title) : ""}</p>${para(n.campaign.summary)}`);
    const rel = specLinks.filter(e => e.source === n.id || e.target === n.id);
    h += section("related specs", rel.length ? `<ul>${rel.map(e => `<li>${e.source === n.id ? (e.kind === "superseded_by" ? "superseded by" : "blocks") : (e.kind === "superseded_by" ? "supersedes" : "blocked by")} ${link(e.source === n.id ? e.target : e.source)}</li>`).join("")}</ul>` : "");
    const ds = discsOf(n.id);
    if (ds.length) {
      const shown = V.q && S.disc ? ds.filter(x => V.match.has(x.id)) : ds;
      h += section(`findings (${V.q && S.disc ? `${shown.length} of ${ds.length} match` : ds.length})`, `<ul>${shown.slice(0, 100).map(x => `<li><span class="mut">${esc(x.date || "")}</span> <button type="button" class="lnk" data-go="${esc(x.id)}">${hi(trunc(x.label, 160))}</button></li>`).join("")}</ul>`);
    } else if (n.discovery_count) h += `<p class="mut">${plural(+n.discovery_count, "finding")} (generate with --include discoveries to list them).</p>`;
    h += `<p><button type="button" class="lnk" data-focus="${esc(n.id)}">show this spec alone in Layered DAG</button></p>`;
  }
  if (n.kind === "tree") {
    const r = n.rollup;
    h += para(n.description || d.description);
    if (r) h += `<p>${+r.total} tasks · ${Math.round(100 * r.done_ratio)}% done · ${+r.ready} ready · ${+r.gated} gated</p>`;
  }
  if (n.kind === "discovery") {
    if (n.date) h += `<p class="mut">${esc(n.date)}</p>`;
    h += section("finding", para(d.finding || n.label)) + section("impact", para(d.impact)) + section("action", para(d.action));
  }
  if (n.parent) h += `<p>in ${link(n.parent)}</p>`;
  h += `<p class="ids">${esc(n.id)}${n.claim_iri ? "<br>" + esc(n.claim_iri) : ""}</p>`;
  if (n.claim_iris) h += section("conflicting claims", `<p class="mut">These live claims share this key and none supersedes another. Resolve with a supersession; see <code>synthesist conflicts</code>.</p><ul>${n.claim_iris.map(c => `<li><code>${esc(c)}</code></li>`).join("")}</ul>`);
  p.innerHTML = h;
  p.hidden = false;
}
// The server resolves the linked spec to its node id (linked_spec_id).
function specLinkTo(o) {
  return typeof o.linked_spec_id === "string" && N.has(o.linked_spec_id) ? link(o.linked_spec_id) : `<code>${esc(o.linked_spec)}</code>`;
}
$("#panel").addEventListener("click", e => {
  const a = e.target.closest("[data-go],[data-focus],[data-close]");
  if (!a) return;
  e.preventDefault();
  if (a.dataset.close !== undefined) { const was = S.sel; S.sel = null; panel(); markSel(); syncHash(); focusNode(was); }
  else if (a.dataset.go) select(a.dataset.go);
  else { S.focus = a.dataset.focus; S.view = "dag"; render(); }
});

// ---------- boot ----------
header(); legend();
perf.first_render_ms = render();
if (S.sel && N.has(S.sel)) select(S.sel);
perf.parse_to_render_ms = +(performance.now() - T0).toFixed(1);
perf.nav_to_render_ms = +performance.now().toFixed(1);
document.body.dataset.firstRenderMs = String(perf.first_render_ms);
document.body.dataset.navToRenderMs = String(perf.nav_to_render_ms);
document.body.dataset.ready = "1";
