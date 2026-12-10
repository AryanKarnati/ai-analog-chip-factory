#!/usr/bin/env python3
"""Build parallel/index.html from src/: the shell, the data, and each view's CSS and JS.

usage: python3 build.py [out.html]   (default: index.html next to this file)
A missing view file is left out, so either view can be built and tested alone.
"""
import json, os, re, subprocess, sys

HERE = os.path.dirname(os.path.abspath(__file__))
SRC = os.path.join(HERE, 'src')


def read(name):
    p = os.path.join(SRC, name)
    return open(p, encoding='utf-8').read() if os.path.exists(p) else ''


def main():
    r = subprocess.run([sys.executable, os.path.join(SRC, 'make_data.py'), '--quiet'], capture_output=True, text=True)
    if r.returncode:
        sys.exit('data check failed:\n' + r.stdout + r.stderr)
    data = json.load(open(os.path.join(SRC, 'data.json'), encoding='utf-8'))
    blob = json.dumps(data, ensure_ascii=False, separators=(',', ':')).replace('</', '<\\/')
    shell = read('shell.html')
    parts = {}
    for key, name in (('GRAPH_CSS', 'graph.css'), ('DIAG_CSS', 'diagrams.css'), ('GRAPH_JS', 'graph.js'), ('DIAG_JS', 'diagrams.js')):
        txt = read(name)
        if re.search(r'</(script|style)', txt, re.I):
            sys.exit(f'{name} contains a closing </script> or </style> tag; split the string')
        if name.endswith('.js') and txt:
            txt = txt + f'\n//# sourceURL={name}\n'
        parts[key] = txt
    out = (shell.replace('__DATA__', blob)
                .replace('/*__GRAPH_CSS__*/', parts['GRAPH_CSS'])
                .replace('/*__DIAG_CSS__*/', parts['DIAG_CSS'])
                .replace('/*__GRAPH_JS__*/', parts['GRAPH_JS'])
                .replace('/*__DIAG_JS__*/', parts['DIAG_JS']))
    dst = sys.argv[1] if len(sys.argv) > 1 else os.path.join(HERE, 'index.html')
    open(dst, 'w', encoding='utf-8').write(out)
    print(f'built {dst} ({len(out.encode("utf-8")):,} bytes; graph.js {len(parts["GRAPH_JS"]):,}, diagrams.js {len(parts["DIAG_JS"]):,})')


if __name__ == '__main__':
    main()
