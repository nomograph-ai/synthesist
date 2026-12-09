"use strict";
// synthesist graph page: reads the synthesist.graph/1 document inlined in
// #graph-data and renders an Overview (spec cards with roll-up bars) and a
// Layered DAG (left to right by dependency depth). No network access.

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
const $ = s => document.querySelector(s);
const esc = s => String(s ?? "").replace(/[&<>"']/g, c => ({"&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;"}[c]));
const flat = s => String(s ?? "").replace(/\s+/g, " ").trim();
const trunc = (s, k) => { s = flat(s); return s.length > k ? s.slice(0, k - 1).trimEnd() + "…" : s; };
const plural = (n, w, p) => `${n} ${n === 1 ? w : (p || w + "s")}`;
const DOC = JSON.parse(document.getElementById("graph-data").textContent);

// ---------- vocabulary ----------
const TASK_ST = ["pending", "in_progress", "done", "blocked", "waiting", "cancelled"];
const SPEC_ST = ["draft", "active", "done", "superseded"];
const GLYPH = {pending: "○", in_progress: "▶", done: "✓", blocked: "⊘", waiting: "‖", cancelled: "✕",
  draft: "✎", active: "●", superseded: "↷", completed: "✓", abandoned: "✕", deferred: "‖", superseded_by: "↷"};
const glyph = s => GLYPH[s] || "?";
const word = s => s ? String(s).replace(/_/g, " ") : "no status";
// The spec filter matches effective_state (the outcome when there is one)
// mapped onto the four spec statuses.
const SPEC_BUCKET = {draft: "draft", active: "active", done: "done", superseded: "superseded",
  completed: "done", abandoned: "done", deferred: "draft", superseded_by: "superseded"};
const SPEC_BUCKET_HELP = {draft: "draft, or outcome deferred", active: "active, or no status",
  done: "done, or outcome completed / abandoned", superseded: "superseded, or outcome superseded_by"};
const specState = s => s.effective_state || s.status || null;
const specBucket = s => SPEC_BUCKET[specState(s)] || "active";
// Roll-up buckets for a task, in bar order.
const BUCKETS = [
  ["done", "done", "✓"], ["prog", "in flight", "▶"], ["ready", "ready", "○"], ["gated", "gated (human)", "⚑"],
  ["wait", "waiting", "‖"], ["blk", "blocked / open deps", "⊘"], ["canc", "cancelled", "✕"]];
function bucket(n) {
  if (n.status === "done") return "done";
  if (n.status === "cancelled") return "canc";
  if (n.status === "in_progress") return "prog";
  if (n.gated) return "gated";
  if (n.status === "pending" && n.ready) return "ready";
  if (n.status === "waiting") return "wait";
  return "blk";
}

// ---------- index ----------
const N = new Map(), kids = new Map(), din = new Map(), dout = new Map(), edgeOf = new Map(), specLinks = [];
const push = (m, k, v) => { let a = m.get(k); if (!a) m.set(k, a = []); a.push(v); };
for (const n of DOC.nodes) { N.set(n.id, n); if (n.parent) push(kids, n.parent, n); }
for (const e of DOC.edges) {
  if (e.kind === "depends_on") {
    push(din, e.target, e.source); push(dout, e.source, e.target);
    edgeOf.set(e.source + "\u0000" + e.target, e);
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
  hay.set(n.id, parts.filter(Boolean).join("\n").toLowerCase());
}
const extraSt = [...new Set(DOC.nodes.filter(n => n.kind === "task" && !n.ghost && !TASK_ST.includes(n.status)).map(n => n.status))];
const ALL_TASK_ST = TASK_ST.concat(extraSt);

// ---------- state (initial values from the URL hash, then the document) ----------
const H = new URLSearchParams(location.hash.slice(1));
const F = DOC.filters || {};
const list = k => H.has(k) ? H.get(k).split(",").filter(Boolean) : null;
const docNarrowedSpecs = (F.spec || []).length || (F.tree || []).length || (F.spec_status || []).length;
const S = {
  view: H.get("view") || (nTasks > 300 ? "overview" : "dag"),
  q: H.has("q") ? H.get("q") : (typeof F.search === "string" ? F.search.trim() : ""),
  hide: H.get("hide") === "1",
  disc: H.get("disc") === "1",
  tst: new Set(list("tasks") || ALL_TASK_ST),
  // Default: active + draft specs; everything when the document was
  // already narrowed to particular specs or spec statuses.
  sst: new Set(list("specs") || (docNarrowedSpecs ? SPEC_ST : ["draft", "active"])),
  open: new Set(list("open") || []),
  focus: H.get("focus") || null,
  sel: H.get("sel") || null,
  zoom: 1,
  cap: H.has("cap") ? +H.get("cap") : 1500,
};
$("#q").value = S.q; $("#hide").checked = S.hide; $("#disc").checked = S.disc;
if (nDisc) $("#disc-wrap").hidden = false;

// ---------- visibility ----------
let V;
function compute() {
  const q = S.q.trim().toLowerCase();
  const match = new Set();
  let nodeMatches = 0, discMatches = 0;
  if (q) for (const [id, h] of hay) {
    if (!h.includes(q)) continue;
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
      if (!S.tst.has(n.status)) continue;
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
  V = {q, match, vis, shownTasks, hiddenSpecs, nodeMatches, discMatches};
}
function hi(s) {
  s = String(s ?? "");
  if (!V.q) return esc(s);
  const lo = s.toLowerCase();
  let out = "", i = 0, j;
  while ((j = lo.indexOf(V.q, i)) >= 0) { out += esc(s.slice(i, j)) + "<mark>" + esc(s.slice(j, j + V.q.length)) + "</mark>"; i = j + V.q.length; }
  return out + esc(s.slice(i));
}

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
  add(a.conflict_nodes, "node has", "nodes have", "conflicting live heads (⚠)");
  add(a.duplicate_trees, "duplicate tree claim", "duplicate tree claims");
  add(a.implicit_trees, "implicit tree", "implicit trees", "(no Tree claim)");
  add(a.implicit_specs, "implicit spec", "implicit specs", "(tasks without a Spec claim)");
  add(a.cycle_edges, "dependency-cycle edge", "dependency-cycle edges", "(⟳)");
  add(a.dangling_edges, "dependency names", "dependencies name", "a missing task");
  if (w.length) { const el = $("#warn"); el.hidden = false; el.textContent = "⚠ Data warnings: " + w.join(" · ") + "."; }
}
function legend() {
  const node = (cls, l1, l2, extra = "") => `<span class="lg"><svg class="g" width="124" height="44" viewBox="-6 -10 124 44" aria-hidden="true"><g class="n ${cls}"><rect class="box" width="112" height="30" rx="5"/>${extra}<text class="l1" x="6" y="13">${l1}</text><text class="l2" x="6" y="25">${l2}</text></g></svg></span>`;
  const gate = `<rect class="gate-ring" x="-4" y="-4" width="120" height="38" rx="8"/><g class="tag"><rect x="70" y="-9" width="44" height="15" rx="7"/><text x="75" y="2">⚑ gate</text></g>`;
  const flag = g => `<g class="flagb"><circle cx="-1" cy="-1" r="7"/><text x="-1" y="3" text-anchor="middle">${g}</text></g>`;
  $("#legend-body").innerHTML =
    `<span class="mut">bars:</span>` + BUCKETS.map(([k, w, g]) => `<span class="lg"><i class="sw b-${k}"></i>${g} ${w}</span>`).join("") +
    `<span class="mut">tasks:</span>` +
    node("st-pending", "○ ready", "pending, deps done") + node("st-pending notready", "○ not ready", "pending, dashed") +
    node("st-in_progress", "▶ in progress", "thick border") + node("st-done", "✓ done", "") +
    node("st-blocked", "⊘ blocked", "heavy border") + node("st-waiting", "‖ waiting", "dotted border") +
    node("st-cancelled", "✕ cancelled", "struck through") + node("st-pending", "human gate", "ring + tag", gate) +
    node("st-pending ghost", "ghost", "context only") + node("st-pending", "⚠ conflict", "⟳ cycle", flag("!"));
}

// ---------- controls ----------
function chips() {
  const tc = {}, sc = {};
  for (const s of specs) {
    const b = specBucket(s);
    sc[b] = (sc[b] || 0) + 1;
    if (S.sst.has(b)) for (const n of tasksOf(s.id)) tc[n.status] = (tc[n.status] || 0) + 1;
  }
  $("#tf").innerHTML = `<span class="mut">tasks</span>` + ALL_TASK_ST.map(k =>
    `<button type="button" class="chip" data-t="${esc(k)}" aria-pressed="${S.tst.has(k)}">${glyph(k)} ${esc(word(k))} <span class="cnt">${tc[k] || 0}</span></button>`).join("");
  $("#sf").innerHTML = `<span class="mut">specs</span>` + SPEC_ST.map(k =>
    `<button type="button" class="chip" data-s="${k}" aria-pressed="${S.sst.has(k)}" title="${esc(SPEC_BUCKET_HELP[k])}">${glyph(k)} ${k} <span class="cnt">${sc[k] || 0}</span></button>`).join("");
  for (const b of document.querySelectorAll("button.view")) b.setAttribute("aria-pressed", String(b.dataset.view === S.view));
  const q = V.q;
  $("#qcount").textContent = q ? `${plural(V.nodeMatches, "match", "matches")}` : "";
  $("#disccount").textContent = q ? `(${plural(V.discMatches, "match", "matches")})` : `(${nDisc})`;
}
const toggle = (set, k) => { set.has(k) ? set.delete(k) : set.add(k); };
document.querySelector("header").addEventListener("click", e => {
  const b = e.target.closest("button");
  if (!b) return;
  if (b.dataset.t) toggle(S.tst, b.dataset.t);
  else if (b.dataset.s) toggle(S.sst, b.dataset.s);
  else if (b.dataset.view) { S.view = b.dataset.view; S.focus = null; }
  else if (b.id === "openwork") { S.tst = new Set(ALL_TASK_ST.filter(k => k !== "done" && k !== "cancelled")); S.sst = new Set(["draft", "active"]); }
  else if (b.id === "showall") { S.tst = new Set(ALL_TASK_ST); S.sst = new Set(SPEC_ST); S.q = ""; $("#q").value = ""; S.focus = null; }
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
  else if (e.key === "Escape" && S.sel) { const was = S.sel; S.sel = null; panel(); focusNode(was); }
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
  const hs = new URLSearchParams();
  hs.set("view", S.view);
  if (S.q) hs.set("q", S.q);
  if (S.hide) hs.set("hide", "1");
  if (S.disc) hs.set("disc", "1");
  hs.set("tasks", [...S.tst].join(",")); hs.set("specs", [...S.sst].join(","));
  if (S.open.size) hs.set("open", [...S.open].join(","));
  if (S.focus) hs.set("focus", S.focus);
  if (S.sel) hs.set("sel", S.sel);
  try { history.replaceState(null, "", "#" + hs); } catch (_) { /* file:// in some browsers */ }
  return perf.last_render_ms;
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
  const all = tasksOf(s.id), ts = all.filter(n => S.tst.has(n.status));
  const c = {};
  for (const [k] of BUCKETS) c[k] = 0;
  for (const n of ts) c[bucket(n)]++;
  const tot = ts.length || 1;
  const words = BUCKETS.filter(([k]) => c[k]).map(([k, w, g]) => `${g} ${c[k]} ${w}`);
  const bar = `<div class="bar" role="img" aria-label="${esc(words.join(", ") || "no tasks")}">` +
    BUCKETS.map(([k]) => c[k] ? `<i class="b-${k}" style="width:${(100 * c[k] / tot).toFixed(2)}%"></i>` : "").join("") + `</div>`;
  let text = ts.length ? words.join(" · ") : (all.length ? "no tasks under the current task filter" : "no tasks");
  if (s.rollup && all.length < s.rollup.total) text += ` · document holds ${all.length} of ${s.rollup.total} tasks`;
  return {bar, text};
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
    h += `<details class="tree${tm ? " match" : ""}" open><summary><span class="tname">${hi(tr.label)}</span> <span class="cnt">${plural(ss.length, "spec")} shown · ${r.total} tasks · ${Math.round(100 * r.done_ratio)}% done · ${r.ready} ready · ${r.gated} gated${flags ? " · " + esc(flags) : ""}</span></summary><div class="cards">`;
    for (const s of ss) {
      nspec++;
      const v = V.vis.get(s.id), rb = rollBar(s), state = specState(s), open = S.open.has(s.id);
      const m = V.q && v.hit;
      const cls = `card b-${specBucket(s)}${s.implicit ? " implicit" : ""}${m ? " match" : ""}${V.q && !m ? " dim" : ""}${open ? " open" : ""}${S.sel === s.id ? " sel" : ""}`;
      const flags = [s.implicit ? "implicit spec (tasks without a Spec claim)" : "", s.conflict ? "⚠ conflicting live heads" : "",
        s.discovery_count ? plural(s.discovery_count, "finding") : ""].filter(Boolean);
      let mtxt = "";
      if (m) mtxt = ` · <b>${[v.tm ? plural(v.tm, "task match", "task matches") : "", v.specHit ? "spec matches" : "", v.discHits ? plural(v.discHits, "finding match", "finding matches") : ""].filter(Boolean).join(", ")}</b>`;
      h += `<div class="${cls}" data-spec="${esc(s.id)}">` +
        `<div class="card-h" role="button" tabindex="0" aria-expanded="${open}" data-toggle="${esc(s.id)}" title="${esc(open ? "Collapse" : "Expand the task DAG")}">` +
        `<span><span class="tw" aria-hidden="true">${open ? "▾" : "▸"}</span>${hi(s.label)}</span>` +
        `<span class="st ${esc(specBucket(s))}">${glyph(state)} ${esc(word(state))}</span></div>${rb.bar}` +
        `<div class="sub">${esc(rb.text)}${flags.length ? " · " + esc(flags.join(" · ")) : ""}${mtxt}</div>` +
        (open ? `<div class="acts"><a class="lnk" data-go="${esc(s.id)}" tabindex="0">spec details</a> · <a class="lnk" data-focus="${esc(s.id)}" tabindex="0">open in Layered DAG</a></div><div class="inline" data-inline="${esc(s.id)}"></div>` : "") +
        `</div>`;
    }
    h += `</div></details>`;
  }
  st.innerHTML = nspec ? h : `<div class="empty">Nothing matches the current filters.${esc(hiddenNote())}</div>`;
  for (const box of st.querySelectorAll(".inline")) {
    const lay = layoutSpecs([box.dataset.inline], 0);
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
  if (t.matches("[data-toggle],[data-go],[data-focus],.n,.sbox")) { e.preventDefault(); t.dispatchEvent(new MouseEvent("click", {bubbles: true})); }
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
// Lay out spec boxes; cap > 0 stops adding specs once that many task nodes are placed.
function layoutSpecs(sids, cap) {
  const boxes = [];
  let drawn = 0, skipped = 0;
  for (const sid of sids) {
    const ids = specNodes(sid);
    if (cap > 0 && boxes.length && drawn + ids.length > cap) { skipped++; continue; }
    const key = sid + "|" + ids.join(",");
    let l = layCache.get(key);
    if (!l) { l = ids.length ? layerSpec(ids) : {xy: new Map(), w: 240, h: 0}; layCache.set(key, l); }
    boxes.push({sid, l, w: Math.max(l.w, 240) + 2 * PAD, h: l.h + 2 * PAD + TITLE});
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
  return {boxes, heads, w: W, h: cy + rowH, drawn, skipped};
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
  $("#notice").innerHTML = `<span class="zoom" role="group" aria-label="Zoom"><button type="button" data-zoom="out" aria-label="Zoom out">−</button><button type="button" data-zoom="reset" aria-label="Zoom to 100%">${Math.round(S.zoom * 100)}%</button><button type="button" data-zoom="in" aria-label="Zoom in">+</button><button type="button" data-zoom="fit">fit width</button></span> ` +
    (S.focus ? `Showing one spec. <a class="lnk" data-unfocus tabindex="0">show all specs</a>. ` : "") +
    `<b>${lay.boxes.length}</b> specs, <b>${lay.drawn}</b> task nodes drawn` +
    (lay.skipped ? `; <b>${lay.skipped}</b> more specs not drawn (limit ${S.cap} nodes): narrow with search or the filters above, or use Overview.` : ".") +
    matchNote() + esc(hiddenNote()) + " Scroll or drag to pan.";
}
$("#notice").addEventListener("click", e => {
  const a = e.target.closest("[data-zoom],[data-unfocus]");
  if (!a) return;
  e.preventDefault();
  if (a.dataset.zoom) zoomBy(a.dataset.zoom); else { S.focus = null; render(); }
});
$("#notice").addEventListener("keydown", e => { if (e.key === "Enter" && e.target.matches("[data-unfocus]")) e.target.click(); });
function zoomBy(how) {
  const svg = stage.querySelector("svg.g");
  if (how === "in") S.zoom = Math.min(2.5, S.zoom * 1.25);
  else if (how === "out") S.zoom = Math.max(0.2, S.zoom / 1.25);
  else if (how === "reset") S.zoom = 1;
  else if (how === "fit" && svg) S.zoom = Math.min(1.5, Math.max(0.2, (stage.clientWidth - 20) / svg._w));
  render();
}

// ---------- svg drawing ----------
function nodeSvg(id, x, y, v) {
  const n = N.get(id);
  if (!n) return "";
  const ghost = !!n.ghost || v.ghosts.has(id), m = V.match.has(id) && !ghost;
  const st = n.status || "unknown";
  const cls = `n st-${st}${st === "pending" && !n.ready ? " notready" : ""}${ghost ? " ghost" : ""}${m ? " match" : ""}${V.q && !m && !ghost ? " dim" : ""}${S.sel === id ? " sel" : ""}`;
  let l1, l2, title;
  if (n.ghost) {
    const why = n.ghost === "missing" ? "missing: no task with this id" : `filtered out of this document${n.status ? ": " + word(n.status) : ""}`;
    l1 = `${n.status ? glyph(n.status) + " " : ""}${trunc(taskId(n), 28)}`; l2 = n.ghost === "missing" ? "ghost · missing" : "ghost · " + word(n.status);
    title = `Ghost task ${taskId(n)} (${why})`;
  } else {
    l1 = `${glyph(st)} ${trunc(n.label, 30)}`;
    l2 = [trunc(n.task_id, 14), word(st), n.ready ? "ready" : "", ghost ? "hidden by filter" : ""].filter(Boolean).join(" · ");
    title = `${n.label}\n${n.task_id} · ${word(st)}${n.ready ? " · ready" : ""}${n.gated ? " · human gate" : ""}${ghost ? "\n(context: hidden by the current filters)" : ""}`;
  }
  const why = [];
  if (n.cycle) why.push("on a dependency cycle: can never become ready until the cycle is broken");
  if (n.conflict) why.push(`conflicting live heads: ${(n.claim_iris || []).length} unsuperseded claims for this task; the newest is shown`);
  if (why.length) title += "\n⚠ " + why.join("\n⚠ ");
  let extra = "";
  if (n.gated) extra += `<rect class="gate-ring" x="-4" y="-4" width="${NW + 8}" height="${NH + 8}" rx="8"/><g class="tag"><rect x="${NW - 50}" y="-10" width="52" height="16" rx="8"/><text x="${NW - 44}" y="2">⚑ gate</text></g>`;
  if (why.length) extra += `<g class="flagb"><circle cx="0" cy="0" r="8"/><text x="0" y="4" text-anchor="middle">${n.cycle ? "⟳" : "!"}</text></g>`;
  const label = `${ghost ? "ghost " : ""}${n.gated ? "human-gated " : ""}${word(st)} task ${n.ghost ? taskId(n) : n.task_id}: ${n.ghost ? "" : trunc(n.label, 80)}${why.length ? " (warning: " + why.join("; ") + ")" : ""}`;
  return `<g class="${cls}" data-id="${esc(id)}" tabindex="0" role="button" aria-label="${esc(label)}" transform="translate(${x.toFixed(1)},${y.toFixed(1)})"><title>${esc(title)}</title><rect class="box" width="${NW}" height="${NH}" rx="5"/>${extra}<text class="l1" x="8" y="16">${esc(l1)}</text><text class="l2" x="8" y="31">${esc(l2)}</text></g>`;
}
function drawSvg(host, lay, zoom) {
  const out = [], pos = new Map(), q = V.q;
  for (const [tr, y] of lay.heads || []) out.push(`<text class="tree-t${V.match.has(tr) ? " match" : ""}" data-id="${esc(tr)}" x="0" y="${y}">${esc(N.get(tr).label)}</text>`);
  for (const b of lay.boxes) {
    const s = N.get(b.sid), v = V.vis.get(b.sid), ox = b.x + PAD, oy = b.y + PAD + TITLE, r = s.rollup || {by_status: {}, total: 0};
    const state = specState(s);
    const flags = [s.implicit ? "implicit" : "", s.conflict ? "⚠ conflict" : "", v.discHits ? plural(v.discHits, "finding match", "finding matches") : ""].filter(Boolean).join(" · ");
    const t = `${glyph(state)} ${trunc(s.label, Math.max(18, b.w / 7.4 - 26))} · ${word(state)} · ${r.by_status.done || 0}/${r.total} done${flags ? " · " + flags : ""}`;
    pos.set(b.sid, [b.x + b.w / 2, b.y + b.h / 2]);
    out.push(`<g class="sbox b-${specBucket(s)}${s.implicit ? " implicit" : ""}${v.specHit && q ? " match" : ""}${S.sel === b.sid ? " sel" : ""}" data-id="${esc(b.sid)}" tabindex="0" role="button" aria-label="${esc("spec " + s.label + ", " + word(state))}"><title>${esc(`spec ${s.label} (${word(state)})${s.implicit ? "\nimplicit: tasks exist but no Spec claim" : ""}${s.conflict ? "\n⚠ conflicting live heads" : ""}`)}</title><rect class="frame" x="${b.x}" y="${b.y}" width="${b.w}" height="${b.h}" rx="9"/><text class="title" x="${b.x + 10}" y="${b.y + 20}">${esc(t)}</text></g>`);
    const P = id => { const p = b.l.xy.get(id); return [ox + p[0], oy + p[1]]; };
    for (const id of b.l.xy.keys()) for (const tgt of dout.get(id) || []) {
      if (!b.l.xy.has(tgt)) continue;
      const [x1, y1] = P(id), [x2, y2] = P(tgt), e = edgeOf.get(id + "\u0000" + tgt) || {};
      let d;
      if (x2 > x1 + NW / 2) { const sx = x1 + NW, sy = y1 + NH / 2, tx = x2, ty = y2 + NH / 2, mx = (sx + tx) / 2; d = `M${sx},${sy}C${mx},${sy} ${mx},${ty} ${tx - 3},${ty}`; }
      else { const sx = x1 + NW / 2, sy = y1 + NH, tx = x2 + NW / 2, ty = y2; d = `M${sx},${sy}C${sx + 60},${sy + 40} ${tx + 60},${ty - 40} ${tx},${ty - 3}`; } // back edge (cycle)
      const gh = v.ghosts.has(id) || v.ghosts.has(tgt) || N.get(id).ghost || N.get(tgt).ghost;
      const bad = e.cycle ? " cycle" : e.dangling ? " dangling" : "";
      out.push(`<path class="e${gh ? " ghost" : ""}${bad}${q && !bad && !(V.match.has(id) || V.match.has(tgt)) ? " dim" : ""}" d="${d}" marker-end="url(#${bad ? "ahr" : "ah"})" data-s="${esc(id)}" data-t="${esc(tgt)}"><title>${esc(e.cycle ? "dependency on a cycle" : e.dangling ? "dependency on a missing task" : "prerequisite → dependent")}</title></path>`);
    }
    for (const id of b.l.xy.keys()) { const [x, y] = P(id); pos.set(id, [x + NW / 2, y + NH / 2]); out.push(nodeSvg(id, x, y, v)); }
  }
  const pad = 20, W = lay.w + 2 * pad, Hh = lay.h + 2 * pad;
  host.insertAdjacentHTML("beforeend", `<svg class="g" width="${(W * zoom).toFixed(0)}" height="${(Hh * zoom).toFixed(0)}" viewBox="${-pad} ${-pad} ${W} ${Hh}" role="group" aria-label="task dependency graph"><defs><marker id="ah" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto"><path d="M0,0L10,5L0,10z" fill="currentColor"/></marker><marker id="ahr" viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto"><path d="M0,0L10,5L0,10z" fill="#c0392b"/></marker></defs>${out.join("")}</svg>`);
  const svg = host.lastElementChild;
  Object.assign(svg, {_pos: pos, _zoom: zoom, _pad: pad, _w: W});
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
}
function specOf(n) { return n.kind === "spec" ? n.id : (n.kind === "task" || n.kind === "discovery") ? n.parent : null; }
function revealNode(id) {
  const n = N.get(id), sid = specOf(n);
  let el = stage.querySelector(`[data-id="${CSS.escape(id)}"]`);
  if (!el && sid && V.vis.has(sid)) {
    if (S.view === "overview") { if (n.kind !== "spec") S.open.add(sid); }
    else if (n.kind !== "tree") S.focus = sid;
    render();
    el = stage.querySelector(`[data-id="${CSS.escape(id)}"]`);
  } else { markSel(); panel(); }
  if (!el && S.view === "overview" && sid) el = stage.querySelector(`.card[data-spec="${CSS.escape(sid)}"]`);
  if (!el && n.kind === "tree") el = [...stage.querySelectorAll("details.tree")].find(d => d.querySelector(".tname")?.textContent === n.label);
  if (!el) { $("#notice").insertAdjacentHTML("beforeend", ` <b>${esc(nameOf(n))}</b> is not shown under the current filters.`); return; }
  centerOn(el, id);
}
function centerOn(el, id) {
  const svg = el.closest("svg.g");
  if (svg && svg._pos.has(id)) {
    const [x, y] = svg._pos.get(id), z = svg._zoom, sc = svg.parentElement;
    const sr = svg.getBoundingClientRect(), cr = sc.getBoundingClientRect();
    const px = (x + svg._pad) * z + sr.left - cr.left + sc.scrollLeft;
    const py = (y + svg._pad) * z + sr.top - cr.top + sc.scrollTop;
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
function focusNode(id) { const el = stage.querySelector(`[data-id="${CSS.escape(id)}"]`) || stage.querySelector(`[data-toggle="${CSS.escape(id)}"]`); if (el) el.focus({preventScroll: true}); }

// ---------- detail panel ----------
function link(id) {
  const n = N.get(id);
  if (!n) return `<code>${esc(id)}</code> <span class="mut">(not in this document)</span>`;
  const g = n.kind === "task" && n.status ? glyph(n.status) + " " : "";
  return `${g}<a class="lnk" data-go="${esc(id)}" tabindex="0">${esc(nameOf(n))}</a>${n.ghost ? ` <span class="mut">(ghost: ${esc(n.ghost)})</span>` : ""}`;
}
const section = (title, body) => body ? `<h3>${esc(title)}</h3>${body}` : "";
const para = s => s ? `<p>${hi(s)}</p>` : "";
function panel() {
  const p = $("#panel"), n = S.sel && N.get(S.sel);
  if (!n) { p.hidden = true; return; }
  const d = n.detail || {};
  let h = `<button type="button" class="close" data-close aria-label="Close details (Escape)">✕</button><div class="mut">${esc(n.ghost ? "ghost task" : n.kind)}</div>`;
  h += `<h2>${n.ghost ? esc(taskId(n)) : hi(n.label)}</h2>`;
  const badges = [];
  if (n.kind === "spec") { const st = specState(n); badges.push(`<span class="st ${esc(specBucket(n))}">${glyph(st)} ${esc(word(st))}</span>`); if (n.status && n.status !== st) badges.push(`<span class="mut">spec status: ${esc(word(n.status))}</span>`); }
  else if (n.status) badges.push(`<span class="st ${esc(n.status)}">${glyph(n.status)} ${esc(word(n.status))}</span>`);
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
    h += section("blocked by (not done)", n.blocked_by.length ? `<ul>${n.blocked_by.map(i => `<li>${link(i)}</li>`).join("")}</ul>` : "");
    h += section("depends on", ins.length ? `<ul>${ins.map(i => `<li>${link(i)}</li>`).join("")}</ul>` : "");
    h += section("unblocks", outs.length ? `<ul>${outs.map(i => `<li>${link(i)}</li>`).join("")}</ul>` : "");
    h += section("files", (d.files || []).length ? `<ul>${d.files.map(f => `<li><code>${hi(f)}</code></li>`).join("")}</ul>` : "");
    h += section("acceptance", (d.acceptance || []).length ? `<ul>${d.acceptance.map(a => `<li>${hi(a.criterion)}${a.verify_cmd ? `<br><code>${hi(a.verify_cmd)}</code>` : ""}</li>`).join("")}</ul>` : "");
  }
  if (n.kind === "spec") {
    const r = n.rollup;
    if (r) h += `<p>${r.total} tasks · ${Math.round(100 * r.done_ratio)}% done · ${r.ready} ready · ${r.gated} gated<br><span class="mut">${Object.entries(r.by_status).map(([k, v]) => `${glyph(k)} ${v} ${esc(word(k))}`).join(" · ")}</span></p>`;
    h += section("goal", para(d.goal)) + section("constraints", para(d.constraints)) + section("decisions", para(d.decisions));
    if (n.outcome) h += section("outcome", `<p>${glyph(n.outcome.status)} ${esc(word(n.outcome.status))}${n.outcome.linked_spec ? ` → ${specLinkTo(n, n.outcome.linked_spec)}` : ""}</p>${para(n.outcome.note)}`);
    if (n.campaign) h += section("campaign", `<p>${esc(n.campaign.kind || "")} ${n.campaign.title ? "· " + hi(n.campaign.title) : ""}</p>${para(n.campaign.summary)}`);
    const rel = specLinks.filter(e => e.source === n.id || e.target === n.id);
    h += section("related specs", rel.length ? `<ul>${rel.map(e => `<li>${e.source === n.id ? (e.kind === "superseded_by" ? "superseded by" : "blocks") : (e.kind === "superseded_by" ? "supersedes" : "blocked by")} ${link(e.source === n.id ? e.target : e.source)}</li>`).join("")}</ul>` : "");
    const ds = discsOf(n.id);
    if (ds.length) {
      const shown = V.q && S.disc ? ds.filter(x => V.match.has(x.id)) : ds;
      h += section(`findings (${V.q && S.disc ? `${shown.length} of ${ds.length} match` : ds.length})`, `<ul>${shown.slice(0, 100).map(x => `<li><span class="mut">${esc(x.date || "")}</span> <a class="lnk" data-go="${esc(x.id)}" tabindex="0">${hi(trunc(x.label, 160))}</a></li>`).join("")}</ul>`);
    } else if (n.discovery_count) h += `<p class="mut">${plural(n.discovery_count, "finding")} (generate with --include discoveries to list them).</p>`;
    h += `<p><a class="lnk" data-focus="${esc(n.id)}" tabindex="0">show this spec alone in Layered DAG</a></p>`;
  }
  if (n.kind === "tree") {
    const r = n.rollup;
    h += para(n.description || d.description);
    if (r) h += `<p>${r.total} tasks · ${Math.round(100 * r.done_ratio)}% done · ${r.ready} ready · ${r.gated} gated</p>`;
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
function specLinkTo(n, ref) {
  const tree = n.parent.slice(5), id = ref.includes("/") ? "spec:" + ref : `spec:${tree}/${ref}`;
  return N.has(id) ? link(id) : `<code>${esc(ref)}</code>`;
}
$("#panel").addEventListener("click", e => {
  const a = e.target.closest("[data-go],[data-focus],[data-close]");
  if (!a) return;
  e.preventDefault();
  if (a.dataset.close !== undefined) { const was = S.sel; S.sel = null; panel(); markSel(); focusNode(was); }
  else if (a.dataset.go) select(a.dataset.go);
  else { S.focus = a.dataset.focus; S.view = "dag"; render(); }
});
$("#panel").addEventListener("keydown", e => {
  if (e.key === "Enter" && e.target.matches("a.lnk")) { e.preventDefault(); e.target.click(); }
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
