/* Work graph view: the dependency grid of every task, a seeded example run of order 1, hover and focus arrows,
   and the side panel (task record, ready list, live leases, journal). All task data comes from PF.spec. */
(() => {
  'use strict';

  const spec = PF.spec;
  const esc = PF.esc;
  const SIM = spec.sim;
  const LOOPS = spec.pool.loops;
  const T = spec.tasks;
  const REDUCED = (() => { try { return window.matchMedia('(prefers-reduced-motion: reduce)').matches; } catch (e) { return false; } })();
  const NS = 'http://www.w3.org/2000/svg';

  const byId = {};
  T.forEach(t => { byId[t.id] = t; });
  const stageById = {};
  spec.stages.forEach((s, i) => { s.idx = i; stageById[s.id] = s; });
  const phaseById = {};
  spec.phases.forEach(p => { phaseById[p.id] = p; });
  const rungById = {};
  spec.rungs.forEach(r => { rungById[r.id] = r; });
  const oracleById = {};
  spec.oracles.forEach(o => { oracleById[o.id] = o; });
  const kindById = {};
  spec.kinds.forEach(k => { kindById[k.id] = k; });
  const pageById = {};
  spec.pages.forEach(p => { pageById[p.id] = p; });
  const oldById = {};
  spec.old.forEach(o => { oldById[o.id] = o; });
  const STATUS_LABEL = { done: 'done', active: 'active', ready: 'ready', blocked: 'blocked', person: 'needs a person' };
  const FILTER_STATUS = ['done', 'active', 'ready', 'blocked', 'person'];
  const LOCK_SVG = '<svg class="g-lock" viewBox="0 0 12 12" aria-hidden="true"><path d="M3.6 5.6V4.1a2.4 2.4 0 0 1 4.8 0v1.5"/><rect x="2.4" y="5.6" width="7.2" height="5.2" rx="1"/></svg>';

  /* ---------- derived structure (static, from the spec) ---------- */
  const feeds = {}, usedBy = {}, stepMemo = {}, remMemo = {};
  T.forEach(t => { feeds[t.id] = []; usedBy[t.id] = []; });
  T.forEach(t => {
    t.needs.forEach(n => feeds[n].push(t.id));
    t.uses.forEach(u => usedBy[u].push(t.id));
  });
  const step = id => {
    if (stepMemo[id]) return stepMemo[id];
    let m = 0;
    byId[id].needs.forEach(n => { m = Math.max(m, step(n)); });
    return (stepMemo[id] = m + 1);
  };
  const remaining = id => {
    if (remMemo[id] !== undefined) return remMemo[id];
    let m = 0;
    feeds[id].forEach(f => { m = Math.max(m, 1 + remaining(f)); });
    return (remMemo[id] = m);
  };
  T.forEach(t => step(t.id));
  const STEPS = Math.max(...T.map(t => stepMemo[t.id]));
  const perStep = [];
  for (let s = 1; s <= STEPS; s++) perStep[s] = T.filter(t => stepMemo[t.id] === s).length;
  const WIDEST = Math.max(...perStep.slice(1));
  const critical = id => stepMemo[id] + remaining(id) === STEPS;
  const phaseOf = t => spec.flow[t.flow[0] - 1].phase;
  const laneOf = t => stageById[t.stage].lanes.find(l => l.id === t.lane) || { id: t.lane, name: t.lane };
  const LINKS = T.reduce((n, t) => n + t.needs.length + t.uses.length, 0);
  // Ready-list order: longest chain still hanging on the task, then stage order, then step, then id.
  const RANK = T.map(t => t.id).sort((a, b) =>
    (remaining(b) - remaining(a)) ||
    (stageById[byId[a].stage].idx - stageById[byId[b].stage].idx) ||
    (stepMemo[a] - stepMemo[b]) ||
    (a < b ? -1 : a > b ? 1 : 0));
  const flowRange = t => {
    const names = [];
    for (let n = t.flow[0]; n <= t.flow[1]; n++) names.push(spec.flow[n - 1].name);
    const span = t.flow[0] === t.flow[1] ? `flow ${t.flow[0]}` : `flow ${t.flow[0]}–${t.flow[1]}`;
    return `${span} ${names.join(' → ')}`;
  };

  /* ---------- seeded example run ---------- */
  function mulberry32(a) {
    return function () {
      a |= 0; a = a + 0x6D2B79F5 | 0;
      let t = Math.imul(a ^ a >>> 15, 1 | a);
      t = t + Math.imul(t ^ t >>> 7, 61 | t) ^ t;
      return ((t ^ t >>> 14) >>> 0) / 4294967296;
    };
  }
  let rand = mulberry32(SIM.seed);
  const R = () => rand();
  const baseDur = t => (SIM.duration[t.id] ?? SIM.duration[t.kind] ?? 6);
  const newDur = t => baseDur(t) * (1 + SIM.jitter * (2 * R() - 1));

  let S = null;

  function freshRun(mode) {
    rand = mulberry32(SIM.seed);
    const rt = {};
    T.forEach(t => {
      const r = { id: t.id, status: t.state, tries: t.tries || 1, progress: null, lease: null, dur: 6, failed: false };
      if (mode === 'order') {
        r.status = t.needs.length ? 'blocked' : (t.kind === 'person' ? 'person' : 'ready');
        r.tries = 1;
      } else if (t.state === 'active') {
        r.progress = t.progress || 0;
        r.lease = t.lease;
      }
      if (r.status === 'active') r.dur = newDur(t);
      rt[t.id] = r;
    });
    return { rt, log: [], transients: [], anim: {}, dirty: new Set(), running: !REDUCED, speed: 1, time: 0,
      finished: false, last: performance.now(), edgesDirty: true };
  }

  const log = msg => { S.log.push(msg); };

  function counts() {
    const c = { done: 0, active: 0, ready: 0, blocked: 0, person: 0 };
    T.forEach(t => { c[S.rt[t.id].status] += 1; });
    return c;
  }

  function startTask(r, t, lease) {
    r.status = 'active';
    r.lease = lease;
    r.progress = 0;
    r.dur = newDur(t);
    S.dirty.add(r.id);
  }

  // Free loops take ready tasks from the top of the ready list; ready outside tasks start at once.
  function schedule() {
    const busy = new Set();
    T.forEach(t => {
      const r = S.rt[t.id];
      if (r.status === 'active' && LOOPS.includes(r.lease)) busy.add(r.lease);
    });
    for (const id of RANK) {
      const t = byId[id], r = S.rt[id];
      if (r.status !== 'ready') continue;
      if (t.kind === 'outside') {
        startTask(r, t, t.who);
        log(`${id} started at ${t.who}.`);
        continue;
      }
      if (t.kind === 'person') continue;
      const loop = LOOPS.find(l => !busy.has(l));
      if (!loop) continue;
      busy.add(loop);
      startTask(r, t, loop);
      log(`${loop} took ${id} on a lease.`);
    }
  }

  function unlock(id) {
    const t = byId[id], r = S.rt[id];
    if (t.kind === 'person') {
      r.status = 'person';
      log(`${id} is waiting for a person.`);
    } else {
      r.status = 'ready';
      S.anim[id] = 'open';
      log(`${id} is ready: everything it needs is on the pages.`);
    }
    S.dirty.add(id);
  }

  function complete(r, msg) {
    const id = r.id;
    r.status = 'done';
    r.progress = null;
    r.lease = null;
    r.failed = false;
    S.anim[id] = 'pass';
    S.dirty.add(id);
    log(msg);
    const to = [...new Set([...feeds[id], ...usedBy[id]])];
    if (to.length) {
      S.transients.push({ from: id, to, until: performance.now() + 1400 });
      S.edgesDirty = true;
    }
    feeds[id].forEach(f => {
      const fr = S.rt[f];
      if (fr.status === 'blocked' && byId[f].needs.every(n => S.rt[n].status === 'done')) unlock(f);
    });
    usedBy[id].forEach(u => {
      const ur = S.rt[u];
      if (ur.status !== 'active') return;
      ur.progress = (ur.progress || 0) * SIM.staleKeep;
      S.anim[u] = 'gold';
      S.dirty.add(u);
      log(`${id} landed. ${u} reruns on the real numbers.`);
    });
  }

  function resolve(r) {
    const t = byId[r.id];
    const fail = r.tries < SIM.maxTries && R() < (SIM.fail[t.kind] ?? 0);
    if (fail) {
      const n = r.tries;
      r.tries += 1;
      r.progress = 0;
      r.dur = newDur(t);
      r.failed = true;
      S.anim[r.id] = 'fail';
      S.dirty.add(r.id);
      log(`${r.id} failed its test on try ${n}. The case that broke it goes to the journal and becomes a test.`);
      return;
    }
    const oracles = (t.oracle || []).join(', ') || 'no oracle';
    complete(r, `${r.id} passed its test (${oracles}).`);
  }

  function checkFinished() {
    if (S.finished) return;
    if (T.every(t => S.rt[t.id].status === 'done')) {
      S.finished = true;
      S.running = false;
      log(spec.meta.finished || 'Every task is done.');
    }
  }

  function tick() {
    if (!S) return;
    const now = performance.now();
    const dt = Math.min(1, Math.max(0, (now - S.last) / 1000));
    S.last = now;
    const n = S.transients.length;
    S.transients = S.transients.filter(x => x.until > now);
    if (S.transients.length !== n) S.edgesDirty = true;
    if (!PF.live && S.running && !S.finished) {
      S.time += dt * S.speed;
      T.forEach(t => {
        const r = S.rt[t.id];
        if (r.status !== 'active') return;
        r.progress += dt * S.speed / r.dur;
        if (r.progress >= 1) resolve(r);
      });
      schedule();
      checkFinished();
    }
    flush();
  }

  function play() {
    if (PF.live) { PF.live.play(); return; }
    if (S.finished) return;
    S.running = true;
    S.last = performance.now();
    flush();
  }
  function pause() { if (PF.live) { PF.live.pause(); return; } S.running = false; flush(); }
  function setSpeed(n) { if (SIM.speeds.includes(n)) { S.speed = n; flush(); } }

  function reset(mode) {
    if (PF.live) return;
    S = freshRun(mode);
    if (mode === 'order') {
      log('Replayed from the order: every task waits for its needs, and tasks with none are ready.');
    } else {
      const c = counts();
      log(`Back to the snapshot: ${c.done} done, ${c.active} active, ${c.ready} ready, ${c.blocked} blocked.`);
    }
    schedule();
    checkFinished();
    if (ROOT) paintAll();
  }

  // Person tasks that carry a sign label wait for a click; the first one waiting is the one the top button signs.
  const SIGN_MSG = {
    'sign-tapeout': 'sign-tapeout was signed by a person. The predictions and GDSII files it covers are locked.',
    'sign-access': 'sign-access was signed by a person. The process kits and tool licences arrive.'
  };
  const waitingSign = () => T.find(t => t.sign && S.rt[t.id].status === 'person') || null;
  function sign(id) {
    if (PF.live) {
      const lt = id ? byId[id] : waitingSign();
      if (lt && lt.sign && S.rt[lt.id] && S.rt[lt.id].status === 'person') PF.live.sign(lt.id);
      return;
    }
    const t = id ? byId[id] : waitingSign();
    if (!t || !t.sign) return;
    const r = S.rt[t.id];
    if (!r || r.status !== 'person') return;
    complete(r, SIGN_MSG[t.id] || `${t.id} was signed by a person.`);
    schedule();
    checkFinished();
    flush();
  }

  /* ---------- DOM state ---------- */
  let ROOT = null, SCROLL = null, CANVAS = null, SVG = null, SIDE = null;
  let LIVE = null, COUNTS = null, PLAY = null, SIGN = null, PULSE = null, TICK = null, FCOUNT = null;
  const PILL = {};
  const FILT = { q: '', stage: '', phase: '', status: '', kind: '' };
  const COLLAPSED = new Set();
  let visible = false, hoverId = null, focusId = null, kbId = null;
  let EDGES = [], RAF = 0, SIDE_HTML = '';

  const activeId = () => hoverId || focusId || kbId || null;

  function connected(id) {
    const t = byId[id];
    return new Set([...t.needs, ...t.uses, ...feeds[id], ...usedBy[id]]);
  }

  function applyDim() {
    if (!ROOT) return;
    const a = activeId();
    const conn = a ? connected(a) : null;
    for (const t of T) {
      const el = PILL[t.id];
      if (!el) continue;
      el.classList.toggle('g-sel', t.id === focusId);
      if (!a) {
        el.classList.remove('g-dim', 'g-link', 'g-hot');
        continue;
      }
      el.classList.toggle('g-hot', t.id === a);
      el.classList.toggle('g-link', conn.has(t.id));
      el.classList.toggle('g-dim', t.id !== a && !conn.has(t.id));
    }
  }

  /* ---------- pills ---------- */
  function paintPill(id) {
    const el = PILL[id];
    if (!el) return;
    const t = byId[id], r = S.rt[id];
    const anim = S.anim[id];
    delete S.anim[id];
    const locked = r.status === 'blocked' || anim === 'open';
    el.dataset.status = r.status;
    el.dataset.kind = t.kind;
    el.title = `${t.name} · ${STATUS_LABEL[r.status]}`;
    el.setAttribute('aria-label', `${id}, ${t.name}, ${STATUS_LABEL[r.status]}`);
    let h = '<span class="g-fill" aria-hidden="true"></span>';
    if (locked) h += LOCK_SVG.replace('class="g-lock"', `class="g-lock${anim === 'open' ? ' g-open' : ''}"`);
    h += `<span class="g-id">${esc(id)}</span>`;
    if (r.status === 'active' && LOOPS.includes(r.lease)) h += '<span class="g-live-dot" aria-hidden="true"></span>';
    if (t.rung) {
      const rg = rungById[t.rung];
      h += `<span class="rung" title="${esc(rg.name + ': ' + rg.text)}" aria-hidden="true">${esc(rg.badge)}</span>`;
    }
    if (r.tries > 1) h += `<span class="g-tries${r.failed ? ' bad' : ''}">×${r.tries}</span>`;
    el.innerHTML = h;
    if (r.status !== 'active') el.style.removeProperty('--p');
    if (anim === 'open') setTimeout(() => paintPill(id), 560);
    const cls = anim === 'pass' ? 'g-glow' : anim === 'fail' ? 'g-fail' : anim === 'gold' ? 'g-gold' : '';
    if (cls) {
      el.classList.add(cls);
      setTimeout(() => el.classList.remove(cls), 800);
    }
  }

  function matchesFilter(t) {
    const f = FILT, r = S.rt[t.id];
    if (f.stage && t.stage !== f.stage) return false;
    if (f.phase && phaseOf(t) !== f.phase) return false;
    if (f.status && r.status !== f.status) return false;
    if (f.kind && t.kind !== f.kind) return false;
    if (f.q) {
      const hay = [t.id, t.name, laneOf(t).name, ...(t.req || [])];
      if (!hay.some(s => String(s).toLowerCase().includes(f.q))) return false;
    }
    return true;
  }

  function applyFilters() {
    if (!ROOT) return;
    const f = FILT;
    const on = !!(f.q || f.stage || f.phase || f.status || f.kind);
    let n = 0;
    for (const t of T) {
      const ok = !on || matchesFilter(t);
      if (ok) n++;
      PILL[t.id].classList.toggle('g-nomatch', !ok);
    }
    FCOUNT.textContent = on ? `${n} of ${T.length} tasks` : `all ${T.length} tasks`;
  }

  /* ---------- arrows and dots ---------- */
  function svgEl(tag, attrs, cls) {
    const el = document.createElementNS(NS, tag);
    Object.keys(attrs || {}).forEach(k => el.setAttribute(k, attrs[k]));
    if (cls) el.setAttribute('class', cls);
    return el;
  }

  function boxOf(id, cr, cache) {
    if (id in cache) return cache[id];
    const el = PILL[id];
    if (!el || !el.getClientRects().length) return (cache[id] = null);
    const r = el.getBoundingClientRect();
    return (cache[id] = { l: r.left - cr.left, r: r.right - cr.left, cy: (r.top + r.bottom) / 2 - cr.top });
  }

  // Forward edges leave the source's right side and enter the target's left side. Backward edges (soft links)
  // leave the source's left side, enter the target's right side, and bow downward so they stay readable.
  function curve(A, B) {
    if (B.l >= A.r) {
      const x1 = A.r, y1 = A.cy, x2 = B.l, y2 = B.cy;
      const c = Math.max(40, (x2 - x1) / 2);
      return { d: `M${x1} ${y1} C${x1 + c} ${y1} ${x2 - c} ${y2} ${x2} ${y2}`, ex: x2, ey: y2, cx: x2 - c, cy: y2 };
    }
    const x1 = A.l, y1 = A.cy, x2 = B.r, y2 = B.cy;
    const c = Math.max(40, Math.abs(x2 - x1) / 2);
    return { d: `M${x1} ${y1} C${x1 - c} ${y1 + 46} ${x2 + c} ${y2 + 46} ${x2} ${y2}`, ex: x2, ey: y2, cx: x2 + c, cy: y2 + 46 };
  }

  function arrowPts(c) {
    let dx = c.ex - c.cx, dy = c.ey - c.cy;
    const len = Math.hypot(dx, dy) || 1;
    const ux = dx / len, uy = dy / len;
    const bx = c.ex - 9 * ux, by = c.ey - 9 * uy;
    const px = -uy * 4.5, py = ux * 4.5;
    return `${c.ex},${c.ey} ${bx + px},${by + py} ${bx - px},${by - py}`;
  }

  function edgeList() {
    const list = [];
    const a = activeId();
    if (a) {
      const t = byId[a];
      t.needs.forEach(n => list.push({ from: n, to: a, kind: 'need', soft: false }));
      feeds[a].forEach(f => list.push({ from: a, to: f, kind: 'feed', soft: false }));
      t.uses.forEach(u => list.push({ from: u, to: a, kind: 'need', soft: true }));
      usedBy[a].forEach(w => list.push({ from: a, to: w, kind: 'feed', soft: true }));
    }
    S.transients.forEach(tr => tr.to.forEach(to => {
      list.push({ from: tr.from, to, kind: 'feed', soft: !feeds[tr.from].includes(to) });
    }));
    return list;
  }

  function geometry(now) {
    if (!ROOT || !EDGES.length) return;
    const cr = CANVAS.getBoundingClientRect();
    const cache = {};
    const phase = (now / 1300) % 1;
    for (const e of EDGES) {
      const A = boxOf(e.from, cr, cache), B = boxOf(e.to, cr, cache);
      if (!A || !B) {
        e.path.setAttribute('d', '');
        e.arrow.setAttribute('points', '');
        e.dots.forEach(d => d.setAttribute('visibility', 'hidden'));
        continue;
      }
      const c = curve(A, B);
      e.path.setAttribute('d', c.d);
      e.arrow.setAttribute('points', arrowPts(c));
      if (e.dots.length) {
        const L = e.path.getTotalLength();
        e.dots.forEach((d, i) => {
          const p = e.path.getPointAtLength(L * ((phase + i * 0.5) % 1));
          d.setAttribute('cx', p.x);
          d.setAttribute('cy', p.y);
          d.removeAttribute('visibility');
        });
      }
    }
  }

  function ensureLoop() {
    if (REDUCED || RAF || !visible || !EDGES.length) return;
    RAF = requestAnimationFrame(frame);
  }
  function frame(now) {
    RAF = 0;
    if (!visible || !EDGES.length) return;
    geometry(now);
    ensureLoop();
  }
  function cancelRaf() { if (RAF) cancelAnimationFrame(RAF); RAF = 0; }
  function redraw() {
    if (!ROOT) return;
    geometry(performance.now());
    ensureLoop();
  }

  function drawEdges() {
    if (!ROOT) return;
    SVG.textContent = '';
    EDGES = [];
    if (!visible) { cancelRaf(); return; }
    SVG.setAttribute('width', CANVAS.offsetWidth);
    SVG.setAttribute('height', CANVAS.offsetHeight);
    const cr = CANVAS.getBoundingClientRect();
    const cache = {};
    for (const e of edgeList()) {
      if (!boxOf(e.from, cr, cache) || !boxOf(e.to, cr, cache)) continue;
      const cls = (e.kind === 'need' ? 'g-e-need' : 'g-e-feed') + (e.soft ? ' g-soft' : '');
      const path = svgEl('path', {}, cls);
      const arrow = svgEl('polygon', {}, e.kind === 'need' ? 'g-ah-need' : 'g-ah-feed');
      const dots = REDUCED ? [] : [0, 1].map(() => svgEl('circle', { r: 3 }, 'g-dot ' + (e.kind === 'need' ? 'g-dot-need' : 'g-dot-feed')));
      SVG.append(path, arrow, ...dots);
      EDGES.push({ from: e.from, to: e.to, path, arrow, dots });
    }
    geometry(performance.now());
    if (EDGES.length) ensureLoop(); else cancelRaf();
  }

  function refresh() {
    applyDim();
    drawEdges();
  }

  function setHover(id) {
    hoverId = id || null;
    refresh();
  }

  function focusTask(id) {
    if (!byId[id]) return;
    focusId = id;
    refresh();
    renderSide();
  }

  function unfocus() {
    if (!focusId) return;
    focusId = null;
    refresh();
    renderSide();
  }

  function toggleGroup(stage, force) {
    const collapsed = force === undefined ? !COLLAPSED.has(stage) : force;
    if (collapsed) COLLAPSED.add(stage); else COLLAPSED.delete(stage);
    CANVAS.querySelectorAll(`.g-lane[data-stage="${stage}"]`).forEach(l => { l.hidden = collapsed; });
    const b = CANVAS.querySelector(`.g-group-btn[data-stage="${stage}"]`);
    if (b) {
      b.setAttribute('aria-expanded', String(!collapsed));
      b.querySelector('.g-caret').textContent = collapsed ? '▸' : '▾';
    }
    refresh();
  }

  function goTo(id) {
    const p = PILL[id];
    if (!p) return;
    const lane = p.closest('.g-lane');
    if (lane && lane.hidden) toggleGroup(lane.dataset.stage, false);
    focusTask(id);
    try { p.focus({ preventScroll: true }); } catch (e) { /* older browsers */ }
    p.scrollIntoView({ block: 'nearest', inline: 'nearest', behavior: REDUCED ? 'auto' : 'smooth' });
  }

  /* ---------- side panel ---------- */
  const chipTask = id => {
    const t = byId[id], r = S.rt[id];
    const lock = r.status !== 'done' ? LOCK_SVG : '';
    return `<button type="button" class="chip g-chip g-st-${r.status}" data-goto="${esc(id)}" title="${esc(t.name)} · ${esc(STATUS_LABEL[r.status])}">${lock}${esc(id)}</button>`;
  };
  const sec = (label, body) => `<section class="g-sec"><h3 class="g-label">${label}</h3>${body}</section>`;
  const chips = arr => `<div class="g-chips">${arr.join('')}</div>`;

  function recordHTML(t) {
    const r = S.rt[t.id];
    const st = STATUS_LABEL[r.status];
    const stg = stageById[t.stage];
    const lane = laneOf(t);
    const kind = kindById[t.kind] || { name: t.kind };
    const rung = t.rung ? rungById[t.rung] : null;
    const oracles = (t.oracle || []).map(o => `<span class="chip" title="${esc(oracleById[o] ? oracleById[o].text : '')}">${esc(o)}</span>`);
    const needs = t.needs.map(chipTask);
    const fd = feeds[t.id].map(chipTask);
    const uses = t.uses.map(chipTask);
    const ub = usedBy[t.id].map(chipTask);
    const pages = arr => chips(arr.map(p => `<span class="chip g-page" title="${esc(pageById[p] ? pageById[p].holds : '')}">${esc(pageById[p] ? pageById[p].name : p)}</span>`));
    const plain = arr => chips(arr.map(x => `<span class="chip mono">${esc(x)}</span>`));
    let h = '';
    h += `<div class="g-rec-top"><span class="g-rec-id mono">${esc(t.id)}</span><button class="btn" type="button" data-unfocus>Leave focus</button></div>`;
    h += `<h2 class="v-h3 g-rec-name">${esc(t.name)}</h2>`;
    h += `<div class="g-chips"><span class="chip g-st g-st-${r.status}">${esc(st)}</span><span class="chip">${esc(kind.name)}</span>`;
    if (rung) h += `<span class="chip"><span class="rung" aria-hidden="true">${esc(rung.badge)}</span>${esc(rung.name)}</span>`;
    h += `<span class="chip">step ${stepMemo[t.id]}</span>`;
    if (critical(t.id)) h += '<span class="chip g-crit">on the critical path</span>';
    h += '</div>';
    h += `<p class="g-where">Stage ${stg.n} ${esc(stg.name)} · lane ${esc(lane.name)} · ${esc(flowRange(t))}</p>`;
    h += sec('Makes', `<p>${esc(t.makes || '—')}</p>`);
    h += sec('Its test, inside the loop', `<p>${esc(t.test || '—')}</p>${oracles.length ? chips(oracles) : ''}`);
    h += sec('Needs', needs.length ? chips(needs) : '<p>none, it can start whenever</p>');
    h += sec('Feeds', fd.length ? chips(fd) : '<p>nothing waits on it</p>');
    h += sec('Starts on a guess with', (uses.length ? chips(uses) : '<p>nothing, it needs only its hard needs</p>') + (t.guess ? `<p class="g-note">${esc(t.guess)}</p>` : ''));
    h += sec('Used on a guess by', ub.length ? chips(ub) : '<p>nothing</p>');
    h += sec('Reads', t.reads && t.reads.length ? pages(t.reads) : '<p>nothing</p>');
    h += sec('Writes', t.writes && t.writes.length ? pages(t.writes) : '<p>nothing</p>');
    h += sec('Tools', t.tools && t.tools.length ? plain(t.tools) : '<p>none</p>');
    h += sec('Requests', t.req && t.req.length ? plain(t.req) : '<p>none</p>');
    h += sec('Was', `<p>${esc(t.was || '—')}</p>`);
    if (t.council) h += sec('Council', `<p>${esc(t.council)}</p>`);
    if (t.redo) h += sec('Reruns when', `<p>${esc(t.redo)}</p>`);
    if (t.who && (t.kind === 'outside' || t.kind === 'person')) h += sec('Done by', `<p>${esc(t.who)}</p>`);
    if (PF.live) h += `<div class="g-rec-act"><button class="btn" type="button" data-open="${esc(t.id)}">Open details</button></div>`;
    if (r.status === 'active') {
      h += sec('Lease', `<div class="g-lease">${LOCK_SVG}<span class="mono">${esc(r.lease)}</span><span class="mono g-lv" data-live="${esc(t.id)}"></span><span class="g-thin"><i data-live-bar="${esc(t.id)}"></i></span></div>`);
    }
    if (t.sign && r.status === 'person') {
      h += `<div class="g-rec-act"><button class="btn person" type="button" data-sign="${esc(t.id)}">${esc(t.sign)}</button></div>`;
    }
    return `<div class="g-rec">${h}</div>`;
  }

  function overviewHTML() {
    const ready = RANK.filter(id => S.rt[id].status === 'ready');
    const leases = T.filter(t => S.rt[t.id].status === 'active');
    const journal = S.log.slice(-6).reverse();
    const readyHTML = ready.length
      ? `<ol class="g-rl">${ready.map(id => {
          const t = byId[id];
          return `<li><button type="button" class="g-rl-item" data-goto="${esc(id)}"><span class="chip">${esc(id)}</span><span class="g-rl-name">${esc(t.name)}</span>${critical(id) ? '<span class="g-crit mono">on the critical path</span>' : ''}</button></li>`;
        }).join('')}</ol>`
      : '<p class="fine">Nothing is ready. Every loop is busy, or the run waits on a person.</p>';
    const leaseHTML = leases.length
      ? `<ul class="g-leases">${leases.map(t => `<li class="g-lrow"><span class="g-lease-id">${LOCK_SVG}<span class="mono">${esc(S.rt[t.id].lease)}</span></span><span class="mono g-lrow-task">${esc(t.id)}</span><span class="mono g-lv" data-live="${esc(t.id)}"></span><span class="g-thin"><i data-live-bar="${esc(t.id)}"></i></span></li>`).join('')}</ul>`
      : '<p class="fine">No lease is held.</p>';
    const journalHTML = journal.length
      ? `<ol class="g-journal">${journal.map(l => `<li>${esc(l)}</li>`).join('')}</ol>`
      : '<p class="fine">Nothing has happened yet.</p>';
    return `<p class="g-help">Hover a task to see its links; click it (or press Enter) to focus it and read its record. Esc leaves focus.</p>`
      + sec('Ready list · factory ready', readyHTML)
      + sec('Live leases', leaseHTML)
      + sec('Journal', journalHTML);
  }

  function renderSide() {
    if (!SIDE || !S) return;
    const html = focusId ? recordHTML(byId[focusId]) : overviewHTML();
    if (html !== SIDE_HTML) {
      SIDE_HTML = html;
      SIDE.innerHTML = html;
    }
    updateLive();
  }

  // Progress text and bars change every tick; they are written in place so the side panel markup stays still.
  function updateLive() {
    for (const t of T) {
      const r = S.rt[t.id];
      if (r.status === 'active' && PILL[t.id]) PILL[t.id].style.setProperty('--p', Math.round((r.progress || 0) * 100) + '%');
    }
    if (!SIDE) return;
    SIDE.querySelectorAll('[data-live]').forEach(el => {
      const r = S.rt[el.dataset.live];
      if (r) el.textContent = `try ${r.tries} · ${Math.round((r.progress || 0) * 100)}%`;
    });
    SIDE.querySelectorAll('[data-live-bar]').forEach(el => {
      const r = S.rt[el.dataset.liveBar];
      if (r) el.style.width = Math.round((r.progress || 0) * 100) + '%';
    });
  }

  /* ---------- status bar ---------- */
  function updateBar() {
    if (!LIVE) return;
    const c = counts();
    const leases = T.filter(t => S.rt[t.id].status === 'active' && LOOPS.includes(S.rt[t.id].lease)).length;
    const label = S.finished ? 'Finished' : (S.running ? 'Live' : 'Paused');
    LIVE.textContent = `${label} · ${T.length} tasks · ${LINKS} links · ${leases} live leases`;
    LIVE.dataset.state = label.toLowerCase();
    const items = [['ready', 'ready'], ['blocked', 'blocked'], ['person', 'need a person'], ['active', 'active'], ['done', 'done']];
    COUNTS.innerHTML = items.map(([k, l]) => `<span class="g-cnt"><b class="g-n g-n-${k} num">${c[k]}</b> ${l}</span>`).join('<span class="g-sep" aria-hidden="true">·</span>');
    PLAY.textContent = S.running ? 'Pause' : 'Play';
    PLAY.setAttribute('aria-pressed', String(S.running));
    PLAY.disabled = S.finished;
    ROOT.querySelectorAll('[data-speed]').forEach(b => b.setAttribute('aria-pressed', String(+b.dataset.speed === S.speed)));
    const ws = waitingSign();
    SIGN.hidden = !ws;
    if (ws) { SIGN.textContent = ws.sign; SIGN.dataset.sign = ws.id; }
    PULSE.classList.toggle('is-on', S.running && !S.finished);
  }

  function updateTicker() {
    if (!TICK) return;
    TICK.textContent = `${PF.live ? 'this order' : 'example order 1'} · ${S.log[S.log.length - 1] || ''}`;
  }

  function flush() {
    if (!ROOT || !S) return;
    if (!visible) { S.dirty.clear(); S.edgesDirty = true; return; }
    for (const id of S.dirty) paintPill(id);
    S.dirty.clear();
    applyFilters();
    updateBar();
    updateTicker();
    renderSide();
    if (S.edgesDirty) { S.edgesDirty = false; drawEdges(); } else redraw();
  }

  function paintAll() {
    if (!ROOT || !S) return;
    S.anim = {};
    S.dirty.clear();
    T.forEach(t => paintPill(t.id));
    applyFilters();
    updateBar();
    updateTicker();
    applyDim();
    SIDE_HTML = '';
    renderSide();
    drawEdges();
  }

  /* ---------- markup ---------- */
  function buildHTML() {
    const v = spec.meta.views.graph;
    const lede = v.lede.replace('{tasks}', T.length).replace('{stages}', spec.stages.length)
      .replace('{steps}', STEPS).replace('{widest}', WIDEST);
    const stageOpts = spec.stages.map(s => `<option value="${esc(s.id)}">${esc(s.n + ' · ' + s.name)}</option>`).join('');
    const phaseOpts = spec.phases.map(p => `<option value="${esc(p.id)}">${esc(p.name)}</option>`).join('');
    const statusOpts = FILTER_STATUS.map(s => `<option value="${s}">${esc(STATUS_LABEL[s])}</option>`).join('');
    const kindOpts = spec.kinds.map(k => `<option value="${esc(k.id)}">${esc(k.name)}</option>`).join('');
    const speeds = SIM.speeds.map(n => `<button class="btn g-speed" type="button" data-speed="${n}" aria-pressed="${n === 1}">${n}×</button>`).join('');
    const live = !!PF.live;

    let grid = '';
    grid += '<div class="g-corner">Workstream</div>';
    for (let s = 1; s <= STEPS; s++) {
      const info = s === 1 ? `no needs · ${perStep[s]}` : `after step ${s - 1} · ${perStep[s]}`;
      grid += `<div class="g-colh"><span class="g-cstep">step ${s}</span><span class="g-cinfo">${esc(info)}</span></div>`;
    }
    for (const st of spec.stages) {
      const tasks = T.filter(t => t.stage === st.id);
      const was = st.was.map(id => (oldById[id] ? oldById[id].name : id)).join(', ');
      const span = st.flow[0] === st.flow[1] ? `flow ${st.flow[0]}` : `flow ${st.flow[0]}–${st.flow[1]}`;
      grid += `<div class="g-group"><button class="g-group-btn" type="button" aria-expanded="true" data-stage="${esc(st.id)}">`
        + `<span class="g-caret" aria-hidden="true">▾</span>`
        + `<span class="g-gname"><span class="g-gnum">${st.n}</span> ${esc(st.name)}</span>`
        + `<span class="g-gmeta">${tasks.length} tasks · ${st.lanes.length} lanes · was ${esc(was)} · ${span}</span>`
        + '</button></div>';
      for (const ln of st.lanes) {
        const lt = tasks.filter(t => t.lane === ln.id);
        grid += `<div class="g-lane" data-stage="${esc(st.id)}" data-lane="${esc(ln.id)}">`
          + `<div class="g-lbl"><span class="g-lname">${esc(ln.name)}</span><span class="g-lcount num">${lt.length}</span></div>`;
        for (let s = 1; s <= STEPS; s++) {
          const pills = lt.filter(t => stepMemo[t.id] === s)
            .map(t => `<button class="g-pill" type="button" data-id="${esc(t.id)}" data-kind="${esc(t.kind)}"></button>`).join('');
          grid += `<div class="g-cell" data-step="${s}">${pills}</div>`;
        }
        grid += '</div>';
      }
    }

    const rungs = spec.rungs.map(r => `<span class="rung" title="${esc(r.name + ': ' + r.text)}">${esc(r.badge)}</span>`).join(' ');
    const ekey = cls => `<svg class="g-ekey" viewBox="0 0 34 10" width="34" height="10" aria-hidden="true"><line class="${cls}" x1="1" y1="5" x2="33" y2="5"/></svg>`;

    return `
    <div class="v-head">
      <p class="eyebrow">${esc(live ? 'Work graph · this order, live' : v.eyebrow)}</p>
      <h1 class="v-title">${esc(v.title)}</h1>
      <p class="lede">${esc(lede)}</p>
    </div>
    <div class="g-bar">
      <span class="g-live" id="g-live" role="status"></span>
      <div class="g-counts" id="g-counts"></div>
      <div class="g-ctrl">
        <button class="btn" type="button" id="g-play"></button>
        <div class="g-speeds" role="group" aria-label="Simulation speed"${live ? ' hidden' : ''}>${speeds}</div>
        <button class="btn" type="button" id="g-replay"${live ? ' hidden' : ''}>Replay from the order</button>
        <button class="btn" type="button" id="g-snap"${live ? ' hidden' : ''}>Back to the snapshot</button>
        <button class="btn person" type="button" id="g-sign" hidden>Sign the tapeout</button>
      </div>
    </div>
    <div class="g-ticker"><span class="g-pulse" id="g-pulse" aria-hidden="true"></span><span class="g-tick" id="g-tick"></span></div>
    <div class="g-filters">
      <label class="field g-search"><span>Search</span><input type="search" id="g-q" placeholder="id, name or request, e.g. Q-22" autocomplete="off"></label>
      <label class="field"><span>Stage</span><select id="g-f-stage"><option value="">any</option>${stageOpts}</select></label>
      <label class="field"><span>Phase</span><select id="g-f-phase"><option value="">any</option>${phaseOpts}</select></label>
      <label class="field"><span>Status</span><select id="g-f-status"><option value="">any</option>${statusOpts}</select></label>
      <label class="field"><span>Kind</span><select id="g-f-kind"><option value="">any</option>${kindOpts}</select></label>
      <button class="btn" type="button" id="g-clear">clear</button>
      <span class="g-fcount num" id="g-fcount"></span>
    </div>
    <div class="g-legend" aria-label="Legend">
      <span class="g-key"><i class="g-sw" data-status="ready" aria-hidden="true"></i>ready</span>
      <span class="g-key"><i class="g-sw" data-status="blocked" aria-hidden="true"></i>blocked</span>
      <span class="g-key"><i class="g-sw" data-status="active" aria-hidden="true"></i>active</span>
      <span class="g-key"><i class="g-sw" data-status="done" aria-hidden="true"></i>done</span>
      <span class="g-key"><i class="g-sw" data-status="person" aria-hidden="true"></i>needs a person</span>
      <span class="g-key">${LOCK_SVG}needs a previous task</span>
      <span class="g-key"><span class="g-tries-sample">×2</span> tries</span>
      <span class="g-key"><span class="g-rungs">${rungs}</span> rung its test reaches</span>
      <span class="g-key"><i class="g-sw" data-kind="lab" aria-hidden="true"></i>lab</span>
      <span class="g-key"><i class="g-sw" data-kind="outside" aria-hidden="true"></i>outside</span>
      <span class="g-key"><i class="g-sw" data-kind="person" aria-hidden="true"></i>person</span>
      <span class="g-key">${ekey('g-e-need')}needs</span>
      <span class="g-key">${ekey('g-e-feed')}feeds</span>
      <span class="g-key">${ekey('g-e-need g-soft')}starts on a guess</span>
    </div>
    <p class="fine g-note">${esc(spec.meta.graphNote)}</p>
    <div class="g-main">
      <div class="g-graph">
        <div class="g-scroll" id="g-scroll" tabindex="0" role="region" aria-label="Work graph">
          <div class="g-canvas" id="g-canvas" style="--steps:${STEPS}">
            <svg class="g-edges" id="g-edges" aria-hidden="true"></svg>
            ${grid}
          </div>
        </div>
      </div>
      <aside class="g-side" id="g-side" aria-label="Task record and run"></aside>
    </div>`;
  }

  function bind(q) {
    q('#g-play').addEventListener('click', () => (S.running ? pause() : play()));
    q('#g-replay').addEventListener('click', () => reset('order'));
    q('#g-snap').addEventListener('click', () => reset('snapshot'));
    q('#g-sign').addEventListener('click', e => sign(e.currentTarget.dataset.sign));
    q('.g-speeds').addEventListener('click', e => {
      const b = e.target.closest('[data-speed]');
      if (b) setSpeed(+b.dataset.speed);
    });

    const search = q('#g-q');
    search.addEventListener('input', () => { FILT.q = search.value.trim().toLowerCase(); applyFilters(); });
    const selects = [['#g-f-stage', 'stage'], ['#g-f-phase', 'phase'], ['#g-f-status', 'status'], ['#g-f-kind', 'kind']];
    selects.forEach(([sel, key]) => q(sel).addEventListener('change', e => { FILT[key] = e.target.value; applyFilters(); }));
    q('#g-clear').addEventListener('click', () => {
      FILT.q = ''; FILT.stage = ''; FILT.phase = ''; FILT.status = ''; FILT.kind = '';
      search.value = '';
      selects.forEach(([sel]) => { q(sel).value = ''; });
      applyFilters();
    });

    CANVAS.addEventListener('pointerover', e => {
      const p = e.target.closest('.g-pill');
      if (p && p.dataset.id !== hoverId) setHover(p.dataset.id);
    });
    CANVAS.addEventListener('pointerout', e => {
      const p = e.target.closest('.g-pill');
      if (!p) return;
      if (e.relatedTarget && p.contains(e.relatedTarget)) return;
      if (hoverId === p.dataset.id) setHover(null);
    });
    CANVAS.addEventListener('click', e => {
      const g = e.target.closest('.g-group-btn');
      if (g) { toggleGroup(g.dataset.stage); return; }
      const p = e.target.closest('.g-pill');
      if (p) { focusTask(p.dataset.id); return; }
      unfocus();
    });
    CANVAS.addEventListener('focusin', e => {
      const p = e.target.closest && e.target.closest('.g-pill');
      if (!p) return;
      let vis = false;
      try { vis = p.matches(':focus-visible'); } catch (x) { vis = false; }
      if (vis) { kbId = p.dataset.id; refresh(); }
    });
    CANVAS.addEventListener('focusout', e => {
      const p = e.target.closest && e.target.closest('.g-pill');
      if (p && p.dataset.id === kbId) { kbId = null; refresh(); }
    });
    // Esc is listened for on the document so it works from anywhere on the page, but only acts while this view is shown.
    document.addEventListener('keydown', e => {
      if (e.key !== 'Escape' || !visible) return;
      if (!focusId && !kbId && !hoverId) return;
      unfocus();
      if (kbId) { kbId = null; refresh(); }
      if (hoverId) setHover(null);
    });
    SIDE.addEventListener('click', e => {
      if (e.target.closest('[data-unfocus]')) { unfocus(); return; }
      const sb = e.target.closest('[data-sign]');
      if (sb) { sign(sb.dataset.sign); return; }
      const ob = e.target.closest('[data-open]');
      if (ob && PF.live) { PF.live.open(ob.dataset.open); return; }
      const g = e.target.closest('[data-goto]');
      if (g) goTo(g.dataset.goto);
    });
    SCROLL.addEventListener('scroll', redraw, { passive: true });
    window.addEventListener('resize', redraw);
  }

  function init(root) {
    ROOT = root;
    root.innerHTML = buildHTML();
    const q = s => root.querySelector(s);
    SCROLL = q('#g-scroll');
    CANVAS = q('#g-canvas');
    SVG = q('#g-edges');
    SIDE = q('#g-side');
    LIVE = q('#g-live');
    COUNTS = q('#g-counts');
    PLAY = q('#g-play');
    SIGN = q('#g-sign');
    PULSE = q('#g-pulse');
    TICK = q('#g-tick');
    FCOUNT = q('#g-fcount');
    CANVAS.querySelectorAll('.g-pill').forEach(el => { PILL[el.dataset.id] = el; });
    bind(q);
    paintAll();
  }

  function setStageFilter(stage) {
    FILT.stage = stage;
    if (ROOT) {
      const sel = ROOT.querySelector('#g-f-stage');
      if (sel) sel.value = stage;
      applyFilters();
    }
  }

  function scrollToStage(stage) {
    if (COLLAPSED.has(stage)) toggleGroup(stage, false);
    const btn = CANVAS.querySelector(`.g-group-btn[data-stage="${stage}"]`);
    if (!btn) return;
    const head = CANVAS.querySelector('.g-colh');
    const top = btn.parentElement.offsetTop - (head ? head.offsetHeight : 0);
    SCROLL.scrollTo({ top: Math.max(0, top), behavior: REDUCED ? 'auto' : 'smooth' });
  }

  /* ---------- start ---------- */
  S = freshRun('snapshot');
  if (!PF.live) {
    const c = counts();
    log(`Order 1 opens on the example snapshot: ${c.done} done, ${c.active} active, ${c.ready} ready, ${c.blocked} blocked.`);
    schedule();
    checkFinished();
  }
  // The clock runs whether or not this view is shown; only drawing waits for show().
  setInterval(tick, 100);

  PF.views.graph = {
    init(root) { init(root); },
    show(opts) {
      visible = true;
      if (opts && opts.stage && stageById[opts.stage]) setStageFilter(opts.stage);
      paintAll();
      if (opts && opts.stage && stageById[opts.stage]) scrollToStage(opts.stage);
      ensureLoop();
    },
    hide() {
      visible = false;
      cancelRaf();
    }
  };

  PF.graph = {
    state() {
      const tasks = {};
      T.forEach(t => {
        const r = S.rt[t.id];
        tasks[t.id] = { status: r.status, tries: r.tries, progress: r.progress, lease: r.lease };
      });
      return { counts: counts(), tasks, running: S.running, speed: S.speed, time: S.time, finished: S.finished };
    },
    steps() {
      const out = {};
      T.forEach(t => { out[t.id] = stepMemo[t.id]; });
      return out;
    },
    columnOf(id) {
      const el = PILL[id];
      const cell = el && el.closest('.g-cell');
      return cell ? +cell.dataset.step : null;
    },
    hover(id) { setHover(id); },
    unhover() { setHover(null); },
    focus(id) { focusTask(id); },
    unfocus() { focusId = null; kbId = null; refresh(); renderSide(); },
    edges() { return EDGES.length; },
    dots() { return SVG ? SVG.querySelectorAll('.g-dot').length : 0; },
    sign(id) { sign(id); },
    // Live mode (PF.live set): the dashboard's poll hands over the order's state; nothing here is simulated.
    // state = {tasks: {id: {status, tries, progress, lease, failed}}, events: [{message}], finished, running}
    apply(state) {
      if (!S || !state) return;
      const tasks = state.tasks || {};
      for (const id of Object.keys(tasks)) {
        const r = S.rt[id], src = tasks[id];
        if (!r || !src) continue;
        const before = r.status, beforeTries = r.tries;
        const next = { status: src.status || r.status, tries: src.tries || 1, progress: src.progress == null ? null : src.progress,
          lease: src.lease || null, failed: !!src.failed };
        const changed = next.status !== before || next.tries !== r.tries || next.lease !== r.lease || next.failed !== r.failed;
        Object.assign(r, next);
        let anim = null;
        if (before !== r.status) {
          if (r.status === 'done') anim = 'pass';
          else if (before === 'done') anim = 'gold';
          else if (before === 'blocked' && r.status === 'ready') anim = 'open';
        }
        if (!anim && r.tries > beforeTries) anim = 'fail';
        if (anim) S.anim[id] = anim;
        if (next.status !== before) S.edgesDirty = true;
        if (changed || anim) S.dirty.add(id);
      }
      (state.events || []).forEach(e => { if (e && e.message) log(e.message); });
      S.finished = !!state.finished;
      S.running = !!state.running && !S.finished;
      flush();
    },
    play() { play(); },
    pause() { pause(); },
    setSpeed(n) { setSpeed(n); },
    reset(mode) { reset(mode === 'snapshot' ? 'snapshot' : 'order'); },
    log() { return S.log.slice(); }
  };
})();
