/* Diagrams for the Factory, Task loop and Pages views. Inline SVG drawn from the spec.
   One animation loop runs for the visible view; it stops when the view is hidden or the motion preference is reduce. */
(() => {
  'use strict';

  const NS = 'http://www.w3.org/2000/svg';
  const spec = PF.spec;
  const esc = PF.esc;
  const motion = window.matchMedia ? window.matchMedia('(prefers-reduced-motion: reduce)') : null;
  const reduced = () => !!(motion && motion.matches);

  /* ---------- text measuring (same faces as the CSS below) ---------- */
  const FONT = {
    title: '600 14px "Archivo", sans-serif',
    bold: '600 12px "Archivo", sans-serif',
    body: '400 11px "Archivo", sans-serif',
    mono: '400 11px "IBM Plex Mono", monospace'
  };
  const measureCtx = document.createElement('canvas').getContext('2d');
  const tw = (s, f) => { measureCtx.font = f; return measureCtx.measureText(s).width; };
  function wrap(text, font, maxW, maxLines) {
    const words = String(text == null ? '' : text).split(/\s+/).filter(Boolean);
    const out = [];
    let cur = '';
    for (const w of words) {
      const t = cur ? cur + ' ' + w : w;
      if (!cur || tw(t, font) <= maxW) cur = t;
      else { out.push(cur); cur = w; }
    }
    if (cur) out.push(cur);
    if (maxLines && out.length > maxLines) {
      const keep = out.slice(0, maxLines - 1);
      let last = out.slice(maxLines - 1).join(' ');
      while (last.length > 1 && tw(last + '…', font) > maxW) last = last.slice(0, -1);
      keep.push(last.trimEnd() + '…');
      return keep;
    }
    return out;
  }

  /* ---------- data helpers ---------- */
  const byId = list => Object.fromEntries(list.map(x => [x.id, x]));
  const STAGES = spec.stages;
  const STAGE = byId(STAGES);
  const OLD = byId(spec.old);
  const PAGES = spec.pages;
  const PAGE = byId(PAGES);
  const TASKS = spec.tasks;
  const TASK = byId(TASKS);
  const STEPS = spec.loop.steps;
  const STEP = byId(STEPS);
  const ROLE = byId(spec.loop.roles);
  const BRANCH = byId(spec.loop.branches);
  const ORACLES = spec.oracles;
  const CHECKS = byId(spec.checkpoints);
  const KIND = byId(spec.kinds);
  const flowName = n => (spec.flow[n - 1] || {}).name || '';
  const flowRange = ([a, b]) => (a === b ? 'flow ' + a : 'flow ' + a + '–' + b);
  const stageTasks = id => TASKS.filter(t => t.stage === id);
  const oldNames = ids => ids.map(id => (OLD[id] ? OLD[id].name : id));
  const joinList = xs => (xs.length <= 1 ? xs.join('') : xs.slice(0, -1).join(', ') + ' and ' + xs[xs.length - 1]);
  const STATUSES = ['done', 'active', 'ready', 'blocked', 'person'];
  const LABEL = { done: 'done', active: 'active', ready: 'ready', blocked: 'blocked', person: 'needs a person' };
  const NUMWORD = n => (['Zero', 'One', 'Two', 'Three', 'Four', 'Five', 'Six', 'Seven', 'Eight', 'Nine'][n] || String(n));

  /* Live status per task: the example run when PF.graph exists, the spec otherwise. */
  function live() {
    let s = null;
    try { s = PF.graph && PF.graph.state ? PF.graph.state() : null; } catch (e) { s = null; }
    const out = {};
    for (const t of TASKS) {
      const l = s && s.tasks ? s.tasks[t.id] : null;
      out[t.id] = { status: (l && l.status) || t.state, lease: l ? (l.lease || null) : (t.lease || null) };
    }
    return out;
  }
  function tallyText(ids, st) {
    const c = {};
    STATUSES.forEach(k => { c[k] = 0; });
    ids.forEach(id => { const s = st[id] && st[id].status; if (c[s] !== undefined) c[s]++; });
    const parts = STATUSES.filter(k => c[k] > 0).map(k => c[k] + ' ' + LABEL[k]);
    return parts.join(' · ') || 'no tasks';
  }

  /* ---------- svg helpers ---------- */
  function S(tag, attrs, parent) {
    const e = document.createElementNS(NS, tag);
    if (attrs) for (const k in attrs) if (attrs[k] !== null && attrs[k] !== undefined) e.setAttribute(k, attrs[k]);
    if (parent) parent.appendChild(e);
    return e;
  }
  const T = (p, x, y, s, cls, anchor) => {
    const e = S('text', { x, y, class: 'd-t ' + (cls || 'd-t-body'), 'text-anchor': anchor || null }, p);
    e.textContent = s;
    return e;
  };
  const TL = (p, x, y, lines, lh, cls, anchor) => { lines.forEach((l, i) => T(p, x, y + i * lh, l, cls, anchor)); return y + Math.max(0, lines.length - 1) * lh; };
  const RECT = (p, x, y, w, h, cls) => S('rect', { x, y, width: w, height: h, class: cls }, p);
  const PATH = (p, d, cls, extra) => S('path', Object.assign({ d, class: cls, fill: 'none' }, extra || {}), p);
  const GRP = (p, cls, extra) => S('g', Object.assign({ class: cls || null }, extra || {}), p);
  /* A label with a plate in the background color, so a line passing under it breaks around the words. */
  function plate(p, x, y, s, font, plateCls, cls, anchor) {
    const w = tw(s, font || FONT.mono);
    const x0 = anchor === 'middle' ? x - w / 2 : anchor === 'end' ? x - w : x;
    RECT(p, x0 - 4, y - 11, w + 8, 15, plateCls || 'd-plate-paper');
    return T(p, x, y, s, cls || 'd-t-mono', anchor);
  }
  function markers(defs, pre) {
    const m = {};
    ['ink', 'ink3', 'metal', 'diff', 'poly', 'gold', 'implant'].forEach(c => {
      const id = pre + '-' + c;
      const e = S('marker', { id, viewBox: '0 0 10 10', refX: 9, refY: 5, markerWidth: 9, markerHeight: 9, markerUnits: 'userSpaceOnUse', orient: 'auto' }, defs);
      S('path', { d: 'M0 0 L10 5 L0 10 Z', class: 'd-ah d-ah-' + c }, e);
      m[c] = 'url(#' + id + ')';
    });
    return m;
  }

  /* ---------- figures and animation ---------- */
  const RENDERED = [];
  const ANIM = { figs: [], raf: 0, last: 0, timer: 0, refresh: null };

  function mount(host, o) {
    const fig = document.createElement('figure');
    fig.className = 'd-fig';
    fig.id = o.id;
    fig.dataset.playing = 'false';
    const canPlay = !!o.animated && !reduced();
    fig.innerHTML = '<div class="d-scroll"></div><figcaption class="d-cap"><span class="d-cap-text">' + esc(o.caption) + '</span>'
      + (canPlay ? '<button type="button" class="btn d-play" aria-pressed="false">Pause</button>' : '') + '</figcaption>';
    host.appendChild(fig);
    const svg = S('svg', { viewBox: '0 0 ' + o.width + ' ' + o.height, role: 'img', 'aria-label': o.label, class: 'd-svg' }, fig.querySelector('.d-scroll'));
    const F = { id: o.id, fig, svg, w: o.width, animated: !!o.animated, canPlay, paused: false, running: false, t: 0, upd: [], btn: fig.querySelector('.d-play') };
    if (F.btn) F.btn.addEventListener('click', () => {
      F.paused = !F.paused;
      F.btn.textContent = F.paused ? 'Play' : 'Pause';
      F.btn.setAttribute('aria-pressed', F.paused ? 'true' : 'false');
      if (ANIM.figs.indexOf(F) >= 0) setPlaying(F, !F.paused);
    });
    RENDERED.push(o.id);
    return F;
  }
  function setHeight(F, h) { F.svg.setAttribute('viewBox', '0 0 ' + F.w + ' ' + h); }
  function setPlaying(F, on) {
    F.running = !!on && F.canPlay && !reduced();
    F.fig.dataset.playing = F.running ? 'true' : 'false';
    if (F.running) ensureRaf();
  }
  function ensureRaf() {
    if (!ANIM.raf && ANIM.figs.some(f => f.running)) { ANIM.last = performance.now(); ANIM.raf = requestAnimationFrame(frame); }
  }
  function frame(now) {
    const dt = Math.min(0.1, Math.max(0, (now - ANIM.last) / 1000));
    ANIM.last = now;
    for (const F of ANIM.figs) {
      if (!F.running) continue;
      F.t += dt;
      for (const u of F.upd) u(F.t);
    }
    if (ANIM.figs.some(f => f.running)) ANIM.raf = requestAnimationFrame(frame);
    else ANIM.raf = 0;
  }
  function activate(figs, refresh) {
    deactivate();
    ANIM.figs = figs;
    ANIM.refresh = refresh || null;
    for (const F of figs) setPlaying(F, !F.paused && F.canPlay);
    ensureRaf();
    ANIM.timer = setInterval(() => { if (ANIM.refresh) ANIM.refresh(); }, 1000);
    if (ANIM.refresh) ANIM.refresh();
  }
  function deactivate() {
    if (ANIM.raf) cancelAnimationFrame(ANIM.raf);
    ANIM.raf = 0;
    if (ANIM.timer) clearInterval(ANIM.timer);
    ANIM.timer = 0;
    for (const F of ANIM.figs) { F.running = false; F.fig.dataset.playing = 'false'; }
    ANIM.figs = [];
    ANIM.refresh = null;
  }

  /* A dot that moves along a path, forever, at a fixed speed. Not created under reduced motion. */
  function flowDots(F, layer, path, o) {
    const made = [];
    if (reduced()) return made;
    const len = path.getTotalLength();
    if (!len) return made;
    const n = o.n || 1, dir = o.dir || 1, sp = (o.speed || 60) / len;
    for (let i = 0; i < n; i++) {
      const off = i / n;
      const c = S('circle', { r: o.r || 2.6, class: 'd-dot ' + (o.cls || 'd-dot-metal'), 'data-keys': o.keys || null }, layer);
      const place = t => {
        let p = (off + t * sp) % 1;
        if (dir < 0) p = 1 - p;
        const q = path.getPointAtLength(p * len);
        c.setAttribute('cx', q.x.toFixed(1));
        c.setAttribute('cy', q.y.toFixed(1));
      };
      F.upd.push(place);
      place(0);
      made.push(c);
    }
    return made;
  }

  /* Clip the line between two rectangles' centers to their edges. */
  function edge(r, dx, dy) {
    const hx = r.w / 2, hy = r.h / 2;
    const tx = dx ? hx / Math.abs(dx) : Infinity, ty = dy ? hy / Math.abs(dy) : Infinity;
    const t = Math.min(tx, ty);
    return { x: r.x + r.w / 2 + dx * t, y: r.y + r.h / 2 + dy * t };
  }
  function link(a, b) {
    const dx = (b.x + b.w / 2) - (a.x + a.w / 2), dy = (b.y + b.h / 2) - (a.y + a.h / 2);
    const p = edge(a, dx, dy), q = edge(b, -dx, -dy);
    return { p, q, d: 'M' + p.x.toFixed(1) + ' ' + p.y.toFixed(1) + ' L' + q.x.toFixed(1) + ' ' + q.y.toFixed(1) };
  }

  /* Status squares, chips and counts that refresh about once a second. */
  function refreshAll(list) {
    const st = live();
    list.forEach(f => f(st));
  }

  /* ---------- view heads ---------- */
  function head(vk) {
    const v = spec.meta.views[vk];
    return '<div class="v-head"><p class="eyebrow">' + esc(v.eyebrow) + '</p><h1 class="v-title">' + esc(v.title) + '</h1><p class="lede">' + esc(v.lede) + '</p></div>';
  }
  function noteAfter(fig, text) {
    const p = document.createElement('p');
    p.className = 'd-note';
    p.setAttribute('aria-live', 'polite');
    p.textContent = text;
    fig.insertAdjacentElement('afterend', p);
    return p;
  }
  /* Hover or focus a keyed element: highlight every element that carries the key, dim the rest. */
  function focusKey(fig, key) {
    if (key) fig.setAttribute('data-focus', key); else fig.removeAttribute('data-focus');
    fig.querySelectorAll('[data-keys]').forEach(n => {
      const hot = !!key && (' ' + n.getAttribute('data-keys') + ' ').indexOf(' ' + key + ' ') >= 0;
      n.classList.toggle('d-hot', hot);
    });
  }
  function bindKey(el, fig, key, onKey) {
    const on = () => { focusKey(fig, key); if (onKey) onKey(key); };
    const off = () => { focusKey(fig, null); if (onKey) onKey(null); };
    el.addEventListener('mouseenter', on);
    el.addEventListener('mouseleave', off);
    el.addEventListener('focus', on);
    el.addEventListener('blur', off);
  }
  function goStage(id) { PF.go('graph', { stage: id }); }

  /* ================= Figure 1: How the factory runs ================= */
  function layoutStage(st, w) {
    const inner = w - 20;
    const name = wrap(st.name, FONT.title, inner);
    const was = wrap('was ' + joinList(oldNames(st.was)), FONT.body, inner);
    const nameBase = 37;
    const flowBase = nameBase + (name.length - 1) * 17 + 17;
    const wasBase = flowBase + 16;
    const divY = wasBase + (was.length - 1) * 13 + 10;
    const top = divY + 15;
    const twoCol = st.lanes.length > 4;
    const half = Math.ceil(st.lanes.length / 2);
    const gapC = 12;
    const colW = twoCol ? (inner - gapC) / 2 : inner;
    const colY = [top, top];
    const lanes = st.lanes.map((l, i) => {
      const c = twoCol && i >= half ? 1 : 0;
      const tasks = stageTasks(st.id).filter(t => t.lane === l.id);
      const lines = wrap(l.name, FONT.body, colW);
      const perRow = Math.max(1, Math.floor((colW + 2) / 10));
      const rows = Math.max(1, Math.ceil(tasks.length / perRow));
      const base = colY[c];
      const sqTop = base + (lines.length - 1) * 13 + 5;
      const end = sqTop + rows * 10 - 2;
      colY[c] = end + 15;
      return { l, tasks, lines, base, sqTop, perRow, end, x: c * (colW + gapC) };
    });
    const h = Math.max(divY, ...lanes.map(l => l.end)) + 14;
    return { name, was, nameBase, flowBase, wasBase, divY, lanes, h };
  }

  function buildFactoryFigure(host) {
    const STAGE_Y = 84, X0 = 232, RIGHT = 1184, GAP = 26;
    const OUT_W = 128, OUT_GAP = 66;
    const STAGE_R = RIGHT - OUT_W - OUT_GAP;
    const SPEC_W = { spec: 180, arch: 180, blocks: 250, chip: 190 };
    const wOf = st => SPEC_W[st.id] || 180;
    const sumW = STAGES.reduce((a, st) => a + wOf(st), 0);
    const k = (STAGE_R - X0 - GAP * (STAGES.length - 1)) / sumW;
    let x = X0;
    const cols = STAGES.map(st => {
      const w = wOf(st) * k;
      const c = { st, x, w, lay: layoutStage(st, w) };
      x += w + GAP;
      return c;
    });
    const H = Math.max(...cols.map(c => c.lay.h));
    const BOT = STAGE_Y + H, MIDY = STAGE_Y + H / 2;
    const col = id => cols.find(c => c.st.id === id);
    const spc = col('spec'), blk = col('blocks'), chip = col('chip');
    const OUT_X = RIGHT - OUT_W;
    const OUT = spec.meta.output || { name: 'GDSII', text: '' };
    const LB_Y = BOT + 68, LB_H = 58;
    const PB_Y = LB_Y + LB_H + 46, PB_H = 62;
    const BR_Y = PB_Y + PB_H + 46, BR_H = 200;
    const VH = BR_Y + BR_H + 14;

    const F = mount(host, {
      id: 'd-fig-factory', animated: true, width: 1200, height: VH,
      label: 'Block diagram of the factory. ' + STAGES.length + ' stage boxes run left to right from ' + STAGES[0].name + ' to ' + STAGES[STAGES.length - 1].name + ', each with its lanes and task squares. An order box feeds the first stage, and the last stage feeds a ' + OUT.name + ' box through a signature lock. A loop pool of ten loops sits below the stages, a shared pages band sits below that, and a work graph box watches the pages. A rework path returns from Chip assembly to Block design. Council, People and Outside boxes sit at the bottom.',
      caption: 'Results flow left to right through the stages, but every stage works at once. Loops write results to the pages, the work graph watches the pages and opens locks, and free loops take the ready tasks. The factory ends at the signed file the foundry accepts. Click a stage to see its tasks.'
    });
    const svg = F.svg;
    const M = markers(S('defs', null, svg), 'f');

    /* phase strip */
    const spans = {
      circuit: { x0: spc.x, x1: blk.x + blk.w / 2 - 4 },
      physical: { x0: blk.x + blk.w / 2 + 4, x1: blk.x + blk.w },
      assembly: { x0: chip.x, x1: chip.x + chip.w }
    };
    spec.phases.forEach(ph => {
      const sp = spans[ph.id];
      if (!sp) return;
      const lines = wrap(ph.name, FONT.mono, sp.x1 - sp.x0 - 2, 2).concat([flowRange(ph.flow)]);
      lines.forEach((l, i) => T(svg, sp.x0, 60 - (lines.length - 1 - i) * 12, l, 'd-t-mono'));
      RECT(svg, sp.x0, 66, sp.x1 - sp.x0, 3, 'd-phase-bar');
    });

    /* bands first, then connectors, then boxes and chips on top */
    RECT(svg, X0, LB_Y, RIGHT - X0, LB_H, 'd-band-loop');
    RECT(svg, X0, PB_Y, RIGHT - X0, PB_H, 'd-band-pages');

    const BAND_T = LB_Y, BAND_B = LB_Y + LB_H;
    const connectors = [];
    cols.forEach(c => {
      const xd = (c.x + c.w * 0.28).toFixed(1), xu = (c.x + c.w * 0.72).toFixed(1);
      connectors.push({
        d1: PATH(svg, 'M' + xd + ' ' + BOT + ' V' + BAND_T, 'd-ln-ink3'),
        d2: PATH(svg, 'M' + xd + ' ' + BAND_B + ' V' + PB_Y, 'd-ln-ink3'),
        u2: PATH(svg, 'M' + xu + ' ' + PB_Y + ' V' + BAND_B, 'd-ln-ink3'),
        u1: PATH(svg, 'M' + xu + ' ' + BAND_T + ' V' + BOT, 'd-ln-ink3')
      });
    });
    const council = PATH(svg, 'M244 ' + BR_Y + ' V' + (LB_Y + LB_H), 'd-ln-ink3 d-ln-dash');

    /* stage boxes */
    const squares = [];
    const stageNodes = {};
    cols.forEach(c => {
      const st = c.st, lay = c.lay;
      const g = GRP(svg, 'd-stage', { role: 'link', tabindex: '0', 'aria-label': st.name + '. Open in the work graph.' });
      stageNodes[st.id] = g;
      RECT(g, c.x, STAGE_Y, c.w, H, 'd-box d-box-stage d-frame');
      T(g, c.x + 10, STAGE_Y + 17, String(st.n), 'd-t-num');
      lay.name.forEach((l, i) => T(g, c.x + 10, STAGE_Y + lay.nameBase + i * 17, l, 'd-t-title'));
      T(g, c.x + 10, STAGE_Y + lay.flowBase, flowRange(st.flow), 'd-t-mono');
      lay.was.forEach((l, i) => T(g, c.x + 10, STAGE_Y + lay.wasBase + i * 13, l, 'd-t-body'));
      PATH(g, 'M' + (c.x + 10) + ' ' + (STAGE_Y + lay.divY) + ' H' + (c.x + c.w - 10), 'd-divider');
      lay.lanes.forEach(ln => {
        ln.lines.forEach((l, i) => T(g, c.x + 10 + ln.x, STAGE_Y + ln.base + i * 13, l, 'd-t-body'));
        ln.tasks.forEach((t, j) => {
          const sq = RECT(g, c.x + 10 + ln.x + (j % ln.perRow) * 10, STAGE_Y + ln.sqTop + Math.floor(j / ln.perRow) * 10, 8, 8, 'd-sq');
          const ttl = S('title', null, sq);
          squares.push({ el: sq, ttl, id: t.id });
        });
      });
      g.addEventListener('click', () => goStage(st.id));
      g.addEventListener('keydown', e => { if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); goStage(st.id); } });
    });

    /* order box and the arrows between stages */
    const ORDER_W = 160;
    const orderG = GRP(svg, 'd-order');
    RECT(orderG, 16, MIDY - 52, ORDER_W, 104, 'd-box d-box-order');
    T(orderG, 26, MIDY - 30, 'Order', 'd-t-title');
    TL(orderG, 26, MIDY - 8, wrap(CHECKS.order.who, FONT.body, ORDER_W - 20), 13, 'd-t-body');

    const arrows = [];
    arrows.push(PATH(svg, 'M' + (16 + ORDER_W) + ' ' + MIDY + ' H' + X0, 'd-ln', { 'marker-end': M.ink }));
    for (let i = 0; i < cols.length - 1; i++) {
      const a = cols[i], b = cols[i + 1];
      arrows.push(PATH(svg, 'M' + (a.x + a.w) + ' ' + MIDY + ' H' + b.x, 'd-ln', { 'marker-end': M.ink }));
    }
    /* the finished file: one signed file per die, accepted by the foundry */
    const last = cols[cols.length - 1];
    const outG = GRP(svg, 'd-order');
    RECT(outG, OUT_X, MIDY - 52, OUT_W, 104, 'd-box d-box-order');
    T(outG, OUT_X + 10, MIDY - 30, OUT.name, 'd-t-title');
    TL(outG, OUT_X + 10, MIDY - 8, wrap(OUT.text, FONT.body, OUT_W - 20, 5), 13, 'd-t-body');
    arrows.push(PATH(svg, 'M' + (last.x + last.w) + ' ' + MIDY + ' H' + OUT_X, 'd-ln', { 'marker-end': M.ink }));

    /* the place the order waits for mask money: a lock on the arrow into the file */
    const gc = last.x + last.w + OUT_GAP / 2;
    const lock = GRP(svg, 'd-lock');
    PATH(lock, 'M' + (gc - 3) + ' ' + (MIDY - 1) + ' V' + (MIDY - 5) + ' a3 3 0 0 1 6 0 V' + (MIDY - 1), 'd-lock-shackle');
    RECT(lock, gc - 5, MIDY - 1, 10, 8, 'd-lock-body');
    PATH(svg, 'M' + gc + ' ' + (MIDY + 4) + ' V' + (BOT - 23), 'd-lock-leader');
    plate(svg, gc, BOT - 12, 'signature', FONT.body, 'd-plate-paper', 'd-t-implant', 'middle');

    /* rework loop, chip assembly back to block design */
    const sx = chip.x + chip.w - 18, bx = blk.x + 18;
    const respin = PATH(svg, 'M' + sx + ' ' + STAGE_Y + ' V14 H' + bx + ' V' + STAGE_Y, 'd-ln-poly d-ln-dash', { 'marker-end': M.poly });
    const rlabel = 'a full-chip check misses spec → that block’s tasks reopen';
    plate(svg, (sx + bx) / 2, 18, rlabel, FONT.body, 'd-plate-paper', 'd-t-poly', 'middle');

    /* loop pool */
    const pool = spec.pool;
    plate(svg, 256, LB_Y + 17, 'Loop pool · ' + pool.makers + ' maker loops on leases · checkers ' + pool.checkers, FONT.mono, 'd-plate-panel', 'd-t-mono', 'start');
    const loopChips = [];
    pool.loops.forEach((id, i) => {
      const cx = 256 + i * ((RIGHT - 24 - 256 - 52) / (pool.loops.length - 1));
      const g = GRP(svg, 'd-chip');
      RECT(g, cx, LB_Y + 30, 52, 20, 'd-chip-box');
      T(g, cx + 8, LB_Y + 44, id.slice(-2), 'd-t-num');
      const spin = S('circle', { cx: cx + 44, cy: LB_Y + 40, r: 4, class: 'd-spin d-off' }, g);
      loopChips.push({ g, spin, id });
    });

    /* shared pages */
    T(svg, 256, PB_Y + 17, 'Shared pages', 'd-t-bold');
    const pageChips = [];
    PAGES.forEach((p, j) => {
      const px = 256 + j * ((RIGHT - 24 - 256 - 130) / (PAGES.length - 1));
      const g = GRP(svg, 'd-chip d-chip-page');
      RECT(g, px, PB_Y + 27, 130, 24, 'd-chip-box-diff');
      T(g, px + 65, PB_Y + 43, p.name, 'd-t-bold', 'middle');
    });

    /* work graph box and its two arrows */
    const WG_H = (PB_Y + PB_H) - LB_Y;
    const wg = GRP(svg, 'd-wg');
    RECT(wg, 16, LB_Y, ORDER_W, WG_H, 'd-box d-box-graph');
    T(wg, 26, LB_Y + 22, 'Work graph', 'd-t-title');
    TL(wg, 26, LB_Y + 40, wrap(ROLE.graph.text, FONT.body, ORDER_W - 20), 13, 'd-t-body');
    const loopArrow = PATH(svg, 'M' + (16 + ORDER_W) + ' ' + (LB_Y + 40) + ' H' + X0, 'd-ln-metal', { 'marker-end': M.metal });
    const pageArrow = PATH(svg, 'M' + X0 + ' ' + (PB_Y + 39) + ' H' + (16 + ORDER_W), 'd-ln-diff', { 'marker-end': M.diff });
    T(svg, 180, LB_Y + 30, 'leases', 'd-t-mono');
    T(svg, 180, PB_Y + 29, 'watches', 'd-t-mono');

    /* council, people, outside */
    const bottomY = BR_Y;
    const cw = 288, pw = 310, ow = 314;
    const cx0 = 232, px0 = 540, ox0 = 870;
    const CB = GRP(svg, 'd-bottom');
    RECT(CB, cx0, bottomY, cw, BR_H, 'd-box d-box-ghost');
    const cn = spec.council;
    T(CB, cx0 + 12, bottomY + 22, cn.name, 'd-t-title');
    let cyy = TL(CB, cx0 + 12, bottomY + 42, wrap(cn.who, FONT.body, cw - 24), 13, 'd-t-body') + 22;
    T(CB, cx0 + 12, cyy, 'Decides:', 'd-t-bold');
    cyy += 16;
    cn.decides.forEach(item => {
      T(CB, cx0 + 14, cyy, '\u2013', 'd-t-body');
      cyy = TL(CB, cx0 + 26, cyy, wrap(item, FONT.body, cw - 38), 13, 'd-t-body') + 15;
    });
    cyy += 4;
    cyy = TL(CB, cx0 + 12, cyy, wrap(cn.how, FONT.body, cw - 24), 13, 'd-t-body') + 16;
    const hC = cyy - bottomY;

    const PB = GRP(svg, 'd-bottom');
    RECT(PB, px0, bottomY, pw, BR_H, 'd-box d-box-order');
    T(PB, px0 + 12, bottomY + 22, 'People', 'd-t-title');
    let py = bottomY + 44;
    spec.checkpoints.forEach(c => {
      T(PB, px0 + 12, py, c.name, 'd-t-bold');
      py = TL(PB, px0 + 12, py + 16, wrap(c.who, FONT.body, pw - 24), 13, 'd-t-body') + 15;
      py = TL(PB, px0 + 12, py, wrap(c.waits, FONT.body, pw - 24), 13, c.id === 'tapeout' ? 'd-t-implant' : 'd-t-mono') + 17;
    });
    const hP = py - bottomY;

    const OB = GRP(svg, 'd-bottom');
    RECT(OB, ox0, bottomY, ow, BR_H, 'd-box d-box-ghost');
    T(OB, ox0 + 12, bottomY + 22, 'Outside', 'd-t-title');
    let oy = bottomY + 44;
    spec.outside.forEach(o => {
      T(OB, ox0 + 12, oy, o.name, 'd-t-bold');
      oy = TL(OB, ox0 + 12, oy + 16, wrap(o.does, FONT.body, ow - 24), 13, 'd-t-body') + 17;
    });
    oy = TL(OB, ox0 + 12, oy, wrap(spec.outsideNote || '', FONT.mono, ow - 24), 13, 'd-t-mono');
    const hO = oy + 16 - bottomY;
    const bottomH = Math.max(hC, hP, hO, 120);
    [CB, PB, OB].forEach(g => g.querySelector('rect').setAttribute('height', bottomH));
    setHeight(F, bottomY + bottomH + 14);

    /* connectors' dots: results go down to the pages, inputs come up */
    const layer = GRP(svg, 'd-dots');
    arrows.forEach(a => flowDots(F, layer, a, { speed: 56, cls: 'd-dot-metal' }));
    connectors.forEach(cn => {
      flowDots(F, layer, cn.d1, { speed: 44, cls: 'd-dot-metal' });
      flowDots(F, layer, cn.d2, { speed: 44, cls: 'd-dot-metal' });
      flowDots(F, layer, cn.u2, { speed: 44, cls: 'd-dot-diff' });
      flowDots(F, layer, cn.u1, { speed: 44, cls: 'd-dot-diff' });
    });
    flowDots(F, layer, loopArrow, { speed: 52, cls: 'd-dot-metal' });
    flowDots(F, layer, pageArrow, { speed: 52, cls: 'd-dot-diff' });
    /* a respin dot that runs the loop now and then */
    const rdot = S('circle', { r: 3, class: 'd-dot d-dot-poly d-off' }, layer);
    const rlen = respin.getTotalLength();
    F.upd.push(t => {
      if (reduced()) return;
      const ph = t % 7;
      const on = ph < 2.4;
      rdot.classList.toggle('d-off', !on);
      if (on) { const q = respin.getPointAtLength((ph / 2.4) * rlen); rdot.setAttribute('cx', q.x.toFixed(1)); rdot.setAttribute('cy', q.y.toFixed(1)); }
    });

    /* stage interaction */
    const refreshers = [];
    refreshers.push(st => {
      squares.forEach(s => {
        const status = st[s.id].status;
        s.el.setAttribute('class', 'd-sq d-s-' + status);
        s.ttl.textContent = TASK[s.id].name + ': ' + LABEL[status];
      });
    });
    refreshers.push(st => {
      loopChips.forEach(c => {
        const busy = TASKS.some(t => st[t.id].lease === c.id);
        c.g.setAttribute('class', 'd-chip' + (busy ? ' d-chip-busy' : ''));
        c.spin.setAttribute('class', 'd-spin' + (busy ? '' : ' d-off'));
      });
    });

    return { fig: F, refreshers, stageNodes };
  }

  /* ================= Figure 2: the old stations into the stages ================= */
  function buildMergeFigure(host) {
    const W = 1200, VH = 560;
    const F = mount(host, {
      id: 'd-fig-merge', animated: true, width: W, height: VH,
      label: 'Diagram of the twelve old stations on the left, each drawn to the stage that now owns its work on the right. Solid curves go to the owning stage, dashed curves carry a part of the work into another stage.',
      caption: 'Each line is a station’s work moving into the stage that now owns it. Dashed lines carry a part of a station’s work into another stage.'
    });
    const svg = F.svg;
    const M = markers(S('defs', null, svg), 'm');
    const olds = spec.old;
    const pitch = (480 - 30) / (olds.length - 1);
    const stTop = i => 44 + i * 99;
    const note = noteAfter(F.fig, 'Hover or focus a station, or a stage, to see where its work went.');
    const RX = 300, LX = 820;

    T(svg, 20, 28, 'Old stations, shape draft 0.8', 'd-t-mono');
    T(svg, LX, 28, NUMWORD(STAGES.length) + ' stages, parallel draft', 'd-t-mono');

    const curves = [];
    olds.forEach((o, j) => {
      const cy = 44 + j * pitch + 15;
      const keys = ['old:' + o.id, 'stage:' + o.to].concat(o.also.map(s => 'stage:' + s)).join(' ');
      const ti = STAGES.findIndex(s => s.id === o.to);
      const ty = stTop(ti) + 42;
      const d = 'M' + RX + ' ' + cy + ' C 500 ' + cy + ', 600 ' + ty + ', ' + LX + ' ' + ty;
      const solid = PATH(svg, d, 'd-ln-metal d-curve', { 'data-keys': 'old:' + o.id + ' stage:' + o.to, 'stroke-width': 1.6 });
      curves.push({ el: solid, keys: 'old:' + o.id + ' stage:' + o.to, solid: true });
      o.also.forEach(sid => {
        const si = STAGES.findIndex(s => s.id === sid);
        const sy = stTop(si) + 42;
        const dd = 'M' + RX + ' ' + (cy + 2) + ' C 500 ' + (cy + 2) + ', 600 ' + sy + ', ' + LX + ' ' + sy;
        const el = PATH(svg, dd, 'd-ln-metal d-ln-dash d-curve', { 'data-keys': 'old:' + o.id + ' stage:' + sid, 'stroke-width': 1 });
        curves.push({ el, keys: 'old:' + o.id + ' stage:' + sid, solid: false });
      });
      const row = GRP(svg, 'd-row', { 'data-keys': keys, tabindex: '0', role: 'button', 'aria-label': (o.n ? o.n + ' ' : '') + o.name + '. Owned by ' + STAGE[o.to].name + '.' });
      RECT(row, 20, 44 + j * pitch, 280, 30, 'd-box d-box-row');
      T(row, 30, 44 + j * pitch + 19, o.n ? String(o.n) : '–', 'd-t-num');
      T(row, 56, 44 + j * pitch + 19, o.name, 'd-t-bold');
      bindKey(row, F.fig, 'old:' + o.id, key => setNote(key));
    });

    const stageEls = [];
    STAGES.forEach((st, i) => {
      const top = stTop(i);
      const count = stageTasks(st.id).length;
      const g = GRP(svg, 'd-stage d-stage-merge', { 'data-keys': 'stage:' + st.id, tabindex: '0', role: 'button', 'aria-label': st.name + ', ' + count + ' tasks' });
      RECT(g, LX, top, 360, 84, 'd-box d-box-stage d-frame');
      T(g, LX + 16, top + 30, st.n + '  ' + st.name, 'd-t-title');
      T(g, LX + 16, top + 52, flowRange(st.flow) + ' · ' + count + ' tasks', 'd-t-mono');
      const takes = spec.old.filter(o => o.to === st.id).length;
      T(g, LX + 16, top + 70, 'owns ' + takes + ' old station' + (takes === 1 ? '' : 's'), 'd-t-body');
      bindKey(g, F.fig, 'stage:' + st.id, key => setNote(key));
      stageEls.push(g);
    });

    const layer = GRP(svg, 'd-dots');
    curves.forEach(c => flowDots(F, layer, c.el, { speed: c.solid ? 88 : 60, cls: 'd-dot-metal', keys: c.keys, r: c.solid ? 2.8 : 2.2 }));

    function setNote(key) {
      focusKey(F.fig, key);
      if (!key) { note.textContent = 'Hover or focus a station, or a stage, to see where its work went.'; return; }
      const parts = key.split(':');
      if (parts[0] === 'old') {
        const o = OLD[parts[1]];
        note.textContent = o.name + ' → ' + STAGE[o.to].name + '. ' + o.how + (o.also.length ? ' A part also goes to ' + joinList(o.also.map(s => STAGE[s].name)) + '.' : '');
      } else {
        const solid = spec.old.filter(o => o.to === parts[1]).map(o => o.name);
        const also = spec.old.filter(o => o.also.indexOf(parts[1]) >= 0).map(o => o.name);
        note.textContent = STAGE[parts[1]].name + ' takes ' + joinList(solid) + (also.length ? '; a part of ' + joinList(also) + ' also lands here' : '') + '.';
      }
    }
    return { fig: F, figs: [F], refresh: null };
  }

  /* ================= Figure 3: One task, one loop ================= */
  const RING_CENTERS = [[150, 300], [265, 147], [503, 82], [752, 106], [935, 210], [958, 353], [789, 482], [503, 518], [246, 441]];

  function buildLoopFigure(host) {
    const W = 1120, VH = 640;
    const F = mount(host, {
      id: 'd-fig-loop', animated: true, width: W, height: VH,
      label: 'Ring diagram of one task loop with nine steps in clockwise order: locked, ready, claim, read, write the test, make, test, post and unlock. A token moves around the ring. The make step splits into three worktrees, a failed test takes a branch through the journal back to make, and the shared pages sit in the middle.',
      caption: 'The token is one task. The checker writes the test before the maker starts, and the task posts only when its own test passes.'
    });
    const svg = F.svg;
    const M = markers(S('defs', null, svg), 'l');
    const RING = 'M 150 300 A 410 220 0 0 1 970 300 A 410 220 0 0 1 150 300';
    const ring = PATH(svg, RING, 'd-ring');
    const L = ring.getTotalLength();
    const NS_ = 1200;
    const sAt = j => ((((j % NS_) + NS_) % NS_) * L) / NS_;
    const pt = s => ring.getPointAtLength(((s % L) + L) % L);

    /* ring arrowheads, clockwise, between boxes */
    const centerS = RING_CENTERS.map(([cx, cy]) => {
      let best = 0, bd = 1e9;
      for (let i = 0; i < NS_; i++) { const p = pt(sAt(i)); const d = (p.x - cx) * (p.x - cx) + (p.y - cy) * (p.y - cy); if (d < bd) { bd = d; best = i; } }
      return sAt(best);
    });
    for (let i = 0; i < RING_CENTERS.length; i++) {
      let a = centerS[i], b = centerS[(i + 1) % RING_CENTERS.length];
      if (b <= a) b += L;
      const s = (a + b) / 2;
      const p = pt(s), q = pt(s + 1.5);
      const dx = q.x - p.x, dy = q.y - p.y, n0 = Math.hypot(dx, dy) || 1;
      const tx = dx / n0, ty = dy / n0, nx = -ty, ny = tx;
      const tip = { x: p.x + 5 * tx, y: p.y + 5 * ty };
      const b1 = { x: p.x - 4 * tx + 4 * nx, y: p.y - 4 * ty + 4 * ny };
      const b2 = { x: p.x - 4 * tx - 4 * nx, y: p.y - 4 * ty - 4 * ny };
      PATH(svg, 'M' + tip.x.toFixed(1) + ' ' + tip.y.toFixed(1) + ' L' + b1.x.toFixed(1) + ' ' + b1.y.toFixed(1) + ' L' + b2.x.toFixed(1) + ' ' + b2.y.toFixed(1) + ' Z', 'd-ah d-ah-ink2');
    }

    /* shared pages panel and its six chips */
    const panel = { x: 420, y: 242, w: 280, h: 116 };
    RECT(svg, panel.x, panel.y, panel.w, panel.h, 'd-band-pages');
    T(svg, panel.x + 12, panel.y + 22, 'Shared pages', 'd-t-bold');
    PAGES.forEach((p, j) => {
      const c = j % 3, r = Math.floor(j / 3);
      const g = GRP(svg, 'd-chip d-chip-page');
      RECT(g, panel.x + 12 + c * 88, panel.y + 32 + r * 32, 82, 24, 'd-chip-box-diff');
      T(g, panel.x + 12 + c * 88 + 41, panel.y + 48 + r * 32, p.name, 'd-t-bold', 'middle');
    });

    /* step boxes */
    const boxes = STEPS.map((s, i) => {
      const cx = RING_CENTERS[i][0], cy = RING_CENTERS[i][1];
      const roleCls = s.role === 'maker' ? 'd-box-metal' : s.role === 'checker' ? 'd-box-poly' : 'd-box-graph';
      const g = GRP(svg, 'd-step', { 'data-step': s.id });
      RECT(g, cx - 82, cy - 29, 164, 58, 'd-box d-frame ' + roleCls);
      T(g, cx - 72, cy - 11, s.name, 'd-t-title');
      const lines = wrap(s.box || s.text, FONT.body, 146, 2);
      TL(g, cx - 72, cy + 5, lines, 12, 'd-t-body');
      let bars = null;
      if (s.id === 'make') {
        bars = [0, 1, 2].map(k => PATH(g, 'M' + (cx - 70) + ' ' + (cy + 15 + k * 6) + ' H' + (cx + 70), 'd-worktree'));
      }
      return { g, cx, cy, step: s, bars };
    });
    const entry = boxes.map(b => {
      const inside = p => Math.abs(p.x - b.cx) <= 83 && Math.abs(p.y - b.cy) <= 30;
      let j = centerS[boxes.indexOf(b)] / L * NS_;
      j = Math.round(j) % NS_;
      let guard = 0;
      while (guard++ < NS_ && inside(pt(sAt(j - 1)))) j = (j - 1 + NS_) % NS_;
      return sAt(j);
    });

    /* spokes between pages and the boxes that touch them */
    const rectOf = b => ({ x: b.cx - 82, y: b.cy - 29, w: 164, h: 58 });
    const journal = { x: 935, y: 423, w: 140, h: 44 };
    const spokeDefs = [
      { from: panel, to: rectOf(boxes[3]), dir: 1 },
      { from: rectOf(boxes[4]), to: panel, dir: 1 },
      { from: rectOf(boxes[7]), to: panel, dir: 1 },
      { from: journal, to: panel, dir: 1 }
    ];
    const spokes = spokeDefs.map(sd => {
      const lk = link(sd.from, sd.to);
      return PATH(svg, lk.d, 'd-ln-diff');
    });

    /* failure branch: test to journal to make, then journal to council */
    RECT(svg, journal.x, journal.y, journal.w, journal.h, 'd-box-dashpoly');
    T(svg, journal.x + 12, journal.y + 18, 'Journal', 'd-t-bold');
    T(svg, journal.x + 12, journal.y + 34, 'failed cases', 'd-t-body');
    const branchA = PATH(svg, 'M871 462 H935', 'd-ln-poly d-ln-dash', { 'marker-end': M.poly });
    const branchB = PATH(svg, 'M1005 423 V382', 'd-ln-poly d-ln-dash', { 'marker-end': M.poly });
    TL(svg, 1015, 402, wrap(BRANCH.journal.short, FONT.body, 90), 13, 'd-t-poly');

    /* council sits below the journal */
    const councilRect = { x: 905, y: 528, w: 200, h: 64 };
    const councilLine = spec.loop.roles.find(r => r.id === 'council').text.split(/(?<=\.)\s+/)[1] || '';
    RECT(svg, councilRect.x, councilRect.y, councilRect.w, councilRect.h, 'd-box d-box-ghost');
    T(svg, councilRect.x + 12, councilRect.y + 20, spec.council.name, 'd-t-title');
    TL(svg, councilRect.x + 12, councilRect.y + 38, wrap(councilLine, FONT.body, 176), 13, 'd-t-body');
    PATH(svg, 'M1005 467 V528', 'd-ln-ink3 d-ln-dash', { 'marker-end': M.ink3 });
    plate(svg, 1012, 500, BRANCH.council.short, FONT.mono, 'd-plate-paper', 'd-t-mono', 'start');

    const requestRect = { x: 955, y: 38, w: 150, h: 44 };
    RECT(svg, requestRect.x, requestRect.y, requestRect.w, requestRect.h, 'd-box d-box-ghost');
    T(svg, requestRect.x + 12, requestRect.y + 18, 'Request', 'd-t-title');
    T(svg, requestRect.x + 12, requestRect.y + 34, 'a lab task', 'd-t-body');
    PATH(svg, 'M1040 340 H1100 V82', 'd-ln-ink3 d-ln-dash', { 'marker-end': M.ink3 });
    TL(svg, 1024, 262, wrap(BRANCH.request.short, FONT.body, 70), 13, 'd-t-body');

    /* stale path into ready, gold */
    const stale = PATH(svg, 'M422 244 C388 214 362 182 350 162', 'd-ln-gold d-ln-dash', { 'marker-end': M.gold });
    plate(svg, 372, 236, BRANCH.stale.short, FONT.mono, 'd-plate-paper', 'd-t-gold', 'end');

    /* the arc from unlock back to locked */
    TL(svg, 12, 350, wrap('a result on the pages opens the next task’s lock', FONT.body, 140), 13, 'd-t-body');

    /* unlock fans out to the tasks that need it */
    const fanTargets = [[62, 518], [116, 546], [174, 572]];
    fanTargets.forEach(([x0, y0]) => RECT(svg, x0 - 6, y0 - 6, 12, 12, 'd-sq-ghost'));
    T(svg, 62, 600, 'the tasks that need it', 'd-t-mono');
    const fanLines = fanTargets.map(([x0, y0]) => PATH(svg, 'M246 470 L' + x0 + ' ' + y0, 'd-ln-ink3'));

    /* dots and token */
    const layer = GRP(svg, 'd-dots');
    flowDots(F, layer, spokes[0], { speed: 40, cls: 'd-dot-diff' });
    flowDots(F, layer, spokes[1], { speed: 40, cls: 'd-dot-diff' });
    flowDots(F, layer, spokes[2], { speed: 40, cls: 'd-dot-diff' });
    flowDots(F, layer, spokes[3], { speed: 40, cls: 'd-dot-diff' });
    const extras = [];
    const extra = (cls, r) => { const c = S('circle', { r: r || 2.4, class: 'd-dot ' + cls + ' d-off' }, layer); extras.push(c); return c; };
    const bars = boxes[5].bars;
    const barDots = bars.map(() => extra('d-dot-small d-dot-metal', 2.2));
    const postDot = extra('d-dot-small d-dot-diff', 2.6);
    const goldDot = extra('d-dot-gold', 4);
    const fanDots = fanTargets.map(() => extra('d-dot-small d-dot-metal', 2.4));
    const tok = S('circle', { r: 6, class: 'd-dot d-token', cx: 0, cy: 0 }, layer);
    const placeTok = q => { tok.setAttribute('cx', q.x.toFixed(1)); tok.setAttribute('cy', q.y.toFixed(1)); };
    const placeDot = (c, q) => { c.setAttribute('cx', q.x.toFixed(1)); c.setAttribute('cy', q.y.toFixed(1)); c.classList.remove('d-off'); };
    const hideExtras = () => extras.forEach(c => c.classList.add('d-off'));

    /* segments: each has a duration, the box it holds on (or null), and run(p) with p in 0..1 */
    const seg = (d, box, run, o) => Object.assign({ d, box, run }, o || {});
    const holdSeg = (i, d, o) => seg(d, i, () => placeTok(pt(entry[i])), o);
    const moveSeg = (a, b, d) => {
      let s0 = entry[a], s1 = entry[b];
      if (s1 <= s0) s1 += L;
      return seg(d, null, p => placeTok(pt(s0 + (s1 - s0) * p)));
    };
    const hopSeg = (p0, p1, d) => seg(d, null, p => placeTok({ x: p0.x + (p1.x - p0.x) * p, y: p0.y + (p1.y - p0.y) * p }));
    const pathSeg = (path, d) => { const len = path.getTotalLength(); return seg(d, null, p => placeTok(path.getPointAtLength(p * len))); };
    const flashSeg = d => seg(d, 6, () => placeTok(pt(entry[6])), { flash: true, note: 'Journal: ' + BRANCH.journal.text });
    const splitSeg = d => seg(d, 5, p => {
      placeTok(pt(entry[5]));
      bars.forEach((bar, k) => {
        const q = (p - k * 0.12) / 0.88;
        if (q <= 0 || q >= 1) { barDots[k].classList.add('d-off'); return; }
        const x0 = boxes[5].cx - 70, x1 = boxes[5].cx + 70;
        placeDot(barDots[k], { x: x0 + (x1 - x0) * q, y: boxes[5].cy + 15 + k * 6 });
      });
    }, { note: 'Make: ' + STEP.make.text });
    const spokeSeg = d => seg(d, 7, p => {
      placeTok(pt(entry[7]));
      const q = spokes[2].getPointAtLength(p * spokes[2].getTotalLength());
      placeDot(postDot, q);
    });
    const fanSeg = d => seg(d, 8, p => {
      placeTok(pt(entry[8]));
      const start = { x: 246, y: 470 };
      fanTargets.forEach(([x0, y0], k) => {
        const q = (p - k * 0.15) / 0.85;
        if (q <= 0 || q >= 1) { fanDots[k].classList.add('d-off'); return; }
        placeDot(fanDots[k], { x: start.x + (x0 - start.x) * q, y: start.y + (y0 - start.y) * q });
      });
    });
    const staleSeg = d => seg(d, 8, p => {
      placeTok(pt(entry[8]));
      const q = stale.getPointAtLength(p * stale.getTotalLength());
      placeDot(goldDot, q);
    }, { note: 'Stale: ' + BRANCH.stale.text });

    const lapSegs = n => {
      const fail = n % 2 === 1, doStale = n % 3 === 2;
      const s = [
        holdSeg(0, 0.5), moveSeg(0, 1, 0.6), holdSeg(1, 0.5), moveSeg(1, 2, 0.6), holdSeg(2, 0.5), moveSeg(2, 3, 0.6),
        holdSeg(3, 0.5), moveSeg(3, 4, 0.6), holdSeg(4, 0.5), moveSeg(4, 5, 0.5), holdSeg(5, 0.5), splitSeg(1.0), moveSeg(5, 6, 0.6)
      ];
      if (fail) {
        const A0 = { x: 871, y: 462 }, B1 = { x: 985, y: 382 };
        s.push(flashSeg(0.4), hopSeg(pt(entry[6]), A0, 0.25), pathSeg(branchA, 0.5), pathSeg(branchB, 0.7), hopSeg(B1, pt(entry[5]), 0.2), holdSeg(5, 0.3), moveSeg(5, 6, 0.6));
      }
      s.push(holdSeg(6, 0.5), moveSeg(6, 7, 0.6), spokeSeg(0.8), moveSeg(7, 8, 0.6), holdSeg(8, 0.4));
      s.push(fanSeg(1.0));
      if (doStale) s.push(staleSeg(1.4));
      s.push(moveSeg(8, 0, 0.8));
      return s;
    };
    const lapLength = segs => segs.reduce((a, s) => a + s.d, 0);
    let lapIdx = 0, lapStart = 0, segs = lapSegs(0), lapLen = lapLength(segs);
    let lastSeg = null, lastBox = -1;
    const narr = document.createElement('p');
    narr.className = 'd-note';
    narr.setAttribute('aria-live', 'polite');
    const narrBase = STEPS[0];
    narr.textContent = narrBase.name + ': ' + narrBase.text;
    F.fig.insertAdjacentElement('afterend', narr);

    function step(t) {
      while (t - lapStart >= lapLen) {
        lapStart += lapLen;
        lapIdx++;
        segs = lapSegs(lapIdx);
        lapLen = lapLength(segs);
      }
      let u = Math.max(0, t - lapStart), i = 0;
      while (i < segs.length - 1 && u >= segs[i].d) { u -= segs[i].d; i++; }
      const sg = segs[i];
      const p = Math.min(1, u / sg.d);
      if (sg !== lastSeg) {
        lastSeg = sg;
        hideExtras();
        if (sg.box !== null && sg.box !== undefined) {
          boxes.forEach((b, k) => b.g.classList.toggle('d-hl', k === sg.box));
          boxes[6].g.classList.toggle('d-flash', !!sg.flash && sg.box === 6);
          if (sg.box !== lastBox || sg.note) {
            lastBox = sg.box;
            narr.textContent = sg.note || (STEPS[sg.box].name + ': ' + STEPS[sg.box].text);
          }
        }
      }
      sg.run(p);
    }
    F.upd.push(step);
    step(0);

    return { fig: F, figs: [F], refresh: null };
  }

  /* ================= Figure 4: Who reads and writes each page ================= */
  function buildTrafficFigure(host) {
    const W = 1100, VH = 420;
    const F = mount(host, {
      id: 'd-fig-traffic', animated: true, width: W, height: VH,
      label: 'Bipartite diagram. The ' + NUMWORD(STAGES.length).toLowerCase() + ' stages are on the left and the six shared pages on the right. Blue lines carry results from a stage onto a page, and green dashed lines carry inputs from a page back to a stage. A line is thicker with more tasks that use it.',
      caption: 'Blue lines carry results onto a page, green dashed lines carry inputs back. A line gets thicker with the number of tasks that use it.'
    });
    const svg = F.svg;
    const note = noteAfter(F.fig, 'Hover a stage or a page to see what it writes and reads.');
    const SX = 30, SW = 300, PXL = 770, PW = 300;
    const stY = i => 50 + i * 76;
    const pgY = j => 40 + j * 62;
    const counts = {};
    STAGES.forEach(st => PAGES.forEach(p => {
      const ts = stageTasks(st.id);
      counts[st.id + '|' + p.id] = { w: ts.filter(t => t.writes.indexOf(p.id) >= 0).length, r: ts.filter(t => t.reads.indexOf(p.id) >= 0).length };
    }));

    const curves = [];
    let readIdx = 0;
    STAGES.forEach((st, i) => PAGES.forEach((p, j) => {
      const c = counts[st.id + '|' + p.id];
      const sy = stY(i), py = pgY(j);
      const key = 'stage:' + st.id + ' page:' + p.id;
      if (c.w) {
        const a = sy + 20, b = py + 18;
        const width = Math.min(4, 1 + 0.75 * (c.w - 1));
        const el = PATH(svg, 'M' + (SX + SW) + ' ' + a + ' C 540 ' + a + ', 560 ' + b + ', ' + PXL + ' ' + b, 'd-ln-metal d-curve', { 'data-keys': key, 'stroke-width': width.toFixed(2) });
        curves.push({ el, key, n: Math.min(3, c.w), speed: 58, cls: 'd-dot-metal', r: 2.6, rest: true });
      }
      if (c.r) {
        const a2 = sy + 36, b2 = py + 32;
        const el = PATH(svg, 'M' + PXL + ' ' + b2 + ' C 560 ' + b2 + ', 540 ' + a2 + ', ' + (SX + SW) + ' ' + a2, 'd-ln-diff d-ln-dash d-curve d-curve-read', { 'data-keys': key });
        curves.push({ el, key, n: Math.min(2, 1 + Math.floor(c.r / 3)), speed: 46, cls: 'd-dot-diff', r: 2.2, rest: readIdx++ % 3 === 0 });
      }
    }));

    STAGES.forEach((st, i) => {
      const ts = stageTasks(st.id);
      const wp = PAGES.filter(p => ts.some(t => t.writes.indexOf(p.id) >= 0)).length;
      const rp = PAGES.filter(p => ts.some(t => t.reads.indexOf(p.id) >= 0)).length;
      const g = GRP(svg, 'd-stage d-stage-traffic', { 'data-keys': 'stage:' + st.id, tabindex: '0', role: 'button', 'aria-label': st.name + ': ' + ts.length + ' tasks' });
      RECT(g, SX, stY(i), SW, 56, 'd-box d-box-stage d-frame');
      T(g, SX + 12, stY(i) + 22, st.n + '  ' + st.name, 'd-t-title');
      T(g, SX + 12, stY(i) + 42, ts.length + ' tasks · writes ' + wp + ' pages · reads ' + rp, 'd-t-mono');
      bindKey(g, F.fig, 'stage:' + st.id, key => setNote(key));
    });
    PAGES.forEach((p, j) => {
      const writers = TASKS.filter(t => t.writes.indexOf(p.id) >= 0).length;
      const readers = TASKS.filter(t => t.reads.indexOf(p.id) >= 0).length;
      const g = GRP(svg, 'd-page', { 'data-keys': 'page:' + p.id, tabindex: '0', role: 'button', 'aria-label': p.name + ': written by ' + writers + ' tasks, read by ' + readers });
      RECT(g, PXL, pgY(j), PW, 50, 'd-box d-box-diff d-frame');
      PATH(g, 'M' + (PXL + 12) + ' ' + (pgY(j) + 13) + ' H' + (PXL + 22) + ' L' + (PXL + 26) + ' ' + (pgY(j) + 17) + ' V' + (pgY(j) + 33) + ' H' + (PXL + 12) + ' Z', 'd-doc-icon');
      T(g, PXL + 36, pgY(j) + 22, p.name, 'd-t-title');
      T(g, PXL + 36, pgY(j) + 40, 'written by ' + writers + ' · read by ' + readers, 'd-t-mono');
      bindKey(g, F.fig, 'page:' + p.id, key => setNote(key));
    });

    /* at rest only the write curves and every third read curve carry dots; a hovered stage or page shows all of its own */
    function applyDots(key) {
      dots.forEach(d => {
        const hot = !!key && (' ' + d.getAttribute('data-keys') + ' ').indexOf(' ' + key + ' ') >= 0;
        const rest = d.getAttribute('data-rest') === '1';
        d.classList.toggle('d-off', !(hot || rest));
      });
    }
    function setNote(key) {
      focusKey(F.fig, key);
      applyDots(key);
      if (!key) { note.textContent = 'Hover a stage or a page to see what it writes and reads.'; return; }
      const [kind, id] = key.split(':');
      if (kind === 'stage') {
        const ts = stageTasks(id);
        const w = PAGES.filter(p => ts.some(t => t.writes.indexOf(p.id) >= 0)).map(p => p.name);
        const r = PAGES.filter(p => ts.some(t => t.reads.indexOf(p.id) >= 0)).map(p => p.name);
        note.textContent = STAGE[id].name + ' writes ' + joinList(w) + ' and reads ' + joinList(r) + '.';
      } else {
        const ws = STAGES.filter(st => stageTasks(st.id).some(t => t.writes.indexOf(id) >= 0)).map(st => st.name);
        note.textContent = PAGE[id].name + ' is written from ' + joinList(ws) + '. ' + PAGE[id].rule;
      }
    }

    const layer = GRP(svg, 'd-dots');
    const dots = [];
    curves.forEach(c => {
      flowDots(F, layer, c.el, { n: c.n, speed: c.speed, cls: c.cls, r: c.r, keys: c.key }).forEach(d => {
        d.setAttribute('data-rest', c.rest ? '1' : '0');
        dots.push(d);
      });
    });
    applyDots(null);
    return { fig: F, figs: [F], refresh: null };
  }

  /* ================= views ================= */
  const VIEW = {};

  PF.views.factory = {
    init(root) {
      root.innerHTML = head('factory')
        + '<section class="d-sec"><h2 class="v-h2">How the factory runs</h2><div data-host="f1"></div></section>'
        + '<section class="d-sec"><h2 class="v-h2">' + spec.old.filter(o => o.n).length + ' stations into ' + STAGES.length + ' stages</h2><div data-host="f2"></div></section>'
        + '<section class="d-sec"><h2 class="v-h2">The ' + NUMWORD(STAGES.length).toLowerCase() + ' stages</h2><div class="d-cards" data-cards></div></section>'
        + '<section class="d-sec"><h2 class="v-h2">Rules of the parallel factory</h2><div class="d-rules" data-rules></div></section>';
      const one = buildFactoryFigure(root.querySelector('[data-host="f1"]'));
      const two = buildMergeFigure(root.querySelector('[data-host="f2"]'));
      const cards = root.querySelector('[data-cards]');
      const counters = [];
      const oldNamesFor = st => joinList(oldNames(st.was));
      STAGES.forEach(st => {
        const ids = stageTasks(st.id).map(t => t.id);
        const art = document.createElement('article');
        art.className = 'd-card';
        art.innerHTML = '<p class="fine mono">' + st.n + ' · ' + esc(flowRange(st.flow)) + '</p>'
          + '<h3 class="v-h2">' + esc(st.name) + '</h3>'
          + '<p class="d-q">' + esc(st.question) + '</p>'
          + '<p class="fine">' + esc(flowRange(st.flow)) + ': ' + esc(flowName(st.flow[0])) + (st.flow[0] !== st.flow[1] ? ' → ' + esc(flowName(st.flow[1])) : '') + '</p>'
          + '<p class="fine">was ' + esc(oldNamesFor(st)) + '</p>'
          + '<p class="d-body">' + esc(st.why) + '</p>'
          + '<div class="d-chips">' + st.lanes.map(l => '<span class="chip">' + esc(l.name) + ' · ' + stageTasks(st.id).filter(t => t.lane === l.id).length + '</span>').join('') + '</div>'
          + '<p class="d-count mono"></p>'
          + '<div><button type="button" class="btn">Open in the work graph</button></div>';
        art.querySelector('button').addEventListener('click', () => goStage(st.id));
        cards.appendChild(art);
        counters.push({ el: art.querySelector('.d-count'), ids });
      });
      const rules = root.querySelector('[data-rules]');
      spec.rules.forEach(r => {
        const d = document.createElement('div');
        d.className = 'd-rule';
        d.innerHTML = '<span class="mono fine">' + esc(r.id) + '</span><h3 class="v-h3">' + esc(r.title) + '</h3><p class="d-body">' + esc(r.text) + '</p>';
        rules.appendChild(d);
      });
      const refresh = () => {
        const st = live();
        one.refreshers.forEach(f => f(st));
        counters.forEach(c => { c.el.textContent = tallyText(c.ids, st); });
        STAGES.forEach(s => {
          const ids = stageTasks(s.id).map(t => t.id);
          const n = one.stageNodes[s.id];
          if (n) n.setAttribute('aria-label', s.name + ': ' + tallyText(ids, st) + '. Open in the work graph.');
        });
      };
      /* stage boxes in the factory figure: clicks and keys are set in buildFactoryFigure */
      VIEW.factory = { figs: [one.fig, two.fig], refresh, figures: [one, two] };
    },
    show() { const v = VIEW.factory; if (v) activate(v.figs, v.refresh); },
    hide() { deactivate(); }
  };

  PF.views.loop = {
    init(root) {
      const notes = spec.loop;
      root.innerHTML = head('loop')
        + '<section class="d-sec"><h2 class="v-h2">One task, one loop</h2><div data-host="l1"></div></section>'
        + '<section class="d-sec"><div class="d-2col">'
        + '<div class="d-panel"><h3 class="v-h3">Who does what</h3><ul class="d-list">' + notes.roles.map(r => '<li><strong>' + esc(r.name) + '.</strong> ' + esc(r.text) + '</li>').join('') + '</ul></div>'
        + '<div class="d-panel"><h3 class="v-h3">How a test can pass</h3><ul class="d-list">' + ORACLES.map(o => '<li><strong>' + esc(o.id) + '.</strong> ' + esc(o.text) + '</li>').join('') + '</ul></div>'
        + '<div class="d-panel"><h3 class="v-h3">The rungs a number can stand on</h3><ol class="d-ladder">' + spec.rungs.map(r => '<li><span class="rung">' + esc(r.badge) + '</span><span><strong>' + esc(r.name) + '.</strong> ' + esc(r.text) + '</span></li>').join('') + '</ol></div>'
        + '<div class="d-panel"><h3 class="v-h3">Branches</h3><ul class="d-list">' + notes.branches.map(b => '<li><strong>' + esc(b.name) + '.</strong> ' + esc(b.text) + '</li>').join('') + '</ul></div>'
        + '</div></section>';
      const F = buildLoopFigure(root.querySelector('[data-host="l1"]'));
      VIEW.loop = { figs: F.figs, refresh: null };
    },
    show() { const v = VIEW.loop; if (v) activate(v.figs, v.refresh); },
    hide() { deactivate(); }
  };

  PF.views.pages = {
    init(root) {
      const writesBy = p => STAGES.filter(st => stageTasks(st.id).some(t => t.writes.indexOf(p.id) >= 0));
      root.innerHTML = head('pages')
        + '<section class="d-sec"><h2 class="v-h2">Who reads and writes each page</h2><div data-host="p1"></div></section>'
        + '<section class="d-sec"><h2 class="v-h2">The six pages</h2><div class="d-cards d-cards-pages" data-cards></div></section>'
        + '<section class="d-sec"><h2 class="v-h2">Reads and writes by stage</h2><div class="d-table-wrap"><table class="d-table"><caption class="sr-only">Tasks that write (W) and read (R) each page, per stage</caption><thead><tr><th scope="col">Stage</th>'
        + PAGES.map(p => '<th scope="col">' + esc(p.name) + '</th>').join('') + '</tr></thead><tbody>'
        + STAGES.map(st => '<tr><th scope="row">' + esc(st.name) + '</th>' + PAGES.map(p => {
          const ts = stageTasks(st.id);
          const w = ts.filter(t => t.writes.indexOf(p.id) >= 0).length;
          const r = ts.filter(t => t.reads.indexOf(p.id) >= 0).length;
          const parts = [];
          if (w) parts.push('<span class="d-w">W ' + w + '</span>');
          if (r) parts.push('<span class="d-r">R ' + r + '</span>');
          return '<td>' + parts.join(' · ') + '</td>';
        }).join('') + '</tr>').join('')
        + '</tbody></table></div></section>'
        + '<section class="d-sec"><h2 class="v-h2">How the pages coordinate the work</h2><ul class="d-coord">'
        + spec.coordination.map(c => '<li><strong>' + esc(c.name) + '.</strong> ' + esc(c.text) + '</li>').join('') + '</ul></section>'
        + '<section class="d-sec"><h2 class="v-h2">Where people come in</h2><div class="d-cards">'
        + spec.checkpoints.map(c => '<article class="d-card"><h3 class="v-h3">' + esc(c.name) + '</h3><p class="d-body">' + esc(c.who) + '</p><p class="fine">' + esc(c.waits) + '</p></article>').join('')
        + '</div></section>'
        + '<section class="d-sec"><h2 class="v-h2">Outside the factory</h2><div class="d-cards">'
        + spec.outside.map(o => '<article class="d-card"><h3 class="v-h3">' + esc(o.name) + '</h3><p class="d-body">' + esc(o.does) + '</p></article>').join('')
        + '</div></section>';
      const F = buildTrafficFigure(root.querySelector('[data-host="p1"]'));
      const cards = root.querySelector('[data-cards]');
      PAGES.forEach(p => {
        const ws = TASKS.filter(t => t.writes.indexOf(p.id) >= 0).length;
        const rs = TASKS.filter(t => t.reads.indexOf(p.id) >= 0).length;
        const art = document.createElement('article');
        art.className = 'd-card';
        art.innerHTML = '<svg class="d-doc" viewBox="0 0 14 18" width="14" height="18" aria-hidden="true"><path d="M0 0 H9 L14 5 V18 H0 Z" class="d-doc-fill"/></svg>'
          + '<h3 class="v-h2">' + esc(p.name) + '</h3>'
          + '<p class="d-body"><strong>Holds.</strong> ' + esc(p.holds) + '</p>'
          + '<p class="d-rule"><em>' + esc(p.rule) + '</em></p>'
          + '<p class="fine mono">written by ' + ws + ' tasks · read by ' + rs + ' tasks</p>'
          + '<div class="d-chips">' + writesBy(p).map(st => '<span class="chip">' + esc(st.short) + '</span>').join('') + '</div>';
        cards.appendChild(art);
      });
      VIEW.pages = { figs: F.figs, refresh: null };
    },
    show() { const v = VIEW.pages; if (v) activate(v.figs, v.refresh); },
    hide() { deactivate(); }
  };

  /* Refresh the factory's live squares and counts about once a second while the view is visible. */
  PF.diagrams = {
    dots() {
      const v = PF.current;
      const root = v ? document.getElementById('view-' + v) : null;
      return root ? root.querySelectorAll('figure[data-playing="true"] circle.d-dot:not(.d-off)').length : 0;
    },
    figures() { return RENDERED.slice(); },
    playing() { return ANIM.figs.some(f => f.running); }
  };
})();
