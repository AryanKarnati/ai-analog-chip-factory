/* Bootstrap for the live work graph (the iframe at /live/graph.html?order=<id>).
   It fetches the order's spec, defines window.PF with a live section, loads the blueprint's own graph.js,
   and then polls the snapshot every second and hands it to PF.graph.apply(). Nothing here simulates. */
(function () {
  'use strict';

  const oid = new URLSearchParams(location.search).get('order');
  const msg = document.getElementById('live-msg');
  const root = document.getElementById('view-graph');
  const SIGN_WORDS = {
    'sign-access': 'the foundry agreements and tool licences',
    'sign-tapeout': 'the locked predictions and the GDSII files they cover — this commits the mask money'
  };
  const esc = s => String(s == null ? '' : s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const base = '/api/orders/' + encodeURIComponent(oid || '');
  let spec = null, taskCount = 0, lastEvent = 0;

  function say(text) { msg.textContent = text || ''; msg.hidden = !text; }

  async function api(method, path, body) {
    const opt = { method, headers: {} };
    if (body !== undefined) { opt.headers['Content-Type'] = 'application/json'; opt.body = JSON.stringify(body); }
    const r = await fetch(path, opt);
    let data = null;
    try { data = await r.json(); } catch (e) { data = null; }
    if (!r.ok) {
      const d = data && data.detail;
      const err = new Error(typeof d === 'string' ? d : 'The factory could not do that (' + r.status + ').');
      err.status = r.status;
      throw err;
    }
    return data;
  }

  // Each action reports a failure as a calm line above the graph; success is seen on the next poll.
  function act(promise) { return promise.then(() => say('')).catch(e => say(e.message)); }

  // Embedded: the dashboard opens its one sign dialog. Opened alone: a prompt asks for the name.
  function signTask(id) {
    if (window.parent !== window) {
      window.parent.postMessage({ type: 'sign-task', id }, location.origin);
      return Promise.resolve();
    }
    const t = spec.tasks.find(x => x.id === id) || { id, name: id };
    const what = SIGN_WORDS[id] || t.name || id;
    const name = window.prompt('Your name to sign ' + id + '. This signs ' + what + '.', '');
    if (!name || !name.trim()) return Promise.resolve();
    return act(api('POST', base + '/sign/' + encodeURIComponent(id), { signer: name.trim(), note: '' }));
  }

  // Play starts a paused order. Embedded, the dashboard asks first when the order is live.
  function play() {
    if (window.parent !== window) {
      window.parent.postMessage({ type: 'start-order' }, location.origin);
      return Promise.resolve();
    }
    return api('POST', base + '/start').catch(e => {
      if (e.status === 409) return api('POST', base + '/resume');
      throw e;
    }).then(() => say('')).catch(e => say(e.message));
  }
  function pause() { return act(api('POST', base + '/pause')); }

  function openTask(id) {
    window.parent.postMessage({ type: 'open-task', id }, location.origin);
  }

  function showSpec() {
    window.PF = {
      spec,
      views: {},
      esc,
      live: { sign: signTask, play, pause, open: openTask }
    };
  }

  function loadGraph() {
    return new Promise((ok, fail) => {
      const s = document.createElement('script');
      s.src = '/blueprint-src/graph.js';
      s.onload = ok;
      s.onerror = () => fail(new Error('The work graph script did not load.'));
      document.body.appendChild(s);
    });
  }

  async function poll() {
    if (document.visibilityState !== 'hidden') {
      try {
        const snap = await api('GET', base + '/snapshot?after=' + lastEvent);
        if (Object.keys(snap.tasks || {}).length !== taskCount) { location.reload(); return; }
        lastEvent = Math.max(lastEvent, snap.last_event || 0);
        window.PF.graph.apply({ tasks: snap.tasks, events: snap.events || [], finished: !!snap.finished, running: !!snap.running });
        say('');
      } catch (e) {
        say(e.message);
      }
    }
    setTimeout(poll, 1000);
  }

  async function boot() {
    if (!oid) { say('No order is chosen. Open this graph from the dashboard.'); return; }
    spec = await api('GET', base + '/spec');
    taskCount = spec.tasks.length;
    showSpec();
    await loadGraph();
    window.PF.views.graph.init(root);
    window.PF.views.graph.show({});
    poll();
  }

  boot().catch(e => say(e.message));
})();
