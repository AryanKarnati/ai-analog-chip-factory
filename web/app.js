/* Analog Chip Factory dashboard. Vanilla JS, no build step. It talks to the factory's API (DESIGN.md 8.2)
   and shows six screens: Overview, Work graph, Tasks, Pages, Council, Settings. Plain words throughout. */
(function () {
  'use strict';

  const POLL_MS = 1000;
  const VIEW_NAMES = ['overview', 'graph', 'tasks', 'pages', 'council', 'settings'];
  const SIGN_WORDS = {
    'sign-access': 'the foundry agreements and tool licences',
    'sign-tapeout': 'the locked predictions and the GDSII files they cover — this commits the mask money'
  };
  const SIGN_AFTER = {
    'sign-access': 'After signing, the process kits and tool licences arrive.',
    'sign-tapeout': 'After signing, the predictions and GDSII files it covers are locked.'
  };
  const STATUS_NAME = { done: 'done', active: 'active', ready: 'ready', blocked: 'blocked', person: 'needs a person' };
  // The same as crates/core/src/presets.rs. The blueprint says "several" approaches: three is the least that counts as several.
  const BLUEPRINT_APPROACHES = 3;
  const FEWER_NOTE = "The blueprint's factory runs 10 loops with several approaches at once. "
    + "Fewer cost less and take longer. Change this in Settings.";
  // recheck: no agent works. A rerun tests the earlier result first, and it counts again when it still passes.
  const ROLE_NAME = { redteam: 'red team', recheck: 'earlier result, tested again' };
  const STATUS_FALLBACK = {
    done: 'Passed its test. Its numbers are on the pages.',
    person: 'Waits for a person to sign. Only two signatures hold anything up.'
  };
  // Health rows: the server's keys (programs and process kits), a plain name, and what it is for if missing.
  const HEALTH_PROGRAMS = [
    ['ngspice', 'ngspice', 'Simulates the transistors themselves (transistor-level simulation).'],
    ['klayout', 'KLayout', 'Draws and checks the layout: design-rule checks (DRC) and XOR comparisons.'],
    ['magic', 'Magic', 'Layout editor used for extraction, which pulls the circuit back out of the drawing (optional).'],
    ['netgen', 'Netgen', 'Compares the extracted circuit with the intended one: LVS, the layout-versus-schematic check (optional).'],
    ['claude', 'Claude Code', 'The local CLI that runs the live maker and checker agents. Needed only for live mode.'],
    ['gemini', 'Gemini CLI', 'An optional second model family for checkers (rule P5).']
  ];
  const HEALTH_PDKS = [
    ['sky130A', 'Process kit: SKY130', 'The open SKY130 process kit: the rules and devices for one chip process.'],
    ['ihp-sg13g2', 'Process kit: IHP SG13G2', 'The open IHP SG13G2 process kit: the rules and devices the Pilot uses.']
  ];
  const SANDBOX_TEXT = "Live agents can run shell commands on this machine. Run ./run.sh setup --sandbox so their commands run in Claude Code's sandbox.";
  const SANDBOX_OPTS = [['auto', 'auto'], ['required', 'required'], ['off', 'off']];
  const SANDBOX_HELP = [
    ['auto', 'auto: use the sandbox when bubblewrap and socat are installed; otherwise run without it.'],
    ['required', 'required: refuse to run live agents unless the sandbox is installed.'],
    ['off', 'off: never use the sandbox, even when it is installed.']
  ];
  const BACKENDS = [['dryrun', 'dry run (simulated)'], ['claude-code', 'Claude Code (live)'], ['command', 'another command-line tool']];
  const FOUNDRY = [['dryrun', 'dry run (simulated)'], ['local-precheck', 'local checks only'], ['manual', 'a person records the answer']];
  // The same values as crates/core/src/presets.rs. give_up_first is the comma-separated text box.
  const PRESETS = {
    order1: {
      name: 'Order 1 — Llama 3.1 8B', model: 'meta-llama/Llama-3.1-8B', tokens_per_s: 20000, context_len: 131072, users_per_chip: 1,
      tokens_per_j: '', accuracy_floor: 0.99, budget_usd: '', process_candidates: '', adapters_allowed: 'no',
      give_up_first: 'users per chip, tokens/J, context length, tokens/s', decoding: 'greedy', notes: '', model_path: ''
    },
    pilot: {
      name: 'Pilot — tiny model on IHP SG13G2', model: 'roneneldan/TinyStories-1M', tokens_per_s: 1000, context_len: 256, users_per_chip: 1,
      tokens_per_j: '', accuracy_floor: 0.99, budget_usd: '', process_candidates: 'IHP SG13G2 (open PDK)', adapters_allowed: 'no',
      give_up_first: 'tokens/s, context length', decoding: 'greedy', notes: '', model_path: ''
    }
  };

  const ST = {
    bp: null, settings: null, health: null, orders: [], orderId: null, order: null, spec: null, snap: null,
    lastEvent: 0, events: [], tick: 0, pollErr: false, viewKey: '', page: 'orders', pageKey: '', pageEntries: [],
    pageSearch: '', council: [], filters: { q: '', status: '', stage: '', kind: '' }, drawerId: null, drawerSig: '',
    lastPageTab: '', personErr: '', loops: [], memory: null, orderDialog: 'new', foundryDraft: null, foundryErr: ''
  };
  const LAST = new WeakMap();

  /* ---------- small helpers ---------- */
  const $ = (s, r) => (r || document).querySelector(s);
  const $$ = (s, r) => Array.from((r || document).querySelectorAll(s));
  const esc = s => String(s == null ? '' : s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const enc = encodeURIComponent;
  const money = n => '$' + Number(n || 0).toFixed(2);
  const pct = p => Math.round((p || 0) * 100) + '%';
  const two = n => String(n).padStart(2, '0');
  // 24-hour HH:MM:SS (no AM/PM, so it never wraps onto a second line).
  const clock = ts => {
    if (!ts) return '';
    const d = new Date(ts * 1000);
    return two(d.getHours()) + ':' + two(d.getMinutes()) + ':' + two(d.getSeconds());
  };
  const base = () => '/api/orders/' + enc(ST.orderId);

  // Writes HTML into an element only when it changed, so buttons keep keyboard focus during the 1 s refresh.
  function put(sel, html) {
    const el = typeof sel === 'string' ? $(sel) : sel;
    if (!el) return;
    if (LAST.get(el) !== html) { LAST.set(el, html); el.innerHTML = html; }
  }

  function notice(text) {
    const n = $('#notice');
    n.textContent = text || '';
    n.hidden = !text;
  }
  const fail = e => notice(e && e.message ? e.message : String(e));

  async function api(method, path, body) {
    const init = { method, headers: {} };
    if (body !== undefined) { init.headers['Content-Type'] = 'application/json'; init.body = JSON.stringify(body); }
    const r = await fetch(path, init);
    if (!r.ok) {
      let detail = '';
      try { detail = (await r.json()).detail; } catch (e) { detail = ''; }
      const err = new Error(typeof detail === 'string' && detail ? detail : 'The factory could not do that (' + r.status + ').');
      err.status = r.status;
      throw err;
    }
    const type = r.headers.get('content-type') || '';
    return type.indexOf('json') >= 0 ? r.json() : r.text();
  }

  // A confirm dialog in plain words. Resolves true only when the person presses the confirm button.
  function ask(title, text, okLabel, asHtml) {
    return new Promise(resolve => {
      const d = $('#confirm');
      $('#confirm-title').textContent = title;
      if (asHtml) $('#confirm-text').innerHTML = text; else $('#confirm-text').textContent = text;
      $('#confirm-ok').textContent = okLabel;
      d.returnValue = '';
      const done = () => { d.removeEventListener('close', done); resolve(d.returnValue === 'ok'); };
      d.addEventListener('close', done);
      d.showModal();
      $('#confirm-cancel').focus();
    });
  }

  /* ---------- blueprint texts (hover text comes from here) ---------- */
  function statusText(s) {
    const o = (ST.bp.statuses || []).find(x => x.id === s);
    return (o && o.text) || STATUS_FALLBACK[s] || STATUS_NAME[s] || s;
  }
  function stBadge(s) {
    return `<span class="d-st d-st-${esc(s)}" title="${esc(statusText(s))}">${esc(STATUS_NAME[s] || s)}</span>`;
  }
  function rungBadge(id) {
    const r = (ST.bp.rungs || []).find(x => x.id === id);
    if (!r) return '<span class="d-muted">none</span>';
    return `<span class="rung" title="${esc(r.name + ': ' + r.text)}" aria-label="rung ${esc(r.name)}">${esc(r.badge)}</span>`;
  }
  function oracleChips(list) {
    return (list || []).map(o => {
      const x = (ST.bp.oracles || []).find(y => y.id === o);
      return `<span class="chip" title="${esc(x ? x.text : '')}">${esc(o)}</span>`;
    }).join('');
  }
  function kindChip(k) {
    const o = (ST.bp.kinds || []).find(x => x.id === k);
    return `<span class="chip" title="${esc(o ? o.text : '')}">${esc(o ? o.name : k)}</span>`;
  }
  function preview(v) {
    if (v == null) return '—';
    if (typeof v === 'object') {
      if (v.sealed) return 'sealed';
      const s = JSON.stringify(v);
      return s.length > 140 ? s.slice(0, 140) + '…' : s;
    }
    const s = String(v);
    return s.length > 140 ? s.slice(0, 140) + '…' : s;
  }
  // One entry of a page in plain words. Entries come in a few shapes (DESIGN 3.1); any other object reads as "key: value".
  function plain(e) {
    const v = e.value, cut = s => (s.length > 220 ? s.slice(0, 220) + '…' : s);
    if (e.hidden || (v && v.sealed)) return 'sealed';
    if (v == null || typeof v !== 'object' || Array.isArray(v)) return preview(v) + (e.unit ? ' ' + e.unit : '');
    if (v.case) return cut(v.from ? `The foundry's report: ${v.case}` : `A case that broke try ${v.try || '?'}: ${v.case}`);
    if (v.text) return cut(v.text + (v.count > 1 ? ` (seen ${v.count} times)` : ''));
    if (v.question) return cut(`${v.question} The council chose: ${v.choice || 'nothing'}.`);
    if (v.measured && v.estimate) {
      const n = x => `${x.key} = ${preview(x.value)}${x.unit ? ' ' + x.unit : ''}`;
      return `${n(v.estimate)} (${v.from}) was measured again as ${n(v.measured)} (${v.to}): off by ${pct(v.off)}`;
    }
    if (v.description) return cut(v.description);
    return cut(Object.keys(v).filter(k => v[k] != null && v[k] !== '' && !(Array.isArray(v[k]) && !v[k].length))
      .map(k => `${k.replace(/_/g, ' ')}: ${Array.isArray(v[k]) && v[k].every(x => typeof x !== 'object') ? v[k].join(', ') : preview(v[k])}`)
      .join(' · '));
  }
  function stageOf(id) { return (ST.spec.stages || []).find(s => s.id === id); }
  function snapTask(id) {
    if (ST.snap && ST.snap.tasks && ST.snap.tasks[id]) return ST.snap.tasks[id];
    const t = ST.spec ? ST.spec.tasks.find(x => x.id === id) : null;
    return { status: t ? t.state : 'blocked', step: '', tries: t ? t.tries : 1, progress: t ? t.progress : null, lease: t ? t.lease : null, spent_usd: 0, cap_usd: 0 };
  }
  // A loop step in the blueprint's words ("Write the test"), never our id ("testfirst").
  function stepName(id) {
    const x = ((ST.bp.loop && ST.bp.loop.steps) || []).find(y => y.id === id);
    return x ? x.name : (id || '');
  }
  // A task that posted before and is not done now is tested again, so it reads "redo".
  function redoChip(t) {
    return t && t.result_version > 0 && t.status !== 'done'
      ? '<span class="chip" title="It posted before. Something it stands on moved, so it is tested again, '
        + 'and made again if it no longer passes.">redo</span>'
      : '';
  }
  // A sentence ends with a full stop: added only when the text has none.
  const endDot = x => (/[.!?]$/.test(x) ? x : x + '.');

  /* ---------- route ---------- */
  function currentRoute() {
    const h = (location.hash || '#overview').slice(1);
    const parts = h.split('/');
    const name = VIEW_NAMES.indexOf(parts[0]) >= 0 ? parts[0] : 'overview';
    return { name, arg: parts.slice(1).join('/') };
  }
  function highlightNav(name) {
    $$('[data-nav]').forEach(a => {
      if (a.dataset.nav !== name) { a.removeAttribute('aria-current'); return; }
      a.setAttribute('aria-current', 'page');
      const nav = a.parentElement, left = a.offsetLeft - nav.offsetLeft;     // a narrow screen scrolls the tabs sideways
      if (left < nav.scrollLeft || left + a.offsetWidth > nav.scrollLeft + nav.clientWidth) nav.scrollLeft = left - 12;
    });
  }

  function onRoute() {
    const r = currentRoute();
    highlightNav(r.name);
    if (r.name === 'pages' && r.arg && ['orders', 'tests', 'library', 'requests', 'journal', 'tools'].indexOf(r.arg) >= 0) ST.page = r.arg;
    if (r.name !== ST.viewKey) {
      ST.viewKey = r.name;
      enter(r.name);
    } else if (r.name === 'pages' && ST.pageKey !== ST.page) {
      loadPages();
    }
    if (r.name === 'tasks' && r.arg) {
      if (ST.drawerId !== r.arg) openDrawer(r.arg);
    } else if (ST.drawerId) {
      closeDrawer();
    }
  }

  function enter(name) {
    const main = $('#main');
    main.scrollTop = 0;
    if (name === 'overview') return enterOverview();
    if (name === 'graph') return enterGraph();
    if (name === 'tasks') return enterTasks();
    if (name === 'pages') return enterPages();
    if (name === 'council') return enterCouncil();
    if (name === 'settings') return enterSettings();
  }

  function noOrder() {
    return '<div class="d-view"><div class="d-card"><h2 class="v-h2">No order yet</h2>'
      + '<p class="d-empty">An order is the person’s request: what chip to make, and by when. Press <b>New order</b> to fill in the order form.</p>'
      + '<div><button class="btn primary" type="button" data-act="new">New order</button></div></div></div>';
  }

  /* ---------- top bar ---------- */
  function renderTop() {
    const snap = ST.snap;
    const counts = snap ? snap.counts : null;
    put('#counts', counts ? STATUS_ORDER_LIST().map(k =>
      `<span title="${esc(statusText(k))}"><b>${counts[k] || 0}</b>${esc(STATUS_NAME[k])}</span>`).join('<span aria-hidden="true">·</span>') : '');
    const sp = $('#startpause');
    const os = ST.order ? ST.order.status : '';
    sp.textContent = os === 'running' ? 'Pause' : (os === 'finished' ? 'Finished' : 'Start');
    sp.disabled = !ST.order || os === 'finished';
    sp.title = os === 'running' ? 'Pause: loops stop taking new tasks. Work in progress is kept.' : 'Start: loops take ready tasks from the top of the list.';
    // The badges are about the order on screen: a live order must never read "Dry run". With no order, about the next one.
    const s = (ST.order && ST.order.settings) || ST.settings;
    const mb = $('#mode-badge');
    mb.hidden = !s;
    mb.textContent = modeText(s);
    mb.title = liveAgents(s).length ? 'Live: real AI agents work on this order. They cost money and run commands on this computer.'
      : 'Dry run: the agents are simulated. No model is called.';
    const sb = $('#sandbox-badge');
    sb.hidden = !sandboxWarning(s);
    sb.title = SANDBOX_TEXT;
    // The P5 badge is for live orders only: it says which of the two family problems there is.
    const probs = s ? [checkerProblem(s), councilProblem(s)].filter(Boolean) : [];
    const p5 = $('#p5-badge');
    p5.hidden = !(probs.length && liveAgents(s).length);
    p5.title = probs.join(' ');
    const wait = snap && snap.waiting ? snap.waiting.length : 0;
    $('#needs-you').hidden = !wait;
    $('#needs-you').textContent = wait === 1 ? 'Needs you (1)' : 'Needs you (' + wait + ')';
    $('#needs-you').title = 'A person must sign or answer before the order can go on.';
  }
  // Rule P5 in plain words: the checker must come from another family than the maker; a council needs more than one.
  function checkerProblem(s) {
    return s.p5_ok === false
      ? 'The checker comes from the same model family as the maker. ' + 'Rule P5 wants another family for the checker.'
      : '';
  }
  function councilProblem(s) {
    return (s.council || []).length > 1 && s.council_families === 1
      ? 'Every council seat comes from one model family. The blueprint wants seats from different families.' : '';
  }
  // The kinds of real agents these settings use. One is enough to make an order live.
  function liveAgents(s) {
    const all = s ? [s.maker, s.checker].concat(s.council || []) : [];
    return Array.from(new Set(all.map(a => (a && a.type) || 'dryrun').filter(t => t !== 'dryrun')));
  }
  function modeText(s) {
    const live = liveAgents(s).map(t => ({ 'claude-code': 'Claude Code', command: 'another CLI' }[t] || t));
    return live.length ? 'Live: ' + live.join(' + ') : 'Dry run';
  }
  // True when live agents run without the sandbox: the setting is "off", or bubblewrap/socat are missing.
  function sandboxWarning(s) {
    const sb = ST.health && ST.health.sandbox;
    return !!sb && liveAgents(s).length > 0 && (s.sandbox === 'off' || !sb.available);
  }
  const STATUS_ORDER_LIST = () => ['done', 'active', 'ready', 'blocked', 'person'];

  function renderPicker() {
    const pick = $('#order-pick');
    const opts = ST.orders.map(o => `<option value="${esc(o.id)}"${o.id === ST.orderId ? ' selected' : ''}>${esc(o.name)} (${esc(o.status)})</option>`).join('');
    put(pick, opts || '<option value="">no orders yet</option>');
  }

  async function togglePlay() {
    const sp = $('#startpause');
    sp.disabled = true;
    try {
      if (ST.order.status === 'running') {
        await api('POST', base() + '/pause');
      } else {
        if (ST.order.live && !(await confirmLiveStart())) return;
        try { await api('POST', base() + '/start'); } catch (e) { if (e.status === 409) await api('POST', base() + '/resume'); else throw e; }
      }
      notice('');
      await loadOrderDetail();
    } catch (e) { fail(e); }
    finally { renderTop(); }
  }

  // Before a live order starts: what the checks found, what it may spend, and what it means.
  async function confirmLiveStart() {
    let pf = { items: [], ready: true };
    try { pf = await api('GET', '/api/preflight?order=' + enc(ST.orderId)); }
    catch (e) { pf = { items: [{ ok: false, name: 'The checks', why: e.message, fix: '' }], ready: false }; }
    const s = ST.order.settings || {};
    const items = (pf.items || []).map(i => `<li><b>${i.ok ? 'Ready' : 'Not ready'}: ${esc(i.name)}</b>${i.ok ? '' : `<br>${esc(i.why)}${i.fix ? '<br>Fix: <code>' + esc(i.fix) + '</code>' : ''}`}</li>`).join('');
    const html = `<ul class="d-list">${items || '<li>No checks to show.</li>'}</ul>
      ${startLines(s).map(x => `<p>${esc(x)}</p>`).join('')}
      <p><b>Live agents use your Claude account and run commands on this computer.</b></p>`;
    return ask('Start this live order?', html, pf.ready ? 'Start' : 'Start anyway', true);
  }

  // The Start box's lines: the loops, the approaches and the spend limits, in plain sentences (as crates/core/src/presets.rs).
  function startLines(s) {
    const turn = s.approaches_in_turn && s.approaches > 1 ? ', one after another' : '';
    const lines = [`Loops working at once: ${s.pool_size}. Approaches each try makes: ${s.approaches}${turn}.`];
    if (s.pool_size < ST.bp.pool.loops.length || s.approaches < BLUEPRINT_APPROACHES) lines.push(FEWER_NOTE);
    const limit = s.order_cap_usd > 0 ? money(s.order_cap_usd) : 'no limit (none is set)';
    lines.push(`Each task run may spend ${money(s.cap_usd)}. The whole order may spend ${limit}.`);
    return lines;
  }

  /* ---------- loading ---------- */
  async function loadOrders() {
    ST.orders = await api('GET', '/api/orders');
    renderPicker();
  }

  async function loadOrderDetail() {
    if (!ST.orderId) return;
    const id = ST.orderId;
    const order = await api('GET', '/api/orders/' + enc(id));
    if (id !== ST.orderId) return;
    ST.order = order;
  }

  async function loadLoops() {
    try { ST.loops = await api('GET', '/api/loops'); } catch (e) { /* keep the last list */ }
    try { ST.memory = await api('GET', '/api/memory'); } catch (e) { ST.memory = null; }   // an older server: no card
  }

  async function loadSpec() {
    const id = ST.orderId;
    const spec = await api('GET', base() + '/spec');
    if (id === ST.orderId) ST.spec = spec;
  }

  async function selectOrder(id) {
    if (ST.orderId !== (id || null)) { ST.foundryDraft = null; ST.foundryErr = ''; }   // typed for the other order
    ST.orderId = id || null;
    try { if (id) localStorage.setItem('acf-order', id); } catch (e) { /* private mode: fine */ }
    ST.snap = null; ST.spec = null; ST.order = null; ST.events = []; ST.lastEvent = 0; ST.drawerSig = '';
    closeDrawer();
    renderPicker();   // the dropdown must show the order now chosen (a new order is picked right after it is placed)
    if (!id) { renderTop(); ST.viewKey = ''; onRoute(); return; }
    try {
      await Promise.all([loadOrderDetail(), loadSpec(), loadSnapshot(), loadLoops()]);
      await loadSettingsAndHealthOnce();
      renderTop();
      ST.viewKey = '';
      onRoute();
    } catch (e) { fail(e); }
  }

  async function loadSnapshot() {
    const id = ST.orderId;
    const snap = await api('GET', base() + '/snapshot?after=' + ST.lastEvent);
    if (id !== ST.orderId) return;
    ST.snap = snap;
    ST.lastEvent = Math.max(ST.lastEvent, snap.last_event || 0);
    const seen = new Set(ST.events.map(e => e.id));
    (snap.events || []).forEach(e => { if (!seen.has(e.id)) { ST.events.push(e); seen.add(e.id); } });
    if (ST.events.length > 400) ST.events = ST.events.slice(-400);
  }

  let settingsLoaded = false;
  async function loadSettingsAndHealthOnce() {
    if (settingsLoaded) return;
    settingsLoaded = true;
    try { ST.settings = await api('GET', '/api/settings'); } catch (e) { fail(e); }
    try { ST.health = await api('GET', '/api/health'); } catch (e) { ST.health = null; }
  }

  // One poll: the snapshot every second; the order detail and the spec when the task list changes.
  async function pollOnce() {
    if (!ST.orderId) return;
    const id = ST.orderId;
    const before = ST.spec ? ST.spec.tasks.length : 0;
    await loadSnapshot();
    if (id !== ST.orderId) return;
    ST.tick += 1;
    if (ST.snap && Object.keys(ST.snap.tasks || {}).length !== before) {
      await Promise.all([loadSpec(), loadOrderDetail()]);
    } else if (ST.tick % 5 === 0) {
      await Promise.all([loadOrderDetail(), loadLoops()]);
    }
    if (ST.tick % 10 === 0) {
      await loadOrders();
      try { ST.settings = await api('GET', '/api/settings'); } catch (e) { /* the next poll tries again */ }
    }
    if (ST.pollErr) { ST.pollErr = false; notice(''); }
    renderTop();
    updateView();
  }

  async function loop() {
    if (document.visibilityState === 'visible') {
      try { await pollOnce(); }
      catch (e) {
        if (!ST.pollErr) notice('The factory is not answering. This page keeps trying every second. If you closed it, start it again with ./run.sh in the project folder.');
        ST.pollErr = true;
      }
    }
    setTimeout(loop, POLL_MS);
  }

  // Updates what is on screen without rebuilding its controls.
  function updateView() {
    const r = currentRoute();
    if (!ST.snap || !ST.spec) return;
    if (r.name === 'overview') updateOverview();
    if (r.name === 'tasks') updateTaskRows();
    if (r.name === 'council' && ST.tick % 5 === 0) loadCouncil();
    if (r.name === 'pages' && ST.page === 'tests' && ST.tick % 5 === 0) loadRungs();
    if (ST.drawerId) {
      const t = ST.snap.tasks[ST.drawerId];
      const sig = t ? [t.status, t.step, t.tries, t.lease].join('|') : '';
      if (sig !== ST.drawerSig) loadDrawer(ST.drawerId);
    }
  }

  /* ---------- overview ---------- */
  function enterOverview() {
    if (!ST.orderId) { $('#main').innerHTML = noOrder(); return; }
    $('#main').innerHTML = `
      <div class="d-view">
        <div class="d-head">
          <p class="eyebrow">Overview</p>
          <h1 class="v-title" id="ov-title"></h1>
          <p class="lede">What the factory is doing for this order, on one screen. Counts and bars move every second.</p>
        </div>
        <div id="ov-banner"></div>
        <div class="d-two">
          <div class="d-stack">
            <section class="d-card" aria-labelledby="h-order"><h2 class="d-label" id="h-order">The order</h2><div id="ov-order"></div></section>
            <section class="d-card" aria-labelledby="h-stages"><h2 class="d-label" id="h-stages">Stages</h2><div id="ov-stages"></div></section>
            <section class="d-card" aria-labelledby="h-loops"><h2 class="d-label" id="h-loops">The loops</h2><div id="ov-loops"></div></section>
            <section class="d-card" id="ov-memory-card" aria-labelledby="h-memory" hidden><h2 class="d-label" id="h-memory"
              title="The memory the agents and their programs use now, and the most they may use. A program that uses too much is stopped alone, and the agent tries a lighter way.">Memory</h2><div id="ov-memory"></div></section>
          </div>
          <div class="d-stack">
            <section class="d-card" id="ov-people-card" aria-labelledby="h-people"><h2 class="d-label" id="h-people">Needs a person</h2><div class="d-people" id="ov-people"></div></section>
            <section class="d-card" aria-labelledby="h-events"><h2 class="d-label" id="h-events">Latest events</h2><div id="ov-events"></div></section>
          </div>
        </div>
      </div>`;
    updateOverview();
  }

  function updateOverview() {
    if (!ST.orderId || !ST.order || !ST.spec || !ST.snap) return;
    const o = ST.order, snap = ST.snap, form = o.form || {};
    const targets = form.targets || {};
    const total = ST.spec.tasks.length;
    const done = snap.counts.done || 0;
    $('#ov-title').textContent = o.name;
    put('#ov-banner', overBanner(snap, o));
    const statusWord = { running: 'running', paused: 'paused', parked: 'parked', finished: 'finished' }[o.status] || o.status;
    const limit = snap.order_cap_usd > 0 ? ' of ' + money(snap.order_cap_usd) : '';
    const agents = o.settings ? [o.settings.maker, o.settings.checker] : [];
    const onClaude = !!o.live && agents.some(a => a && a.type === 'claude-code');
    put('#ov-order', `<dl class="d-kv">
      <dt title="Running: loops take tasks. Paused: nothing moves until you press Start. Parked: the council stopped it, a person may resume.">Status</dt><dd>${esc(statusWord)}</dd>
      <dt>Model</dt><dd>${esc(form.model || '—')}</dd>
      <dt>Targets</dt><dd>${esc(targets.tokens_per_s ? Number(targets.tokens_per_s).toLocaleString() + ' tokens/s' : 'no speed target')}${targets.context_len ? ', ' + esc(Number(targets.context_len).toLocaleString()) + ' tokens of context' : ''}${targets.users_per_chip ? ', ' + esc(targets.users_per_chip) + ' user(s) per chip' : ''}</dd>
      <dt title="Money the AI agents have spent on this order so far, out of its limit, if it has one.">AI agents have spent</dt><dd class="num">${esc(money(snap.spent_usd))}${esc(limit)}${onClaude ? '<br><span class="d-muted">An estimate. With a Claude plan you get no bill: it counts towards your plan\'s usage limits.</span>' : ''}</dd>
      ${form.budget_usd ? `<dt title="What making this chip may cost: masks or a shuttle seat, wafers, packaging, test and licences.">Chip budget</dt><dd class="num">${esc(money(form.budget_usd))}</dd>` : ''}
      <dt title="Tasks posted and not stale, out of all tasks in this order.">Tasks done</dt><dd class="num">${done} of ${total}</dd>
    </dl>
    ${o.status !== 'finished' ? '<div class="d-actions"><button class="btn" type="button" data-act="change" '
      + 'title="Change what the order asks for. Every task reads the change again.">Change the order</button></div>' : ''}`);
    const bars = (ST.spec.stages || []).map(s => {
      const ts = ST.spec.tasks.filter(t => t.stage === s.id);
      const dn = ts.filter(t => snapTask(t.id).status === 'done').length;
      const w = ts.length ? Math.round(100 * dn / ts.length) : 0;
      const spend = snap.live && snap.stages && snap.stages[s.id] ? stageSpend(snap.stages[s.id]) : '';
      return `<div class="d-bar-row"><span title="${esc(s.why || '')}">${esc(s.n + ' · ' + s.name)}</span>
        <div class="d-bar" role="img" aria-label="${dn} of ${ts.length} done"><i style="width:${w}%"></i></div>
        <span class="d-num">${dn} / ${ts.length}</span>${spend ? `<span class="d-num">${esc(spend)}</span>` : ''}</div>`;
    }).join('');
    put('#ov-stages', `<div class="d-bars">${bars}</div>`);
    // The loops the pool really has, plus any lease held by a loop the list does not show.
    const ids = (ST.loops || []).map(l => l.loop);
    (snap.leases || []).forEach(x => { if (x.loop && ids.indexOf(x.loop) < 0) ids.push(x.loop); });
    ids.sort();
    const idleWord = o.status === 'running' ? 'idle, waiting for a ready task' : `idle: this order is ${o.status}`;
    // Idle loops in a row are identical, so they collapse into one line: "loop-01 … loop-10: idle, waiting for a ready task".
    const rowsL = [];
    let idleRun = null;
    ids.forEach(l => {
      const x = (snap.leases || []).find(z => z.loop === l);
      if (!x) {
        if (!idleRun) { idleRun = []; rowsL.push({ idle: idleRun }); }
        idleRun.push(l);
        return;
      }
      idleRun = null;
      rowsL.push({ lease: x, loop: l });
    });
    const rows = rowsL.map(r => {
      if (r.idle) {
        const a = r.idle[0], b = r.idle[r.idle.length - 1];
        if (a === b) return `<li><span class="d-loop-id">${esc(a)}</span><span class="d-muted">${esc(idleWord)}</span><span></span></li>`;
        return `<li class="d-loop-run"><span class="d-loop-id">${esc(a)} … ${esc(b)}:</span> <span class="d-muted">${esc(idleWord)}</span></li>`;
      }
      const x = r.lease;
      // The foundry holds its task on its own lease (not on a loop): it reads as the foundry, waiting for its answer.
      const outside = x.loop === 'foundry';
      const step = outside ? 'waiting for its answer' : (stepName(x.step) || 'working');
      return `<li><span class="d-loop-id">${esc(outside ? 'the foundry' : r.loop)}</span>
        <span class="d-loop-task"><button type="button" data-act="open" data-id="${esc(x.task)}">${esc(x.task)}</button>${redoChip(snapTask(x.task))}
        <span class="d-muted"> · ${esc(step)}</span></span>
        <span class="d-bar" role="img" aria-label="${pct(x.progress)} done"><i style="width:${pct(x.progress)}"></i></span></li>`;
    }).join('') || '<li class="d-empty">No loops are listed yet. Start the order to put them to work.</li>';
    put('#ov-loops', `<ul class="d-loops">${rows}</ul>`);
    const mem = memoryHTML(ST.memory, !!o.live);
    $('#ov-memory-card').hidden = !mem;
    put('#ov-memory', mem);
    put('#ov-people', peopleHTML());
    const ev = ST.events.slice(-15).reverse();
    put('#ov-events', ev.length
      ? `<ol class="d-events" aria-label="Latest events, newest first">${ev.map(e => `<li><time>${clock(e.ts)}</time><span>${esc(e.message)}</span></li>`).join('')}</ol>`
      : '<p class="d-empty">Nothing has happened yet.</p>');
  }

  // What a stage has spent: "$1.20 of $40" with a cap, "$1.20" without one.
  function stageSpend(x) {
    return x.cap != null ? `${money(x.spent)} of $${Number(x.cap.toFixed(2))}` : money(x.spent);
  }

  /* ---------- memory (GET /api/memory) ---------- */
  const gb = x => Number(x || 0).toFixed(1);
  // What a running program uses is never nothing, so "0.0" would look wrong.
  const gbUsed = x => (gb(x) === '0.0' ? 'under 0.1' : gb(x));
  // A task's name when the label is a task id; any other label (a loop, a test) is shown as it is.
  function taskLabel(label) {
    const t = ST.spec ? (ST.spec.tasks || []).find(x => x.id === label) : null;
    return t ? t.name : String(label);
  }
  // The memory card on Overview. Empty when there is nothing to say: no card, an older server, a dry run.
  function memoryHTML(m, live) {
    if (!m || m.mode === 'off' || !live) return '';
    const parts = [];
    const share = m.total_gb > 0 ? Math.min(100, Math.round(100 * m.used_gb / m.total_gb)) : 0;
    parts.push(`<p>${esc(`Agents use ${(m.running || []).length ? gbUsed(m.used_gb) : gb(m.used_gb)} of ${gb(m.total_gb)} GB. Each agent may use up to ${gb(m.per_agent_gb)} GB.`)}</p>
        <div class="d-bar" role="img" aria-label="${share}% of the memory for agents in use"><i style="width:${share}%"></i></div>`);
    if (m.mode === 'watching') {
      parts.push('<p class="d-muted">This computer cannot limit a program\'s memory by itself, so the factory watches the programs and stops one that takes too much.</p>');
    }
    const running = m.running || [];
    parts.push(running.length
      ? `<ul class="d-mem">${running.map(r => `<li><span>${esc(taskLabel(r.label))}</span>
          <span class="d-muted">${esc(`${gbUsed(r.used_gb)} GB now, ${gbUsed(r.peak_gb)} GB at most so far`)}</span></li>`).join('')}</ul>`
      : '<p class="d-empty">No agent is running.</p>');
    if (m.disk_low) {
      parts.push(`<p class="d-notice-inline">${esc(`Only ${gb(m.disk_free_gb)} GB of disk space is left. Live orders start no new task. Free some space, and they go on by themselves.`)}</p>`);
    }
    if ((m.waiting || []).length) {
      const names = [...new Set(m.waiting.map(taskLabel))];   // the seats of one council wait under one name
      parts.push(`<p>${esc(`Waiting for free memory: ${names.join(', ')}. ${names.length === 1 ? 'It starts by itself.' : 'They start by themselves.'}`)}</p>`);
    }
    const n = m.stopped || 0;
    if (n > 0) {
      const last = m.last_stopped;
      const who = last ? ` (${taskLabel(last.label)}, ${hhmm(last.at)})` : '';
      const head = n === 1 ? '1 program was stopped because it used' : `${n} programs were stopped because they used`;
      parts.push(`<p>${esc(`${head} too much memory${who}. The agent carries on and tries a lighter way.`)}</p>`);
    }
    return parts.join('');
  }

  // The banners on Overview: finished, parked (with the reason and a Resume button) and waiting on a hold.
  // A wait can end on another day (a weekly usage limit), so the day is shown when it is not today.
  function hhmm(ts) {
    if (!ts) return '';
    const d = new Date(ts * 1000);
    const day = d.toDateString() === new Date().toDateString() ? ''
      : d.toLocaleDateString(undefined, { weekday: 'short', day: 'numeric', month: 'short' }) + ', ';
    return day + two(d.getHours()) + ':' + two(d.getMinutes());
  }
  function overBanner(snap, o) {
    const parts = [];
    if (snap.finished) {
      // Only a live order has signed files: a dry run's files are placeholders, so no link is offered for them.
      parts.push(`<div class="d-banner" role="status"><b>Finished.</b> ${esc(snap.finish_text || '')}
        ${snap.live ? `<a href="${base()}/bundle" download>Download the signed files</a>` : ''}</div>`);
    }
    if (o.status === 'parked') {
      parts.push(`<div class="d-banner d-banner-warn" role="status"><p><b>Parked.</b> ${esc(o.note || 'A person must look at this order.')}</p>
        <div class="d-person-act"><button class="btn person" type="button" data-act="resume">Resume</button></div></div>`);
    }
    if (o.status === 'paused' && o.note) {
      parts.push(`<div class="d-banner d-banner-warn" role="status"><p><b>Paused.</b> ${esc(o.note)}</p></div>`);
    }
    if (snap.hold) {
      parts.push(`<div class="d-banner d-banner-warn" role="status"><p><b>Waiting:</b> ${esc(snap.hold.reason)} Goes on at ${esc(hhmm(snap.hold.until))}.</p>
        <div class="d-person-act"><button class="btn" type="button" data-act="retry">Try now</button></div></div>`);
    }
    return parts.join('');
  }

  // A signature and the foundry step cannot be taken back, so they wait until every task before them stops changing.
  // Said only once their own locks are open: before that, "blocked" already says it.
  function waitsText(id) {
    const t = ST.spec.tasks.find(x => x.id === id) || {};
    const of = n => (ST.snap.tasks || {})[n] || {};
    const list = of(id).waits_for || [];
    if (!list.length || !(t.needs || []).every(n => of(n).result_version > 0)) return '';
    const more = list.length - 3;
    return `${id} waits: ${list.slice(0, 3).join(', ')}${more > 0 ? ` and ${more} more` : ''} ${list.length === 1 ? 'is' : 'are'} being redone, and what it covers may still change.`;
  }

  // Who reopened a task and why, newest last. A new post or signature settles it.
  function reopenedHTML(list) {
    return (list || []).map(r => `<p class="d-notice-inline">${r.ruler
      ? `The council changed the ruler ${esc(r.ruler)}, so this result is tested again.`
      : `<b>Reopened by ${esc(r.by)}.</b> ${esc([r.question, r.choice ? `The council chose: ${r.choice}` : '', r.argument].filter(Boolean)
          .map(x => /[.!?]$/.test(x) ? x : x + '.').join(' '))}`}</p>`).join('');
  }

  function peopleHTML() {
    const waiting = ST.snap.waiting || [];
    const note = ST.personErr ? `<p class="d-notice-inline" role="alert">${esc(ST.personErr)}</p>` : '';
    const held = ST.spec.tasks.filter(t => t.kind === 'person' || t.kind === 'outside').map(t => waitsText(t.id)).filter(Boolean)
      .map(text => `<p class="d-muted">${esc(text)}</p>`).join('');
    if (!waiting.length) return note + '<p class="d-empty">Nobody needs to sign right now.</p>' + held;
    return note + held + waiting.map(w => {
      if (w.kind === 'foundry') {
        const dr = ST.foundryDraft || {};
        return `<div class="d-person"><p><b>${esc(w.task)}</b>: ${esc(w.label)}</p>
          <ol class="d-steps">
            <li><a href="${base()}/bundle" download>Download the files</a>.</li>
            <li>Upload them to the foundry or the shuttle yourself: the factory sends nothing.</li>
            <li>Record the answer here.</li>
          </ol>
          <div class="d-foundry">
          ${ST.foundryErr ? `<p class="d-notice-inline" role="alert">${esc(ST.foundryErr)}</p>` : ''}
          <label class="field"><span>Report from the foundry (plain words)</span><textarea id="fd-report" rows="3">${esc(dr.report || '')}</textarea></label>
          <label class="field"><span>Checksums the foundry shows (SHA-256, one per file)</span><textarea id="fd-sums" rows="3">${esc(dr.checksums || '')}</textarea></label>
          <label class="d-check"><input type="checkbox" id="fd-none"${dr.none_shown ? ' checked' : ''}> The foundry shows no checksums</label>
          <div class="d-person-act">
            <button class="btn person" type="button" data-act="foundry" data-ok="1">The foundry accepted the files</button>
            <button class="btn" type="button" data-act="foundry" data-ok="0">The foundry rejected the files</button>
          </div></div></div>`;
      }
      const after = SIGN_AFTER[w.task] || '';
      return `<div class="d-person"><p><b>${esc(w.task)}</b> is waiting for a signature.</p>
        <p class="d-muted">${esc(after || (ST.spec.tasks.find(t => t.id === w.task) || {}).makes || '')}</p>
        ${reopenedHTML((ST.snap.tasks[w.task] || {}).reopened)}
        <div class="d-person-act"><button class="btn person" type="button" data-act="sign" data-id="${esc(w.task)}" title="Opens a confirm box that says what is signed">${esc(w.label)}</button></div></div>`;
    }).join('');
  }

  function coversHTML(list) {
    if (!list || !list.length) return '<p class="d-empty">Nothing is signed here yet.</p>';
    return list.map(c => {
      const nums = (c.numbers || []).slice(0, 8).map(n => `<li><span class="mono">${esc(n.name)}</span> ${esc(preview(n.value))}${n.unit ? ' ' + esc(n.unit) : ''}</li>`).join('');
      const files = (c.files || []).map(f => `<li><span class="mono">${esc(f.name)}</span> <span class="mono d-muted">${esc(String(f.sha256 || '').slice(0, 12))}</span></li>`).join('');
      const d = c.decision;
      const said = d ? `<p>${esc(['The council chose: ' + endDot(d.choice || 'nothing'), d.argument ? endDot(d.argument) : ''].filter(Boolean).join(' '))}</p>`
        + (d.tripwire ? `<p class="d-muted">${esc('Watch for: ' + endDot(d.tripwire))}</p>` : '') : '';
      return `<section class="d-card"><h4 class="d-label">${esc(c.name || c.task)}${c.version != null ? ' · version ' + esc(c.version) : ''}</h4>
        ${c.summary ? `<p>${esc(c.summary)}</p>` : ''}
        ${said}
        ${nums ? `<h5 class="d-label">Main numbers</h5><ul class="d-list">${nums}</ul>` : ''}
        ${files ? `<h5 class="d-label">Files</h5><ul class="d-list">${files}</ul>` : '<p class="d-muted">No files.</p>'}</section>`;
    }).join('');
  }

  // The versions the dialog shows, as {task: version}. The signature sends them back so the server can check them.
  function coversVersions(list) {
    const out = {};
    for (const c of list || []) out[c.task] = c.version;
    return out;
  }

  // How many council decisions each task had, so that a newer decision than the one shown stops the signature.
  function coversDecisions(list) {
    const out = {};
    for (const c of list || []) out[c.task] = c.decisions || 0;
    return out;
  }

  let signSeen = {}, signDecisions = {};

  // Show what a signature would cover now, and remember the versions shown (DESIGN 5.5 P).
  async function loadCovers(id) {
    const dlg = $('#sign-dialog');
    try {
      const covers = await api('GET', base() + '/covers/' + enc(id));
      if (dlg.dataset.task === id) { signSeen = coversVersions(covers); signDecisions = coversDecisions(covers); put('#sign-what', coversHTML(covers)); }
    } catch (e) {
      if (dlg.dataset.task !== id) return;
      signSeen = null;
      put('#sign-what', `<p class="d-notice-inline">${esc(e.message)}</p>`);
    }
  }

  // One sign dialog for the dashboard and the work graph: what is signed, the name (remembered), an optional note.
  async function openSign(id) {
    const dlg = $('#sign-dialog');
    const signer = $('#sign-form [name="signer"]');
    $('#sign-title').textContent = 'Sign ' + id + '?';
    put('#sign-what', '<p class="d-empty">Loading what is signed…</p>');
    $('#sign-error').hidden = true;
    signer.value = '';
    try { signer.value = localStorage.getItem('acf-signer') || ''; } catch (e) { /* private mode: fine */ }
    $('#sign-form [name="note"]').value = '';
    dlg.dataset.task = id;
    if (!dlg.open) dlg.showModal();
    signSeen = null;
    await loadCovers(id);
    if (!signer.value) signer.focus();
  }

  async function submitSign() {
    const f = $('#sign-form'), dlg = $('#sign-dialog'), id = dlg.dataset.task;
    const err = $('#sign-error');
    const signer = f.elements.signer.value.trim();
    if (!signer) { err.textContent = 'Type your name to sign.'; err.hidden = false; f.elements.signer.focus(); return; }
    if (signSeen === null) {
      err.textContent = 'What is signed did not load. Wait for it to load, then sign.'; err.hidden = false; return;
    }
    try {
      const body = { signer, note: f.elements.note.value.trim(), covers: signSeen, decisions: signDecisions };
      await api('POST', base() + '/sign/' + enc(id), body);
      try { localStorage.setItem('acf-signer', signer); } catch (e) { /* private mode: fine */ }
      dlg.close();
      notice(''); ST.personErr = '';
      await pollOnce();
    } catch (e) {
      err.textContent = e.message; err.hidden = false;
      // A need was posted again: show the new content, keep the name and the note, and let the person sign again.
      if (e.status === 409 && dlg.dataset.task === id) await loadCovers(id);
    }
  }


  async function signTask(id) {
    await openSign(id);
  }

  async function orderAction(path) {
    try {
      await api('POST', base() + path);
      notice(''); ST.personErr = '';
      await pollOnce();
    } catch (e) { ST.personErr = e.message; updateOverview(); }
  }

  // What the foundry form holds now. A refused answer keeps it, so nothing typed is lost.
  function readFoundryDraft() {
    return {
      report: ($('#fd-report') || {}).value || '',
      checksums: ($('#fd-sums') || {}).value || '',
      none_shown: !!($('#fd-none') || {}).checked
    };
  }

  async function foundryAnswer(accepted) {
    const draft = readFoundryDraft();
    const words = accepted ? 'accepted the files for mask making' : 'rejected the files';
    const ok = await ask('Record the foundry’s answer?', `This records that the foundry ${words}. ${accepted ? 'Its acceptance ends the order.' : 'The report reopens finish-gdsii as a new test.'}`, 'Record it');
    if (!ok) return;
    try {
      await api('POST', base() + '/foundry', {
        accepted, report: draft.report, checksums: draft.checksums.trim() ? draft.checksums : null, none_shown: draft.none_shown
      });
      ST.foundryDraft = null; ST.foundryErr = '';
      notice(''); ST.personErr = '';
      await pollOnce();
    } catch (e) { ST.foundryDraft = draft; ST.foundryErr = e.message; updateOverview(); }
  }

  /* ---------- work graph (an iframe of the live graph) ---------- */
  function enterGraph() {
    if (!ST.orderId) { $('#main').innerHTML = noOrder(); return; }
    $('#main').innerHTML = `
      <div class="d-view">
        <div class="d-head">
          <p class="eyebrow">Work graph</p>
          <p class="lede">Each pill is one task. A lock means it waits for another task’s result. Hover a task to see its links. Click it, then <b>Open details</b>, to open its record here.</p>
        </div>
        <iframe class="d-frame" id="graph-frame" title="Work graph for this order" src="/live/graph.html?order=${enc(ST.orderId)}"></iframe>
      </div>`;
  }

  /* ---------- tasks ---------- */
  function enterTasks() {
    if (!ST.orderId || !ST.spec) { $('#main').innerHTML = noOrder(); return; }
    const f = ST.filters;
    const stages = (ST.spec.stages || []).map(s => `<option value="${esc(s.id)}"${f.stage === s.id ? ' selected' : ''}>${esc(s.n + ' · ' + s.name)}</option>`).join('');
    const kinds = (ST.bp.kinds || []).map(k => `<option value="${esc(k.id)}"${f.kind === k.id ? ' selected' : ''}>${esc(k.name)}</option>`).join('');
    const sts = STATUS_ORDER_LIST().map(s => `<option value="${s}"${f.status === s ? ' selected' : ''}>${esc(STATUS_NAME[s])}</option>`).join('');
    $('#main').innerHTML = `
      <div class="d-view">
        <div class="d-head">
          <p class="eyebrow">Tasks</p>
          <h1 class="v-title">Every task in this order</h1>
          <p class="lede">Click a task to read its record: the loop steps it is on, its tries, the numbers it posted and its tests. Hidden tests show as sealed.</p>
        </div>
        <form class="d-filters" role="search" onsubmit="return false">
          <label class="field d-search"><span>Search</span><input type="search" id="t-q" value="${esc(f.q)}" placeholder="id, name or request, e.g. Q-22" autocomplete="off" data-filter="q"></label>
          <label class="field"><span>Status</span><select data-filter="status"><option value="">any</option>${sts}</select></label>
          <label class="field"><span>Stage</span><select data-filter="stage"><option value="">any</option>${stages}</select></label>
          <label class="field"><span>Kind</span><select data-filter="kind"><option value="">any</option>${kinds}</select></label>
          <span class="d-count" id="t-count" aria-live="polite"></span>
        </form>
        <div class="d-scroll">
          <table class="d-table">
            <caption class="sr-only">Tasks of this order</caption>
            <thead><tr><th scope="col">Task</th><th scope="col">Name</th><th scope="col">Stage</th><th scope="col">Status</th><th scope="col">Step</th><th scope="col">Tries</th><th scope="col">Rung</th><th scope="col">Spent / cap</th></tr></thead>
            <tbody id="t-body"></tbody>
          </table>
        </div>
      </div>`;
    updateTaskRows();
  }

  function updateTaskRows() {
    if (!ST.spec || !$('#t-body')) return;
    const f = ST.filters, q = f.q.toLowerCase();
    let shown = 0;
    const rows = ST.spec.tasks.filter(t => {
      const s = snapTask(t.id);
      const ok = (!f.status || s.status === f.status) && (!f.stage || t.stage === f.stage) && (!f.kind || t.kind === f.kind)
        && (!q || [t.id, t.name, ...(t.req || [])].some(x => String(x).toLowerCase().indexOf(q) >= 0));
      return ok;
    }).map(t => {
      shown += 1;
      const s = snapTask(t.id);
      const st = stageOf(t.stage);
      const cap = s.cap_usd ? ' / ' + money(s.cap_usd) : '';
      return `<tr>
        <td class="d-id"><button type="button" data-act="open" data-id="${esc(t.id)}">${esc(t.id)}</button></td>
        <td>${esc(t.name)}</td>
        <td>${esc(st ? st.n + ' ' + st.name : t.stage)}</td>
        <td>${stBadge(s.status)} ${redoChip(s)}</td>
        <td>${esc(stepName(s.step) || '—')}</td>
        <td class="num">${esc(s.tries || 1)}</td>
        <td>${rungBadge(t.rung)}</td>
        <td class="num">${money(s.spent_usd)}${cap}</td></tr>`;
    }).join('');
    put('#t-body', rows || '<tr><td colspan="8" class="d-empty">No task matches these filters.</td></tr>');
    put('#t-count', `${shown} of ${ST.spec.tasks.length} tasks`);
  }

  /* ---------- task drawer ---------- */
  function openDrawer(id) {
    ST.drawerId = id;
    $('#drawer').hidden = false;
    $('#drawer-title').textContent = id;
    put('#drawer-body', '<p class="d-empty">Loading the record…</p>');
    loadDrawer(id, true);
    $('#drawer-title').focus();
  }

  function closeDrawer() {
    ST.drawerId = null;
    ST.drawerSig = '';
    $('#drawer').hidden = true;
  }

  async function loadDrawer(id, focusAfter) {
    try {
      const d = await api('GET', base() + '/tasks/' + enc(id));
      if (ST.drawerId !== id) return;
      const t = ST.snap.tasks[id];
      ST.drawerSig = t ? [t.status, t.step, t.tries, t.lease].join('|') : '';
      renderDrawer(id, d);
    } catch (e) {
      if (ST.drawerId === id) put('#drawer-body', `<p class="d-notice-inline">${esc(e.message)}</p>`);
    }
  }

  const LOOP_ORDER = () => (ST.bp.loop && ST.bp.loop.steps ? ST.bp.loop.steps.map(s => s.id) : []);
  const STEP_FOR_STATUS = { done: 'unlock', ready: 'ready', blocked: 'locked', person: 'sign' };

  function isArtifacts(e) { return e.key === 'artifacts' || /(^|\/)artifacts$/.test(e.key); }

  // The files of an entry: {files: [{name, path, bytes, sha256}]}. A file with a path is posted and can be opened.
  function filesOf(value) {
    const list = value && !value.sealed && Array.isArray(value.files) ? value.files : [];
    return list.filter(f => f && typeof f === 'object' && f.path);
  }
  function sizeText(n) { return n < 1000 ? n + ' bytes' : n < 1e6 ? (n / 1000).toFixed(1) + ' kB' : (n / 1e6).toFixed(1) + ' MB'; }

  // Posted files lie under the order's pages folder; the files route takes the path without "pages/".
  function fileLinks(oid, value) {
    return filesOf(value).map(f => {
      const rel = String(f.path).replace(/^pages\//, '').split('/').map(enc).join('/');
      return `<li><a href="/api/orders/${enc(oid)}/files/${rel}" download>${esc(f.name || f.path)}</a>${
        f.bytes == null ? '' : ` <span class="d-muted">${esc(sizeText(f.bytes))}</span>`}</li>`;
    }).join('');
  }

  // What an agent did, line by line. A checker's log stays sealed: it holds the hidden test. A recheck and the foundry have no agent.
  function attemptLog(a, id) {
    if (a.role === 'checker') return '<span class="d-sealed" title="The checker\'s log holds the hidden test.">sealed</span>';
    if (a.role === 'recheck' || a.role === 'foundry') return '';
    return `<button class="btn" type="button" data-act="transcript" data-aid="${esc(a.id)}" data-tid="${esc(id)}" title="The last lines of what this agent did">Log</button>`;
  }

  function renderDrawer(id, d) {
    const t = ST.spec.tasks.find(x => x.id === id) || d.def;
    const s = snapTask(id);
    const cur = s.status === 'active' ? s.step : STEP_FOR_STATUS[s.status];
    const steps = LOOP_ORDER();
    const at = steps.indexOf(cur);
    const strip = steps.length ? `<div class="d-strip" aria-label="Loop steps, current step marked">${
      (ST.bp.loop.steps || []).map((x, i) => `<span class="${i === at ? 'on' : (at >= 0 && i < at ? 'past' : '')}" title="${esc(x.text || '')}"${i === at ? ' aria-current="step"' : ''}>${esc(x.name)}</span>`).join('')}</div>`
      : '';
    const links = arr => arr && arr.length
      ? `<div class="d-chips">${arr.map(x => `<button type="button" class="chip" data-act="open" data-id="${esc(x)}">${esc(x)}</button>`).join('')}</div>`
      : '<p class="d-muted">none</p>';
    const stg = stageOf(t.stage);
    const lease = s.status === 'active' ? `<p>On loop <span class="mono">${esc(s.lease)}</span>, ${esc(stepName(s.step))}, try ${esc(s.tries)}, ${pct(s.progress)} done.</p>` : '';
    const sign = t.sign && s.status === 'person'
      ? `<div class="d-person-act"><button class="btn person" type="button" data-act="sign" data-id="${esc(id)}">${esc(t.sign)}</button></div>` : '';
    const attempts = (d.attempts || []).length
      ? `<table class="d-table d-att"><thead><tr><th scope="col">Try</th><th scope="col">Role</th><th scope="col">Result</th><th scope="col">Cost</th><th scope="col">What happened</th><th scope="col"><span class="sr-only">Transcript</span></th></tr></thead><tbody>${
        d.attempts.map(a => `<tr><td class="num d-nw">${esc(a.try_n)}</td><td>${esc(ROLE_NAME[a.role] || a.role)}</td><td class="d-nw">${esc(a.outcome)}</td><td class="num d-nw">${money(a.cost_usd)}</td><td class="d-sum">${esc(a.summary)}</td>
          <td class="d-nw">${attemptLog(a, id)}</td></tr>`).join('')}</tbody></table>`
      : '<p class="d-muted">No tries yet.</p>';

    // Beside its numbers, a task's page holds <task>/summary, <task>/notes = {number name: note} and <task>/artifacts.
    const tests = d.tests || [];
    const own = name => (d.entries || []).find(e => e.key === id + '/' + name);
    const notes = (own('notes') || {}).value || {};
    const summary = (own('summary') || {}).value || '';
    const numName = key => (key.indexOf(id + '/') === 0 ? key.slice(id.length + 1) : key);
    const isTest = key => /\/(open|hidden|(case|decision)\/\d+)$/.test(key);
    const numbers = (d.entries || []).filter(e => !isArtifacts(e) && !isTest(e.key) && ['summary', 'notes'].indexOf(numName(e.key)) < 0);
    const entries = numbers.length
      ? `<ul class="d-list">${numbers.map(e => {
          const note = notes[numName(e.key)] || '';
          const inputs = e.inputs || [];
          const built = inputs.length
            ? `<details><summary>built on ${inputs.length} ${inputs.length === 1 ? 'entry' : 'entries'}</summary><ul class="d-list">${inputs.map(i => `<li><span class="mono">${esc(i.key)}</span> version ${esc(i.version)}</li>`).join('')}</ul></details>`
            : '';
          return `<li><span class="mono">${esc(numName(e.key))}</span> ${e.rung ? rungBadge(e.rung) : ''} <span class="d-val">${esc(plain(e))}</span>${note ? `<br><span class="d-muted">${esc(note)}</span>` : ''}${built}</li>`;
        }).join('')}</ul>`
      : '<p class="d-muted">Nothing posted yet.</p>';
    const artList = (d.entries || []).filter(isArtifacts).map(e => fileLinks(ST.orderId, e.value)).join('');
    const files = artList ? `<ul class="d-list">${artList}</ul>` : '<p class="d-muted">No files yet.</p>';
    const shownTests = tests.filter(x => isTest(x.key) && x.key.indexOf('/decision/') < 0);
    const testsHTML = shownTests.map(x => {
      const hidden = x.hidden || (x.value && x.value.sealed);
      const shown = hidden ? '<span class="d-sealed">sealed: the hidden part is never shown to the maker</span>' : esc(plain(x));
      return `<li><span class="mono">${esc(x.key)}</span><br>${shown}</li>`;
    }).join('');
    const journal = (d.journal || []).map(j => `<li>${esc(plain(j))}</li>`).join('');
    const decisions = tests.filter(x => x.key.indexOf(id + '/decision/') === 0).map(x => {
      const v = x.value || {};
      return `<li>${esc(v.question || 'A decision')} <b>${esc(v.choice || '')}</b>${v.argument ? '<br>' + esc(v.argument) : ''}${v.tripwire ? `<br><span class="d-muted">Tripwire, watch for this: ${esc(v.tripwire)}</span>` : ''}</li>`;
    });
    const council = (d.council || []).map(c => `<li>${esc(c.question || (c.record && c.record.question) || 'A council question')} <b>${esc(c.choice || (c.record && c.record.choice) || '')}</b>${c.tripwire ? `<br><span class="d-muted">Tripwire, watch for this: ${esc(c.tripwire)}</span>` : ''}</li>`);
    const decHTML = decisions.concat(council).join('');
    const html = `
      <div class="d-stack">
        <div class="d-chips">${stBadge(s.status)} ${redoChip(s)} ${kindChip(t.kind)} ${rungBadge(t.rung)}</div>
        <p class="d-muted">${esc(stg ? 'Stage ' + stg.n + ' ' + stg.name : '')} · ${esc(t.lane || '')}</p>
        <h3 class="v-h3">${esc(t.name)}</h3>
        ${lease}${reopenedHTML(s.reopened)}${sign}
        ${summary ? `<section class="d-card"><h4 class="d-label">What it made</h4><p>${esc(summary)}</p></section>` : ''}
        <p>Spend this run ${esc(money(s.spent_usd))}, in total ${esc(money(s.spent_total_usd))}.</p>
        <section class="d-card"><h4 class="d-label">Loop steps</h4>${strip || '<p class="d-muted">no steps listed</p>'}</section>
        <section class="d-card"><h4 class="d-label">Makes</h4><p>${esc(t.makes || '—')}</p></section>
        <section class="d-card"><h4 class="d-label">Its test, inside the loop</h4><p>${esc(t.test || '—')}</p>
          <div class="d-chips">${oracleChips(t.oracle)}</div></section>
        <section class="d-card"><h4 class="d-label">Needs (locks)</h4>${links(t.needs)}${waitsText(id) ? `<p class="d-muted">${esc(waitsText(id))}</p>` : ''}
          <h4 class="d-label">Uses (starts on a guess until they land)</h4>${links(t.uses)}
          <h4 class="d-label">Feeds</h4>${links(ST.spec.tasks.filter(x => (x.needs || []).indexOf(id) >= 0).map(x => x.id))}</section>
        ${t.guess ? `<section class="d-card"><h4 class="d-label">Guess</h4><p>${esc(t.guess)}</p></section>` : ''}
        ${t.redo ? `<section class="d-card"><h4 class="d-label">Redo</h4><p>${esc(t.redo)}</p></section>` : ''}
        ${t.council ? `<section class="d-card"><h4 class="d-label">When the council is asked</h4><p>${esc(t.council)}</p></section>` : ''}
        <section class="d-card"><h4 class="d-label">Attempts</h4>${attempts}<div id="drawer-tr"></div></section>
        <section class="d-card"><h4 class="d-label">Numbers posted</h4>${entries}</section>
        <section class="d-card"><h4 class="d-label">Files</h4>${files}</section>
        <section class="d-card"><h4 class="d-label">Tests</h4>${testsHTML ? `<ul class="d-list">${testsHTML}</ul>` : '<p class="d-muted">No test written yet.</p>'}</section>
        <section class="d-card"><h4 class="d-label">Journal: cases that broke a try</h4>${journal ? `<ul class="d-list">${journal}</ul>` : '<p class="d-muted">No failed tries.</p>'}</section>
        <section class="d-card"><h4 class="d-label">Council decisions</h4>${decHTML ? `<ul class="d-list">${decHTML}</ul>` : '<p class="d-muted">The council has not decided anything here.</p>'}</section>
      </div>`;
    put('#drawer-body', html);
  }

  /* ---------- pages ---------- */
  function enterPages() {
    if (!ST.orderId) { $('#main').innerHTML = noOrder(); return; }
    const tabs = (ST.bp.pages || []).map(p => `<button class="btn" type="button" data-act="page" data-page="${esc(p.id)}" aria-pressed="${p.id === ST.page}" title="${esc(p.holds || '')}">${esc(p.name)}</button>`).join('');
    $('#main').innerHTML = `
      <div class="d-view">
        <div class="d-head">
          <p class="eyebrow">Pages</p>
          <h1 class="v-title">The six shared pages</h1>
          <p class="lede" id="pg-holds"></p>
        </div>
        <div class="d-tabs-sub" role="group" aria-label="Pages">${tabs}</div>
        <section class="d-card" id="pg-rungs" aria-live="polite" hidden></section>
        <form class="d-filters" role="search" onsubmit="return false">
          <label class="field d-search"><span>Search this page</span><input type="search" id="pg-q" value="${esc(ST.pageSearch)}" placeholder="a key or a value" autocomplete="off" data-filter="pagesearch"></label>
          <span class="d-count" id="pg-count" aria-live="polite"></span>
        </form>
        <div class="d-scroll"><table class="d-table">
          <caption class="sr-only">Entries on this page</caption>
          <thead><tr><th scope="col">Key</th><th scope="col">Version</th><th scope="col">Value</th><th scope="col">Rung</th><th scope="col">Author</th><th scope="col">When</th></tr></thead>
          <tbody id="pg-body"><tr><td colspan="6" class="d-empty">Loading…</td></tr></tbody></table></div>
        <section class="d-card" id="pg-hist" aria-live="polite" hidden></section>
      </div>`;
    loadPages();
  }

  async function loadPages() {
    if (!ST.orderId) return;
    ST.pageKey = ST.page;
    $$('[data-act="page"]').forEach(b => b.setAttribute('aria-pressed', String(b.dataset.page === ST.page)));
    const pg = (ST.bp.pages || []).find(p => p.id === ST.page) || {};
    put('#pg-holds', esc(pg.holds || ''));
    const hist = $('#pg-hist');
    if (hist) hist.hidden = true;
    if (ST.page === 'tests') loadRungs();
    else { const box = $('#pg-rungs'); if (box) box.hidden = true; }
    try {
      const list = await api('GET', base() + '/pages/' + enc(ST.page) + '?prefix=&versions=0');
      if (ST.pageKey !== ST.page) return;
      ST.pageEntries = list;
      renderPageRows();
    } catch (e) { fail(e); }
  }

  // How far each rung has been off: a number that measures an earlier estimate again (DESIGN §5.5 G).
  async function loadRungs() {
    const box = $('#pg-rungs');
    if (!box || !ST.orderId) return;
    try {
      const rows = await api('GET', base() + '/rungs');
      if (!rows || !rows.length) { box.hidden = true; put(box, ''); return; }
      const off = x => (x == null ? '—' : pct(x));
      box.hidden = false;
      put(box, `<h2 class="d-label">How far each rung has been off</h2>
        <p class="d-muted">A rung is how closely a number was checked: a guess, a quick model, a circuit simulation, the finished layout. When a number is measured again at a higher rung, this table shows how far off the earlier estimate was. It tells you how much to trust the estimates that are still waiting for a better check.</p>
        <div class="d-scroll"><table class="d-table"><caption class="sr-only">How far each rung has been off</caption>
        <thead><tr><th scope="col">From</th><th scope="col">To</th><th scope="col">How many</th><th scope="col">Typically off by</th><th scope="col">At worst</th></tr></thead>
        <tbody>${rows.map(r => `<tr><td>${rungBadge(r.from)}</td><td>${rungBadge(r.to)}</td><td class="num">${esc(r.count)}</td>
          <td class="num">${esc(off(r.median))}</td><td class="num">${esc(off(r.worst))}</td></tr>`).join('')}</tbody></table></div>`);
    } catch (e) { box.hidden = false; put(box, `<p class="d-notice-inline">${esc(e.message)}</p>`); }
  }

  // The tools page: each tool is a ruler (the fixed check, never built by a maker) or a maker tool, and is ready or missing.
  function valueCell(e) {
    if (e.hidden || (e.value && e.value.sealed)) return '<span class="d-sealed">sealed</span>';
    const files = fileLinks(ST.orderId, e.value);
    if (files) return `${e.value.description ? `<span class="d-val">${esc(e.value.description)}</span>` : ''}<ul class="d-files">${files}</ul>`;
    // Numbers and summaries also live on the tools page (their keys have a "/"): they are plain values.
    if (ST.page !== 'tools' || !e.value || String(e.key).indexOf('/') >= 0) return `<span class="d-val">${esc(plain(e))}</span>`;
    const v = e.value;
    const tag = v.ruler
      ? '<span class="chip" title="A ruler: a fixed check the factory trusts. No maker may change it.">ruler</span>'
      : '<span class="chip" title="A maker tool: a helper a maker task may build or change.">maker</span>';
    const ok = v.status === 'ready';
    const st = `<span class="d-st ${ok ? 'd-st-done' : 'd-st-blocked'}" title="${ok ? 'Found and checked on this computer.' : 'Built by the first task that needs it.'}">${ok ? 'ready' : 'missing'}</span>`;
    const who = [v.written_for ? `Written for ${v.written_for}` : '', v.changed_by ? `Changed by ${v.changed_by}` : '']
      .filter(Boolean).map(x => `<br><span class="d-muted">${esc(x)}</span>`).join('');
    return `${tag} ${st} <span class="d-val">${esc(v.description || '')}</span>${who}`;
  }

  function renderPageRows() {
    if (!$('#pg-body')) return;
    const q = ST.pageSearch.toLowerCase();
    const rows = ST.pageEntries.filter(e => !q || (e.key + ' ' + plain(e)).toLowerCase().indexOf(q) >= 0);
    put('#pg-count', `${rows.length} of ${ST.pageEntries.length} entries`);
    put('#pg-body', rows.map(e => `<tr>
      <td class="mono"><button class="btn" type="button" data-act="history" data-key="${esc(e.key)}" title="Show every version of this entry">${esc(e.key)}</button></td>
      <td class="num">${esc(e.version)}</td>
      <td>${valueCell(e)}</td>
      <td>${rungBadge(e.rung)}</td>
      <td class="mono">${esc(e.author)}</td>
      <td class="num d-nw">${esc(clock(e.created_at))}</td></tr>`).join('') || '<tr><td colspan="6" class="d-empty">No entries match.</td></tr>');
  }

  async function showHistory(key) {
    const hist = $('#pg-hist');
    hist.hidden = false;
    put(hist, `<h3 class="v-h3">History of <span class="mono">${esc(key)}</span></h3><p class="d-empty">Loading…</p>`);
    try {
      const rows = await api('GET', base() + '/pages/' + enc(ST.page) + '/history?key=' + enc(key));
      put(hist, `<div class="d-head"><h3 class="v-h3">History of <span class="mono">${esc(key)}</span></h3>
        <div><button class="btn" type="button" data-act="close-history">Close history</button></div></div>
        <ol class="d-list">${rows.map(r => `<li><b>Version ${esc(r.version)}</b> · by <span class="mono">${esc(r.author)}</span> · ${esc(clock(r.created_at))}<br>${valueCell(r)}</li>`).join('') || '<li>No history.</li>'}</ol>`);
    } catch (e) { put(hist, `<p class="d-notice-inline">${esc(e.message)}</p>`); }
  }

  /* ---------- council ---------- */
  function enterCouncil() {
    if (!ST.orderId) { $('#main').innerHTML = noOrder(); return; }
    const c = ST.bp.council || {};
    $('#main').innerHTML = `
      <div class="d-view">
        <div class="d-head">
          <p class="eyebrow">Council</p>
          <h1 class="v-title">Decisions the council made</h1>
          <p class="lede">${esc(c.who || '')} ${esc(c.how || '')}</p>
        </div>
        <div id="council-list" class="d-stack"></div>
      </div>`;
    loadCouncil();
  }

  function runnerUpLine(r) {
    return r.runner_up ? `<p><b>Runner-up, kept as the fallback:</b> ${esc(r.runner_up)}</p>` : '';
  }

  async function loadCouncil() {
    if (!ST.orderId) return;
    try {
      ST.council = await api('GET', base() + '/council');
      const list = ST.council.map(c => {
        const r = Object.assign({}, c, c.record || {});
        const answers = (r.answers || []).map(a => `<tr><td class="mono">${esc(a.label)}</td><td class="mono">${esc(a.seat)}</td><td>${esc(a.choice)}</td><td>${esc(a.why ? `No answer: ${a.why}` : a.argument)}</td></tr>`).join('');
        const rank = Object.keys(r.rankings || {}).map(label => `<li>The seat behind answer ${esc(label)} ranked: ${esc((r.rankings[label] || []).join(', ') || 'none')}</li>`).join('');
        const votes = (r.votes || []).map(v => `<li>Seat ${esc(v.seat)} voted for <b>${esc(v.choice)}</b></li>`).join('');
        return `<article class="d-card" aria-labelledby="c-${esc(c.id)}">
          <h3 id="c-${esc(c.id)}">${esc(r.task_id)}: ${esc(r.question || 'a question')}</h3>
          <p class="d-muted">Options: ${esc((r.options || []).join(', '))}</p>
          ${answers ? `<div class="d-scroll"><table class="d-table"><thead><tr><th scope="col">Label</th><th scope="col">Seat</th><th scope="col">Choice</th><th scope="col">Argument</th></tr></thead><tbody>${answers}</tbody></table></div>` : ''}
          <div class="d-two"><section><h4 class="d-label">Blind rankings</h4><ul class="d-list">${rank || '<li>none</li>'}</ul></section>
          <section><h4 class="d-label">Votes</h4><ul class="d-list">${votes || '<li>none</li>'}</ul></section></div>
          <p><b>Decision: ${esc(r.choice || 'none')}.</b> ${esc(r.argument || '')}</p>
          ${runnerUpLine(r)}
          <p><b>Tripwire (watch for this):</b> ${esc(r.tripwire || 'none')}</p>
          <p><b>Tasks reopened:</b> ${esc((r.reopen || []).join(', ') || 'none')}</p>
        </article>`;
      }).join('');
      put('#council-list', list || '<p class="d-empty">The council has not met for this order.</p>');
    } catch (e) { fail(e); }
  }

  /* ---------- settings ---------- */
  function enterSettings() {
    $('#main').innerHTML = `
      <div class="d-view">
        <div class="d-head">
          <p class="eyebrow">Settings</p>
          <h1 class="v-title">How the factory runs</h1>
          <p class="lede">Dry run simulates every agent, so nothing is spent and no model is called. Live runs the agents through Claude Code. Changes apply to orders placed from now on.</p>
        </div>
        <section class="d-card" aria-labelledby="s-mode"><h2 class="d-label" id="s-mode">Mode</h2>
          <p id="mode-now"></p>
          <div class="d-actions">
            <button class="btn" type="button" data-act="preset" data-mode="dryrun" title="Simulated agents. Nothing is spent.">Use dry run</button>
            <button class="btn" type="button" data-act="preset" data-mode="live" title="Claude Code does the work. Money is spent.">Use live (Claude Code)</button>
          </div></section>
        <form id="settings-form" class="d-form" aria-label="Settings"><div id="settings-fields">Loading…</div>
          <p class="d-muted" id="family-note"></p>
          <div class="d-actions"><button class="btn primary" type="button" data-act="save">Save settings</button><span class="d-saved" id="settings-saved" role="status"></span></div>
        </form>
        <section class="d-card" aria-labelledby="s-health"><h2 class="d-label" id="s-health">Health checklist</h2><div id="health"></div></section>
        <section class="d-card" aria-labelledby="s-ready"><h2 class="d-label" id="s-ready">Ready for live orders</h2><div id="ready-live"></div></section>
      </div>`;
    loadSettingsForm(true);
  }

  // The P5 sentences beside the Settings fields: the checker's family, and the council's families.
  function familyNote(s) {
    const lines = [checkerProblem(s) || 'The checker comes from another model family than the maker.'];
    if ((s.council || []).length > 1) lines.push(councilProblem(s) || 'The council seats come from more than one model family.');
    return lines.join(' ');
  }

  // What "automatic" means for the memory fields on this computer: shown only when both fields are 0.
  function automaticText(s) {
    const m = ST.memory;
    if (!m || Number(s.memory_limit_gb || 0) !== 0 || Number(s.agent_memory_gb || 0) !== 0) return '';
    return `Automatic is ${gb(m.total_gb)} GB for all and ${gb(m.per_agent_gb)} GB per agent on this computer.`;
  }

  function approachesTitle(inTurn) {
    return inTurn ? 'Unlike approaches, made one after another. The first that passes is posted.'
      : 'Unlike approaches made at once; the first that passes is posted.';
  }

  function opts(list, cur) {
    return list.map(([v, l]) => `<option value="${esc(v)}"${v === cur ? ' selected' : ''}>${esc(l)}</option>`).join('');
  }

  function agentFields(prefix, label, cfg) {
    cfg = cfg || {};
    return `<fieldset class="d-presets"><legend class="d-label">${esc(label)}</legend><div class="d-grid">
      <label class="field"><span>Backend</span><select name="${prefix}-type">${opts(BACKENDS, cfg.type || 'dryrun')}</select></label>
      <label class="field"><span>Model</span><input name="${prefix}-model" value="${esc(cfg.model || '')}" placeholder="e.g. opus, sonnet, haiku"></label>
      <label class="field"><span>Model family (for the P5 check)</span><input name="${prefix}-family" value="${esc(cfg.family || '')}" title="The checker must come from another family than the maker."></label>
    </div></fieldset>`;
  }

  // One group of the settings fields: a fieldset like the Maker and Checker ones. `tail` goes under the grid.
  function settingsGroup(label, grid, tail) {
    return `<fieldset class="d-presets"><legend class="d-label">${esc(label)}</legend><div class="d-grid">${grid}</div>${tail || ''}</fieldset>`;
  }

  // The settings fields in four groups, then the agents (Maker, Checker, council seats) and the open-order checkbox.
  function settingsFieldsHTML(s) {
    const seats = (s.council || []).map((c, i) => agentFields('council-' + i, 'Council seat ' + (i + 1), c)).join('');
    const work = settingsGroup('Work', `
      <label class="field"><span>Loops</span><input name="pool_size" type="number" min="1" max="10" value="${esc(s.pool_size)}" title="How many maker loops work at once (the blueprint has 10)."><span class="d-muted">How many maker loops work at once. The blueprint has 10.</span></label>
      <label class="field"><span>Approaches per task</span><input name="approaches" type="number" min="1" max="4" value="${esc(s.approaches)}" title="${esc(approachesTitle(!!s.approaches_in_turn))}"><span class="d-muted">Unlike approaches for each task. The first that passes is posted.</span></label>
      <label class="field"><span>Max tries</span><input name="max_tries" type="number" min="1" max="10" value="${esc(s.max_tries)}" title="Tries before the council decides."><span class="d-muted">Tries before the council decides.</span></label>
      <label class="d-check" title="The next approach is only made when this one does not pass its test."><input type="checkbox" name="approaches_in_turn"${s.approaches_in_turn ? ' checked' : ''}> Make approaches one after another (uses less money and memory)</label>
      <label class="d-check"><input type="checkbox" name="autostart"${s.autostart ? ' checked' : ''}> Start loops as soon as an order is placed</label>`);
    const spending = settingsGroup('Spending', `
      <label class="field"><span>Limit per order (US dollars)</span><input name="order_cap_usd" type="number" min="0" step="1" value="${esc(s.order_cap_usd || 0)}" title="The most the AI agents may spend on one order. At the limit the order parks for a person."><span class="d-muted">0 = none.</span></label>
      <label class="field"><span>Cap per task (US dollars)</span><input name="cap_usd" type="number" min="0.5" step="0.5" value="${esc(s.cap_usd)}" title="Most money one task may spend before the council decides."><span class="d-muted">The most one task may spend.</span></label>`,
      "<p class=\"d-muted\">With a Claude plan you get no bill for the agents. The dollars are an estimate of their work, which counts towards your plan's usage limits.</p>");
    const memory = settingsGroup('Memory of this computer', `
      <label class="field"><span>Memory for all agents</span><input name="memory_limit_gb" type="number" min="0" step="0.5" value="${esc(s.memory_limit_gb || 0)}" title="The most memory all agents and their programs may use together. A program that takes more is stopped alone; agents that do not fit wait."><span class="d-muted">GB. 0 = automatic.</span></label>
      <label class="field"><span>Memory per agent</span><input name="agent_memory_gb" type="number" min="0" step="0.5" value="${esc(s.agent_memory_gb || 0)}" title="The most memory one agent may use, with every program it starts. A program that takes more is stopped alone; agents that do not fit wait."><span class="d-muted">GB. 0 = automatic.</span></label>`,
      '<p class="d-muted" id="memory-auto"></p>');
    const sandboxHelp = s.sandbox !== undefined
      ? `<ul class="d-sandbox-help" aria-label="What each sandbox setting does">${SANDBOX_HELP.map(([v, t]) => `<li><b class="mono">${esc(v)}</b>: ${esc(t.slice(v.length + 2))}</li>`).join('')}</ul>`
      : '';
    const safety = settingsGroup('Safety and foundry', `
      ${s.sandbox !== undefined ? `<label class="field"><span>Sandbox</span><select name="sandbox" title="How live agents' shell commands are run">${opts(SANDBOX_OPTS, s.sandbox)}</select></label>` : ''}
      <label class="field"><span>Foundry adapter</span><select name="foundry">${opts(FOUNDRY, s.foundry)}</select></label>`, sandboxHelp);
    return `${work}${spending}${memory}${safety}
        ${agentFields('maker', 'Maker (writes the design)', s.maker)}
        ${agentFields('checker', 'Checker (writes the test first, from another family)', s.checker)}
        ${seats}
        <div id="also-order" class="d-check" hidden><label class="d-check"><input type="checkbox" name="also_order"> <span id="also-order-name"></span></label></div>`;
  }

  async function loadSettingsForm(first) {
    try {
      ST.settings = await api('GET', '/api/settings');
      const s = ST.settings;
      if (first || !$('#settings-fields').dataset.ready) {
        $('#settings-fields').dataset.ready = '1';
        put('#settings-fields', settingsFieldsHTML(s));
      }
      put('#mode-now', `New orders run as: <b>${esc(modeText(s))}</b>.`);
      put('#family-note', esc(familyNote(s)));
      put('#memory-auto', esc(automaticText(s)));
      const ap = $('#settings-fields').querySelector('[name="approaches"]');
      if (ap) ap.title = approachesTitle(!!s.approaches_in_turn);
      put('#health', healthHTML(ST.health));
      updateAlsoOrder();
      loadReadyLive();
    } catch (e) { fail(e); }
  }

  // The checkbox that also applies these settings to the open order: hidden when no order is unfinished.
  function updateAlsoOrder() {
    const box = $('#also-order');
    if (!box) return;
    const open = !!(ST.order && ST.order.status !== 'finished');
    box.hidden = !open;
    if (open) $('#also-order-name').textContent = 'Also use these settings for ' + ST.order.name;
  }

  async function loadReadyLive() {
    const box = $('#ready-live');
    if (!box) return;
    try {
      const pf = await api('GET', '/api/preflight');
      const rows = (pf.items || []).map(i => `<li><span><b>${esc(i.name)}</b><br><span class="d-muted">${esc(i.why || '')}</span></span>
        <span><span class="d-st ${i.ok ? 'd-st-done' : 'd-st-blocked'}">${i.ok ? 'ready' : 'not ready'}</span>
        ${!i.ok && i.fix ? `<br><code>${esc(i.fix)}</code>` : ''}</span></li>`).join('');
      put(box, rows ? `<ul class="d-health">${rows}</ul>` : '<p class="d-empty">No checks to show.</p>');
    } catch (e) { put(box, `<p class="d-notice-inline">${esc(e.message)}</p>`); }
  }

  // GET /api/health gives {programs: {name: path|null}, pdks: {name: path|null}}. One row each.
  function healthHTML(h) {
    if (!h || !h.programs || !h.pdks) return '<p class="d-empty">The health check did not answer.</p>';
    const row = (path, name, why) => {
      const ok = !!path;
      return `<li><span><b>${esc(name)}</b><br><span class="d-muted">${esc(why)}</span></span>
        <span><span class="d-st ${ok ? 'd-st-done' : 'd-st-blocked'}" title="${ok ? 'Found on this computer.' : 'Not found on this computer.'}">${ok ? 'found' : 'missing'}</span>
        ${ok ? `<br><span class="mono d-muted">${esc(path)}</span>` : ''}</span></li>`;
    };
    const sb = h.sandbox;
    const sandboxRow = sb ? `<li><span><b>Sandbox</b><br><span class="d-muted">${esc(SANDBOX_TEXT)}</span></span>
        <span><span class="d-st ${sb.available ? 'd-st-done' : 'd-st-blocked'}" title="${sb.available ? 'bubblewrap and socat found on this computer.' : 'bubblewrap or socat is not installed.'}">${sb.available ? 'available' : 'missing'}</span>
        ${sb.available ? `<br><span class="mono d-muted">${esc([sb.bwrap, sb.socat].filter(Boolean).join(', '))}</span>` : ''}</span></li>` : '';
    const progs = HEALTH_PROGRAMS.map(([k, name, why]) => row(h.programs[k], name, why)).join('') + sandboxRow;
    const pdks = HEALTH_PDKS.map(([k, name, why]) => row(h.pdks[k], name, why)).join('');
    return `<h3 class="d-label">Programs</h3><ul class="d-health">${progs}</ul>
      <h3 class="d-label">Process kits</h3><ul class="d-health">${pdks}</ul>`;
  }

  function readSettingsForm() {
    const root = $('#settings-fields');
    const val = n => (root.querySelector('[name="' + n + '"]') || {}).value;
    const num = (n, label) => {
      const x = Number(val(n));
      if (!isFinite(x) || x <= 0) throw new Error(label + ' must be a number above zero.');
      return x;
    };
    const agent = (prefix, base0) => Object.assign({}, base0 || {}, {
      type: val(prefix + '-type'), model: val(prefix + '-model') || null, family: val(prefix + '-family') || ''
    });
    const s = ST.settings;
    const seats = (s.council || []).map((c, i) => agent('council-' + i, c));
    const cb = root.querySelector('[name="autostart"]');
    const sbx = root.querySelector('[name="sandbox"]');
    const cap = Number(val('order_cap_usd'));
    if (!isFinite(cap) || cap < 0) throw new Error('The AI spend limit per order must be a number, 0 or more.');
    const memory = (n, label) => {
      const x = Number(val(n));
      if (val(n) === '' || !isFinite(x) || x < 0) throw new Error(label + ' must be a number, 0 or more.');
      return x;
    };
    const turn = root.querySelector('[name="approaches_in_turn"]');
    return {
      ...(sbx ? { sandbox: sbx.value } : {}),
      order_cap_usd: cap,
      pool_size: Math.round(num('pool_size', 'Loops')), approaches: Math.round(num('approaches', 'Approaches')),
      max_tries: Math.round(num('max_tries', 'Max tries')), cap_usd: num('cap_usd', 'Spend cap'),
      foundry: val('foundry'), autostart: !!(cb && cb.checked),
      memory_limit_gb: memory('memory_limit_gb', 'Memory for all agents together'),
      agent_memory_gb: memory('agent_memory_gb', 'Memory per agent'),
      approaches_in_turn: !!(turn && turn.checked),
      maker: agent('maker', s.maker), checker: agent('checker', s.checker), council: seats
    };
  }

  /* ---------- new order ---------- */
  function fillPreset(name) {
    const p = PRESETS[name];
    const f = $('#order-form');
    Object.keys(p).forEach(k => {
      const el = f.elements[k];
      if (!el) return;
      if (el.type === 'checkbox') el.checked = !!p[k];
      else el.value = p[k];
    });
    $('#order-error').hidden = true;
  }

  // What happens after the order is placed, from the current settings (dry run with autostart starts by itself).
  function orderModeText() {
    const s = ST.settings || {};
    if (liveAgents(s).length) return 'This will be a live order: real AI agents that cost money. It waits until you press Start.';
    return s.autostart ? 'The simulated factory starts as soon as you place the order. Nothing is spent.'
      : 'This will be a dry run. Nothing is spent. It waits until you press Start.';
  }

  // The order dialog places a new order, or changes the open one. ST.orderDialog says which.
  function setOrderDialog(mode) {
    const change = mode === 'change';
    ST.orderDialog = mode;
    $('#order-title').textContent = change ? 'Change the order' : 'New order';
    $('#order-presets').hidden = change;
    $('#order-submit').textContent = change ? 'Save the change' : 'Place order';
    $('#order-error').hidden = true;
  }

  function openOrderDialog() {
    const d = $('#order-dialog');
    setOrderDialog('new');
    const checked = d.querySelector('input[name="preset"]:checked');
    fillPreset(checked ? checked.value : 'order1');
    $('#order-mode').textContent = orderModeText() + ' Pick a preset to fill the form in, then change anything you like.';
    d.showModal();
    d.querySelector('input[name="name"]').focus();
  }

  // The dialog filled with the open order's present form, without the presets.
  function openChangeDialog() {
    const o = ST.order;
    if (!o || o.status === 'finished') return;
    const d = $('#order-dialog');
    setOrderDialog('change');
    fillFromOrder(o.form || {});
    $('#order-mode').textContent = 'What you change here is read by every task again. '
      + 'A result that still passes its test on the new order is kept; the others are made again.';
    d.showModal();
    d.querySelector('input[name="name"]').focus();
  }

  function fillFromOrder(form) {
    const f = $('#order-form'), t = form.targets || {};
    const set = (n, v) => { f.elements[n].value = v == null ? '' : v; };
    set('name', form.name); set('model', form.model);
    set('tokens_per_s', t.tokens_per_s); set('context_len', t.context_len); set('users_per_chip', t.users_per_chip);
    set('tokens_per_j', t.tokens_per_j); set('accuracy_floor', t.accuracy_floor); set('budget_usd', form.budget_usd);
    set('process_candidates', (form.process_candidates || []).join(', '));
    set('adapters_allowed', form.adapters_allowed ? 'yes' : 'no');
    set('give_up_first', (form.give_up_first || []).join(', '));
    set('model_path', form.model_path); set('notes', form.notes);
  }

  // What the order dialog holds, as the order form takes it (DESIGN 8.2.1).
  function readOrderForm() {
    const f = $('#order-form'), el = f.elements, change = ST.orderDialog === 'change';
    const preset = change ? ST.order.form.preset : ((f.querySelector('input[name="preset"]:checked') || {}).value || 'order1');
    const num = n => (el[n].value === '' ? null : Number(el[n].value));
    return {
      name: el.name.value.trim(), preset, model: el.model.value.trim(),
      decoding: change ? ST.order.form.decoding : PRESETS[preset].decoding,
      targets: {
        tokens_per_s: num('tokens_per_s'), context_len: num('context_len'), users_per_chip: num('users_per_chip'),
        tokens_per_j: num('tokens_per_j'), accuracy_floor: num('accuracy_floor')
      },
      budget_usd: num('budget_usd'), process_candidates: el.process_candidates.value.trim(),
      adapters_allowed: el.adapters_allowed.value === 'yes',
      give_up_first: el.give_up_first.value.trim(),
      model_path: el.model_path.value.trim() || null,
      notes: el.notes.value.trim()
    };
  }

  async function submitOrder() {
    const f = $('#order-form');
    if (!f.reportValidity()) return;
    const body = readOrderForm();
    if (ST.orderDialog === 'change') return saveChange(body);
    const err = $('#order-error');
    try {
      const made = await api('POST', '/api/orders', body);
      $('#order-dialog').close();
      err.hidden = true;
      await loadOrders();
      location.hash = '#overview';
      await selectOrder(made.id);
      notice('');
    } catch (e) {
      err.textContent = e.message;
      err.hidden = false;
    }
  }

  // Saves the change to the open order. When nothing changed, the dialog closes and the page says so.
  async function saveChange(body) {
    const err = $('#order-error');
    try {
      const res = await api('PUT', base() + '/form', body);
      $('#order-dialog').close();
      err.hidden = true;
      notice(res.changed && res.changed.length ? 'Saved. Every task reads the change again.' : 'Nothing was changed.');
      await pollOnce();
    } catch (e) {
      err.textContent = e.message;
      err.hidden = false;
    }
  }

  /* ---------- events (one delegated listener for the page) ---------- */
  function onClick(e) {
    const b = e.target.closest('[data-act]');
    if (!b) return;
    const act = b.dataset.act;
    if (act === 'open') { location.hash = '#tasks/' + enc(b.dataset.id); return; }
    if (act === 'sign') { signTask(b.dataset.id); return; }
    if (act === 'resume') { orderAction('/resume'); return; }
    if (act === 'retry') { orderAction('/retry'); return; }
    if (act === 'foundry') { foundryAnswer(b.dataset.ok === '1'); return; }
    if (act === 'new') { openOrderDialog(); return; }
    if (act === 'change') { openChangeDialog(); return; }
    if (act === 'page') { location.hash = '#pages/' + b.dataset.page; return; }
    if (act === 'history') { showHistory(b.dataset.key); return; }
    if (act === 'close-history') { $('#pg-hist').hidden = true; return; }
    if (act === 'transcript') { showTranscript(b); return; }
    if (act === 'preset') { applyMode(b.dataset.mode); return; }
    if (act === 'save') { saveSettings(); return; }
  }

  async function showTranscript(b) {
    const box = $('#drawer-tr');
    if (!box) return;
    put(box, '<p class="d-empty">Loading the transcript…</p>');
    try {
      const text = await api('GET', base() + '/attempts/' + enc(b.dataset.aid) + '/transcript?tail=200');
      put(box, `<h5 class="d-label">Transcript, last lines</h5><pre class="d-pre" tabindex="0">${esc(text || 'Nothing written yet.')}</pre>`);
    } catch (e) { put(box, `<p class="d-notice-inline">${esc(e.message)}</p>`); }
  }

  async function applyMode(mode) {
    try {
      await api('POST', '/api/settings/preset/' + enc(mode));
      ST.settings = await api('GET', '/api/settings');
      notice('');
      await loadSettingsForm(true);
      renderTop();
    } catch (e) { fail(e); }
  }

  async function saveSettings() {
    try {
      const body = readSettingsForm();
      await api('PUT', '/api/settings', body);
      const also = $('#also-order input');
      const alsoOrder = !!(also && also.checked && !$('#also-order').hidden && ST.order);
      if (alsoOrder) await api('PUT', base() + '/settings', body);
      notice('');
      $('#settings-saved').textContent = 'Saved. Orders placed from now on use these settings.' + (alsoOrder ? ' The open order uses them too.' : '');
      await loadSettingsForm(false);
      renderTop();
    } catch (e) { fail(e); }
  }

  function onInput(e) {
    const f = e.target.dataset.filter;
    if (!f) return;
    if (f === 'q') { ST.filters.q = e.target.value.trim(); updateTaskRows(); }
    if (f === 'pagesearch') { ST.pageSearch = e.target.value.trim(); renderPageRows(); }
  }
  function onChange(e) {
    const f = e.target.dataset.filter;
    if (f === 'status' || f === 'stage' || f === 'kind') { ST.filters[f] = e.target.value; updateTaskRows(); }
    if (e.target.id === 'order-pick') selectOrder(e.target.value);
  }

  /* ---------- boot ---------- */
  async function boot() {
    $('#main').addEventListener('click', onClick);
    document.addEventListener('click', e => { if (e.target.closest('#needs-you')) { location.hash = '#overview'; const c = $('#ov-people-card'); if (c) c.scrollIntoView({ block: 'start' }); } });
    $('#main').addEventListener('input', onInput);
    $('#main').addEventListener('change', onChange);
    $('#order-pick').addEventListener('change', onChange);
    $('#new-order').addEventListener('click', openOrderDialog);
    $('#startpause').addEventListener('click', togglePlay);
    $('#drawer-close').addEventListener('click', () => { location.hash = '#tasks'; });
    $('#drawer').addEventListener('click', onClick);
    $('#order-submit').addEventListener('click', submitOrder);
    $('#sign-ok').addEventListener('click', submitSign);
    $('#order-dialog').addEventListener('change', e => { if (e.target.name === 'preset') fillPreset(e.target.value); });
    window.addEventListener('message', e => {
      const frame = $('#graph-frame');
      if (!frame || e.source !== frame.contentWindow || !e.data) return;
      if (e.data.type === 'open-task' && e.data.id) location.hash = '#tasks/' + enc(e.data.id);
      if (e.data.type === 'sign-task' && e.data.id) openSign(String(e.data.id));
      if (e.data.type === 'start-order' && ST.order && ST.order.status !== 'running') togglePlay();
    });
    document.addEventListener('keydown', e => {
      if (e.key === 'Escape' && ST.drawerId && !$('#confirm').open && !$('#order-dialog').open && !$('#sign-dialog').open) { location.hash = '#tasks'; }
    });
    document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'visible') pollOnce().catch(fail); });
    window.addEventListener('hashchange', onRoute);

    ST.bp = await api('GET', '/api/blueprint');
    await loadSettingsAndHealthOnce();
    await loadOrders();
    await loadLoops();
    let want = null;
    try { want = localStorage.getItem('acf-order'); } catch (e) { want = null; }
    const pick = ST.orders.find(o => o.id === want) || ST.orders[0];
    if (pick) await selectOrder(pick.id);
    else { renderTop(); onRoute(); }
    loop();
  }

  boot().catch(fail);
})();
