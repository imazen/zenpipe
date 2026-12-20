#!/usr/bin/env python3
"""Threaded dev server for the zenpipe demo & Media Lab.

Pass --coop to enable Cross-Origin-Opener-Policy / Cross-Origin-Embedder-Policy
for SharedArrayBuffer atomic cancellation and threaded WASM. Also proxies
`/picsum/<id>/<w>/<h>` same-origin with CORP headers so sample photographs
load cleanly under COOP/COEP.
"""
import collections
import http.server
import re
import sys
import threading
import urllib.request

enable_coop = '--coop' in sys.argv
_PICSUM_RE = re.compile(r'^/picsum/(\d{1,5})/(\d{2,4})/(\d{2,4})$')
_CACHE_LOCK = threading.Lock()
_PICSUM_CACHE = collections.OrderedDict()
_MAX_CACHE = 32


class Handler(http.server.SimpleHTTPRequestHandler):
    def end_headers(self):
        if enable_coop:
            self.send_header('Cross-Origin-Opener-Policy', 'same-origin')
            self.send_header('Cross-Origin-Embedder-Policy', 'require-corp')
            self.send_header('Cross-Origin-Resource-Policy', 'same-origin')
        super().end_headers()

    def do_GET(self):
        m = _PICSUM_RE.match(self.path.split('?', 1)[0])
        if m:
            pid, w, h = m.groups()
            key = (pid, w, h)
            data = None
            with _CACHE_LOCK:
                data = _PICSUM_CACHE.get(key)
                if data is not None:
                    _PICSUM_CACHE.move_to_end(key)
            if data is None:
                url = f'https://picsum.photos/id/{pid}/{w}/{h}'
                try:
                    req = urllib.request.Request(url, headers={'User-Agent': 'zenpipe-demo/1.0'})
                    with urllib.request.urlopen(req, timeout=10) as resp:
                        data = resp.read()
                    with _CACHE_LOCK:
                        _PICSUM_CACHE[key] = data
                        while len(_PICSUM_CACHE) > _MAX_CACHE:
                            _PICSUM_CACHE.popitem(last=False)
                except Exception as exc:
                    self.send_error(502, f'Picsum proxy failed: {exc}')
                    return
            self.send_response(200)
            self.send_header('Content-Type', 'image/jpeg')
            self.send_header('Content-Length', str(len(data)))
            self.send_header('Cache-Control', 'public, max-age=3600')
            self.end_headers()
            self.wfile.write(data)
            return
        super().do_GET()

    def log_message(self, fmt, *args):
        # Keep daemon logs quiet unless error status
        if len(args) >= 2 and str(args[1]).startswith(('4', '5')):
            super().log_message(fmt, *args)


_port_args = [a for a in sys.argv[1:] if a != '--coop']
port = int(_port_args[0]) if _port_args else 3847
coop_status = 'COOP/COEP enabled' if enable_coop else 'no COOP/COEP'
print(f'Serving at http://0.0.0.0:{port}/ ({coop_status})', flush=True)
http.server.ThreadingHTTPServer(('0.0.0.0', port), Handler).serve_forever()
