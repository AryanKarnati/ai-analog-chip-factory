#!/usr/bin/env python3
"""A tiny stand-in for the real server, for testing the dashboard without the factory engine.

usage: python3 web/mock/serve.py [port]        (default 8799; the real server uses 8765)

Routes (same paths as DESIGN.md section 8.2):
  /                         -> web/index.html            /web/*            -> web/*
  /live/graph.html          -> web/graph.html            /blueprint-src/*  -> parallel/src/*
  /blueprint/               -> parallel/index.html
  GET /api/...              -> web/mock/api/<path>.json (or .txt), made by web/mock/gen.py
                               the snapshot honours ?after=N like the real server
  POST / PUT                -> {"ok": true}; POST /api/orders -> {"ok": true, "id": "order-3"};
                               POST .../sign/sign-tapeout -> 409 (so the calm error line can be seen)
"""
import json
import mimetypes
import os
import re
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, unquote, urlsplit

HERE = os.path.dirname(os.path.abspath(__file__))
WEB = os.path.dirname(HERE)
ROOT = os.path.dirname(WEB)
API = os.path.join(HERE, 'api')
SRC = os.path.join(ROOT, 'parallel', 'src')
BLUEPRINT = os.path.join(ROOT, 'parallel', 'index.html')
SNAPSHOT = re.compile(r'^/api/orders/[^/]+/snapshot$')


def inside(base, rel):
    p = os.path.realpath(os.path.join(base, rel))
    return p if p.startswith(os.path.realpath(base) + os.sep) or p == os.path.realpath(base) else None


class Handler(BaseHTTPRequestHandler):
    server_version = 'mock-factory/0.1'

    def log_message(self, fmt, *args):
        sys.stderr.write('%s %s\n' % (self.command, self.path))

    def send_bytes(self, code, body, ctype):
        self.send_response(code)
        self.send_header('Content-Type', ctype)
        self.send_header('Content-Length', str(len(body)))
        self.send_header('Cache-Control', 'no-store')
        self.end_headers()
        if self.command != 'HEAD':
            self.wfile.write(body)

    def send_json(self, code, obj):
        self.send_bytes(code, json.dumps(obj, ensure_ascii=False).encode('utf-8'), 'application/json; charset=utf-8')

    def send_file(self, path):
        if not os.path.isfile(path):
            return self.not_found()
        ctype = mimetypes.guess_type(path)[0] or 'application/octet-stream'
        if path.endswith('.js'):
            ctype = 'application/javascript'
        with open(path, 'rb') as f:
            self.send_bytes(200, f.read(), ctype + ('; charset=utf-8' if ctype.startswith('text/') or ctype.endswith('javascript') else ''))

    def do_GET(self):
        parts = urlsplit(self.path)
        path = unquote(parts.path)
        query = parse_qs(parts.query)
        if path == '/':
            return self.send_file(os.path.join(WEB, 'index.html'))
        if path == '/blueprint/':
            return self.send_file(BLUEPRINT)
        if path == '/live/graph.html':
            return self.send_file(os.path.join(WEB, 'graph.html'))
        if path.startswith('/web/'):
            p = inside(WEB, path[len('/web/'):])
            return self.send_file(p) if p and os.path.isfile(p) else self.not_found()
        if path.startswith('/blueprint-src/'):
            p = inside(SRC, path[len('/blueprint-src/'):])
            return self.send_file(p) if p and os.path.isfile(p) else self.not_found()
        if path.startswith('/api/'):
            return self.api_get(path, query)
        return self.not_found()

    def api_get(self, path, query):
        rel = path[len('/api/'):].strip('/')
        for ext, ctype in (('.json', 'application/json; charset=utf-8'), ('.txt', 'text/plain; charset=utf-8')):
            p = inside(API, rel + ext)
            if p and os.path.isfile(p):
                if SNAPSHOT.match(path):
                    return self.send_snapshot(p, query)
                with open(p, 'rb') as f:
                    return self.send_bytes(200, f.read(), ctype)
        return self.send_json(404, {'detail': 'Not in the mock: ' + path})

    def send_snapshot(self, p, query):
        snap = json.load(open(p, encoding='utf-8'))
        after = int((query.get('after') or ['0'])[0] or 0)
        snap['events'] = [e for e in snap.get('events', []) if e.get('id', 0) > after][:200]
        self.send_json(200, snap)

    def read_body(self):
        n = int(self.headers.get('Content-Length') or 0)
        return self.rfile.read(n) if n else b''

    def do_POST(self):
        path = unquote(urlsplit(self.path).path)
        self.read_body()
        if path == '/api/orders':
            return self.send_json(200, {'ok': True, 'id': 'order-3'})
        if re.match(r'^/api/orders/[^/]+/sign/sign-tapeout$', path):
            return self.send_json(409, {'detail': 'predict-lock is rerunning. Sign once it posts again.'})
        if path.startswith('/api/'):
            return self.send_json(200, {'ok': True})
        return self.not_found()

    def do_PUT(self):
        self.read_body()
        return self.send_json(200, {'ok': True})

    def not_found(self):
        self.send_json(404, {'detail': 'Not found in the mock.'})


def main():
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 8799
    srv = ThreadingHTTPServer(('127.0.0.1', port), Handler)
    print(f'mock factory on http://127.0.0.1:{port}/', file=sys.stderr)
    srv.serve_forever()


if __name__ == '__main__':
    main()
