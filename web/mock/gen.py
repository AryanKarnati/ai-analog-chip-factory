#!/usr/bin/env python3
"""Write the mock API files for the dashboard into web/mock/api/ from parallel/src/data.json.

usage: python3 web/mock/gen.py        (run again after data.json changes)

Two orders: order-1 (Order 1 preset, running mid-run: done, active, ready, blocked and a person task waiting)
and order-2 (Pilot preset, paused, fresh). The 65 tasks are the blueprint's own. Numbers are invented for testing.
The real server replaces this; the shapes follow DESIGN.md sections 3, 4.11 and 8.2.
"""
import hashlib
import json
import os
from collections import defaultdict

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
API = os.path.join(HERE, 'api')
DATA = json.load(open(os.path.join(ROOT, 'parallel', 'src', 'data.json'), encoding='utf-8'))
TASKS = DATA['tasks']
BY = {t['id']: t for t in TASKS}
LOOPS = DATA['pool']['loops']
STATE_KEYS = ('state', 'tries', 'progress', 'lease')
COUNCIL_OPTIONS = ['more budget', 'another approach', 'the fallback', 'park the order']
BUILTIN = {'run_corners', 'check_settling', 'check_rules', 'xor_layout', 'extract_wiring', 'precheck_gds',
           'compare_checksum', 'compare_to_reference', 'seal_tests', 'read_pdk', 'score_hidden_set'}
T0 = 1765260000.0  # a fixed clock, so the mock is the same every time it is written


def write(rel, obj):
    p = os.path.join(API, rel)
    os.makedirs(os.path.dirname(p), exist_ok=True)
    text = obj if isinstance(obj, str) else json.dumps(obj, ensure_ascii=False, indent=1) + '\n'
    with open(p, 'w', encoding='utf-8') as f:
        f.write(text)


def definition(t):
    return {k: v for k, v in t.items() if k not in STATE_KEYS}


def feeds_of():
    out = defaultdict(list)
    for t in TASKS:
        for n in t['needs']:
            out[n].append(t['id'])
    return out


def descendants(tid, feeds):
    seen, todo = set(), list(feeds[tid])
    while todo:
        x = todo.pop()
        if x not in seen:
            seen.add(x)
            todo.extend(feeds[x])
    return seen


def mid_run_states():
    """order-1: the blueprint's own snapshot (sign-access already signed; 10 tasks on leases)."""
    st = {t['id']: {'status': t['state'], 'tries': t.get('tries') or 1, 'progress': t.get('progress'),
                    'lease': t.get('lease')} for t in TASKS}
    active = sorted(k for k, v in st.items() if v['status'] == 'active')
    for i, k in enumerate(active):
        st[k]['lease'] = LOOPS[i % len(LOOPS)]
        st[k]['progress'] = round(0.2 + 0.07 * i, 2)
    return st


def pilot_states():
    """order-2 (paused): survey-prior and two no-lock tasks are done, seal-tests runs, sign-access waits for a person."""
    done = {'trace-ops', 'define-evals', 'survey-prior'}
    active = {'seal-tests': LOOPS[0]}
    out = {}
    for t in TASKS:
        tid = t['id']
        tries = 2 if tid == 'define-evals' else 1
        if tid in done:
            out[tid] = {'status': 'done', 'tries': tries, 'progress': None, 'lease': None}
        elif tid in active:
            out[tid] = {'status': 'active', 'tries': tries, 'progress': 0.4, 'lease': active[tid]}
        elif all(n in done for n in t['needs']):
            status = 'person' if t['kind'] == 'person' else 'ready'
            out[tid] = {'status': status, 'tries': tries, 'progress': None, 'lease': None}
        else:
            out[tid] = {'status': 'blocked', 'tries': tries, 'progress': None, 'lease': None}
    return out


STEP_OF = {'done': 'done', 'ready': 'ready', 'blocked': 'locked', 'person': 'sign', 'active': 'make'}
NOTE = {
    'done': 'Passed its test. Its numbers are on the pages.',
    'active': 'On a lease. A loop is making it or testing it.',
    'ready': 'Every input it needs is on the pages. Waiting for a free loop.',
    'blocked': 'Locked until the tasks it needs are done.',
    'person': 'Waiting for a person to sign.',
}


def snapshot_tasks(st):
    out = {}
    for t in TASKS:
        s = st[t['id']]
        status = s['status']
        tries = s['tries']
        last = 'pass' if status == 'done' else ('fail' if tries > 1 else None)
        step = STEP_OF[status]
        if status == 'active':
            step = ['read', 'make', 'test', 'post'][sum(map(ord, t['id'])) % 4]
        out[t['id']] = {
            'status': status, 'step': step, 'tries': tries, 'progress': s['progress'], 'lease': s['lease'],
            'stale': False, 'restart': False, 'result_version': 1 if status == 'done' else 0,
            'spent_usd': round(0.18 * tries, 2) if status != 'blocked' else 0.0, 'cap_usd': 5.0,
            'last_outcome': last, 'failed': last == 'fail', 'dynamic': False, 'note': NOTE[status],
        }
    return out


def events_for(st, order_id, form_name, model):
    ev = [('order', f'Order {order_id[-1]} placed: {model}. Every task waits for its needs, and tasks with none are ready.', None)]
    rank = sorted(TASKS, key=lambda t: (STEP_OF_STATIC.get(t['id'], 0), t['id']))
    for t in rank:
        s = st[t['id']]
        tid = t['id']
        if s['status'] == 'done':
            if s['tries'] > 1:
                for n in range(1, s['tries']):
                    ev.append(('fail', f'{tid} failed its test on try {n}. The case that broke it goes to the journal and becomes a test.', tid))
            ev.append(('pass', f"{tid} passed its test ({', '.join(t['oracle']) or 'no oracle'}).", tid))
        elif s['status'] == 'active':
            ev.append(('claim', f"{s['lease']} took {tid} on a lease.", tid))
        elif s['status'] == 'person':
            ev.append(('person', f'{tid} is waiting for a person.', tid))
    return [{'id': i + 1, 'kind': k, 'message': m, 'task_id': tid, 'loop': None, 'data': {}, 'ts': T0 + 30 * i,
             'order_id': order_id} for i, (k, m, tid) in enumerate(ev)]


STEP_OF_STATIC = {}  # filled in main(): topological step, used to order the event log


def static_steps():
    memo = {}

    def step(tid):
        if tid not in memo:
            memo[tid] = 1 + max([step(n) for n in BY[tid]['needs']] or [0])
        return memo[tid]
    for t in TASKS:
        STEP_OF_STATIC[t['id']] = step(t['id'])


def order_spec(order_id, st, tasks_snap):
    spec = json.loads(json.dumps(DATA))
    spec['tasks'] = []
    for t in TASKS:
        d = definition(t)
        s = st[t['id']]
        d.update({'state': s['status'], 'tries': s['tries'], 'progress': s['progress'], 'lease': s['lease']})
        spec['tasks'].append(d)
    return spec


def counts_of(snap):
    c = {'done': 0, 'active': 0, 'ready': 0, 'blocked': 0, 'person': 0}
    for v in snap.values():
        c[v['status']] += 1
    return c


def entries_for(order_id, st, page_rows):
    out = []
    for page, key, value, author, rung, hidden, attempt in page_rows:
        out.append({'order_id': order_id, 'page': page, 'key': key, 'version': 1, 'value': value, 'author': author,
                    'rung': rung, 'unit': None, 'attempt_id': attempt, 'inputs': [], 'hidden': hidden,
                    'created_at': T0, 'id': len(out) + 1})
    return out


def pages_for(order_id, st):
    rows = defaultdict(list)
    rows['orders'].append(('orders', 'order/form', {'note': 'The order form the person filled in.'}, 'person', None, False, None))
    attempt_id = 100
    for t in TASKS:
        s = st[t['id']]
        if s['status'] != 'done':
            continue
        tid = t['id']
        rows['orders'].append(('orders', f'{tid}/summary', f'{tid} is made and its test passed. Plain summary for the page.', tid, t['rung'], False, None))
        rows['orders'].append(('orders', f'{tid}/artifacts', {'files': [{'path': f'pages/{tid}/v1/out.json', 'sha256': hashlib.sha256(tid.encode()).hexdigest()[:16], 'bytes': 1024}]}, tid, None, False, None))
        rows['tests'].append(('tests', f'{tid}/open', {'description': t['test'] or '', 'files': ['tests/open/test_open.py']}, 'checker', None, False, attempt_id))
        rows['tests'].append(('tests', f'{tid}/hidden', {'sealed': True}, 'checker', None, True, attempt_id))
        for n in range(1, s['tries']):
            rows['tests'].append(('tests', f'{tid}/case/{n}', {'case': f'Case from try {n} of {tid}.', 'try': n}, 'engine', None, False, None))
        attempt_id += 1
    for t in TASKS:
        s = st[t['id']]
        if s['status'] == 'done' and 'library' in t['writes']:
            rows['library'].append(('library', t['id'], {'description': t['makes'], 'files': [], 'task': t['id'], 'rung': t['rung']}, t['id'], t['rung'], False, None))
    reqs = sorted({r for t in TASKS for r in t['req']})
    for q in reqs:
        owners = [t['id'] for t in TASKS if q in t['req']]
        done = all(st[o]['status'] == 'done' for o in owners)
        rows['requests'].append(('requests', q, {'status': 'done' if done else 'planned', 'tasks': owners}, 'engine', None, False, None))
    for t in TASKS:
        s = st[t['id']]
        for n in range(1, s['tries']):
            text = f"{t['id']} failed try {n}: the case is kept so the test can be rerun."
            key = t['id'] + '/' + hashlib.sha1(text.encode()).hexdigest()[:10]
            rows['journal'].append(('journal', key, {'text': text, 'kind': 'case', 'count': 1, 'try': n}, t['id'], None, False, None))
    tools = sorted({x for t in TASKS for x in t['tools']})
    for name in tools:
        ruler = name not in DATA['makerTools']
        status = 'ready' if name.replace('-', '_') in BUILTIN else 'missing'
        rows['tools'].append(('tools', name, {'description': f'The {name} tool. Plain line for the Tools page.', 'ruler': ruler,
                              'builders': [], 'status': status, 'path': None, 'sha256': None}, 'factory', None, False, None))
    out = {}
    for page in DATA['pages']:
        pid = page['id']
        out[pid] = entries_for(order_id, st, rows[pid])
    return out


def task_detail(order_id, t, st, snap, council_rows):
    tid = t['id']
    s = st[tid]
    attempts = []
    for n in range(1, s['tries'] + 1):
        outcome = 'fail' if n < s['tries'] else ('pass' if s['status'] == 'done' else 'running')
        aid = (sum(map(ord, tid)) * 10 + n) % 9000 + 100
        attempts.append({'id': aid, 'order_id': order_id, 'task_id': tid, 'try_n': n, 'approach': 0, 'role': 'maker',
                         'workdir': f'runs/{order_id}/tasks/{tid}/try-{n}/approach-0', 'started_at': T0 + 60 * n,
                         'ended_at': None if outcome == 'running' else T0 + 60 * n + 40, 'outcome': outcome,
                         'cost_usd': 0.18, 'summary': f'Try {n} of {tid}. {"Failed its test." if outcome == "fail" else "Plain one-line summary."}'})
    entries = []
    if s['status'] == 'done':
        entries = [{'key': f'{tid}/summary', 'version': 1, 'value': f'{tid} is made.', 'rung': t['rung'], 'author': tid, 'hidden': False}]
    tests = []
    if s['status'] == 'done':
        tests = [{'key': f'{tid}/open', 'version': 1, 'value': {'description': t['test'] or '', 'files': ['tests/open/test_open.py']}, 'author': 'checker', 'hidden': False},
                 {'key': f'{tid}/hidden', 'version': 1, 'value': {'sealed': True}, 'author': 'checker', 'hidden': True}]
    journal = [{'key': f'{tid}/case-{n}', 'value': {'text': f'{tid} failed try {n}.', 'kind': 'case', 'count': 1, 'try': n}}
               for n in range(1, s['tries'])]
    council = [r for r in council_rows if r['task_id'] == tid]
    inputs = {n: 1 for n in t['needs']} if s['status'] == 'done' else {}
    return {'def': definition(t), 'state': snap[tid], 'attempts': attempts, 'entries': entries, 'tests': tests,
            'journal': journal, 'council': council, 'inputs': inputs}


def council_records():
    rec = {
        'id': 1, 'task_id': 'plan-time', 'created_at': T0 + 900,
        'question': 'plan-time has used its spend cap. What should the order do next?',
        'options': COUNCIL_OPTIONS,
        'answers': [
            {'label': 'A', 'seat': 'dryrun-a', 'choice': 'more budget', 'argument': 'The plan is close. Two more tries should finish it.'},
            {'label': 'B', 'seat': 'dryrun-b', 'choice': 'another approach', 'argument': 'The first approach keeps missing the same band.'},
            {'label': 'C', 'seat': 'dryrun-c', 'choice': 'more budget', 'argument': 'Spending a little more is cheaper than a new approach.'}],
        'rankings': {'dryrun-a': ['A', 'C', 'B'], 'dryrun-b': ['B', 'A', 'C'], 'dryrun-c': ['C', 'A', 'B']},
        'votes': {'dryrun-a': 'more budget', 'dryrun-b': 'another approach', 'dryrun-c': 'more budget'},
        'choice': 'more budget', 'argument': 'The plan is close. Two more tries should finish it.',
        'tripwire': 'If the next try fails on the same band, park the order.', 'reopen': []}
    return [rec]


def loops_status(snap):
    rows = []
    for loop in LOOPS:
        mine = [(k, v) for k, v in snap.items() if v['status'] == 'active' and v['lease'] == loop]
        if mine:
            k, v = mine[0]
            rows.append({'loop': loop, 'task': k, 'step': v['step'], 'progress': v['progress'], 'since': T0 + 100})
        else:
            rows.append({'loop': loop, 'task': None, 'step': None, 'progress': None, 'since': None})
    return rows


def build_order(order_id, meta, st, events, council_rows):
    snap = snapshot_tasks(st)
    c = counts_of(snap)
    spent = round(sum(v['spent_usd'] for v in snap.values()), 2)
    leases = [{'loop': v['lease'], 'task': k, 'step': v['step'], 'progress': v['progress'], 'since': T0 + 100}
              for k, v in snap.items() if v['status'] == 'active']
    waiting = [{'task': k, 'kind': 'sign', 'label': BY[k]['sign']} for k, v in snap.items()
               if v['status'] == 'person' and BY[k].get('sign')]
    ready = [k for k, v in snap.items() if v['status'] == 'ready']
    last = events[-1]['id'] if events else 0
    order = {'id': order_id, 'name': meta['name'], 'status': meta['status'], 'note': meta['note'],
             'created_at': T0, 'finished_at': None, 'form': meta['form']}
    snapshot = {'order': order, 'counts': c, 'tasks': snap, 'ready': ready, 'leases': leases, 'waiting': waiting,
                'events': events, 'last_event': last, 'spent_usd': spent, 'p5_ok': True,
                'finished': False, 'running': meta['status'] == 'running'}
    detail = {k: order[k] for k in ('id', 'name', 'status', 'note', 'created_at', 'finished_at', 'form')}
    detail.update({'counts': c, 'spent_usd': spent, 'settings': SETTINGS})
    spec = order_spec(order_id, st, snap)
    write(f'orders/{order_id}/snapshot.json', snapshot)
    write(f'orders/{order_id}.json', detail)
    write(f'orders/{order_id}/spec.json', spec)
    write(f'orders/{order_id}/council.json', council_rows)
    write(f'orders/{order_id}/tasks.json', [{'def': definition(t), 'state': snap[t['id']]} for t in TASKS])
    for t in TASKS:
        write(f'orders/{order_id}/tasks/{t["id"]}.json', task_detail(order_id, t, st, snap, council_rows))
    pages = pages_for(order_id, st)
    for pid, rows in pages.items():
        write(f'orders/{order_id}/pages/{pid}.json', rows)
        write(f'orders/{order_id}/pages/{pid}/history.json', rows[:1] + [dict(rows[0], version=2, value='An older version of the same entry.')] if rows else [])
    for t in TASKS:
        s = st[t['id']]
        for n in range(1, s['tries'] + 1):
            aid = (sum(map(ord, t['id'])) * 10 + n) % 9000 + 100
            write(f'orders/{order_id}/attempts/{aid}/transcript.txt',
                  f'[try {n}] {t["id"]}: reading the inputs from the pages.\n[try {n}] writing the test first (checker).\n'
                  f'[try {n}] making the block. Tool calls: 12. Plain lines only in this mock.\n')
    return snap


SETTINGS = {
    'pool_size': 10, 'approaches': 2, 'max_tries': 3, 'cap_usd': 5.0, 'lease_ttl_s': 900.0, 'heartbeat_s': 10.0,
    'agent_timeout_s': 3600.0, 'test_timeout_s': 900.0, 'autostart': True,
    'maker': {'type': 'dryrun', 'model': None, 'family': 'dryrun-maker', 'command': None, 'effort': None},
    'checker': {'type': 'dryrun', 'model': None, 'family': 'dryrun-checker', 'command': None, 'effort': None},
    'council': [{'type': 'dryrun', 'model': None, 'family': 'dryrun-a', 'command': None, 'effort': None},
                {'type': 'dryrun', 'model': None, 'family': 'dryrun-b', 'command': None, 'effort': None},
                {'type': 'dryrun', 'model': None, 'family': 'dryrun-c', 'command': None, 'effort': None}],
    'foundry': 'dryrun', 'dryrun_speed': 0.5, 'dryrun_seed': 2026, 'dryrun_request_rate': 0.02, 'p5_ok': True,
}


def main():
    static_steps()
    write('health.json', {
        'ok': True,
        'ngspice': {'found': True, 'path': '/usr/bin/ngspice'},
        'klayout': {'found': False, 'path': None},
        'magic': {'found': False, 'path': None},
        'netgen': {'found': False, 'path': None},
        'claude': {'found': True, 'path': '/usr/local/bin/claude'},
        'gemini': {'found': False, 'path': None},
        'pdk_sky130a': {'found': False, 'path': None},
        'pdk_ihp_sg13g2': {'found': True, 'path': '/home/aryan/pdk/IHP-Open-PDK/ihp-sg13g2'},
    })
    write('blueprint.json', DATA)
    write('settings.json', dict(SETTINGS, p5_ok=True))
    form1 = {'name': 'Order 1', 'preset': 'order1', 'model': 'Llama 3.1 8B',
             'targets': {'tokens_per_s': 20000, 'context_len': 131072, 'users_per_chip': 1, 'tokens_per_j': None, 'accuracy_floor': None},
             'decoding': 'greedy', 'give_up_first': False, 'budget_usd': None, 'process_candidates': None,
             'adapters_allowed': True, 'notes': 'Example order from the blueprint.'}
    form2 = {'name': 'Pilot', 'preset': 'pilot', 'model': '2-layer MLP (tiny test model)',
             'targets': {'tokens_per_s': 1000, 'context_len': 512, 'users_per_chip': 1, 'tokens_per_j': None, 'accuracy_floor': 0.95},
             'decoding': 'greedy', 'give_up_first': True, 'budget_usd': None, 'process_candidates': 'IHP SG13G2',
             'adapters_allowed': False, 'notes': 'A small first run on an open process kit.'}
    st1 = mid_run_states()
    ev1 = events_for(st1, 'order-1', 'Order 1', 'Llama 3.1 8B')
    council_rows = council_records()
    snap1 = build_order('order-1', {'name': 'Order 1 · Llama 3.1 8B at 20,000 tokens/s', 'status': 'running',
                                    'note': 'Waiting on sign-access.', 'form': form1}, st1, ev1, council_rows)
    st2 = pilot_states()
    ev2 = events_for(st2, 'order-2', 'Pilot', '2-layer MLP (tiny test model)')
    build_order('order-2', {'name': 'Pilot · tiny model on IHP SG13G2', 'status': 'paused',
                            'note': 'Paused by a person.', 'form': form2}, st2, ev2, [])
    write('orders.json', [
        {'id': 'order-1', 'name': 'Order 1 · Llama 3.1 8B at 20,000 tokens/s', 'status': 'running', 'created_at': T0,
         'counts': counts_of(snap1), 'tasks': len(TASKS)},
        {'id': 'order-2', 'name': 'Pilot · tiny model on IHP SG13G2', 'status': 'paused', 'created_at': T0 + 3600,
         'counts': counts_of(snapshot_tasks(st2)), 'tasks': len(TASKS)}])
    print('wrote mock API under', API)
    print('order-1 counts', counts_of(snap1), 'events', len(ev1))


if __name__ == '__main__':
    main()
