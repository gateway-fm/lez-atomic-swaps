#!/usr/bin/env python3
"""chat-registry.py: the devnet's contact registry for Chat (ADR 0230).

chat_module 0.4.0 publishes its account and its key package to a contact
registry when init() runs, and reads its peers' from it. Logos's public
registry is outside the devnet, so the Logos transport (compose.logos.yaml)
points both Basecamps at this one instead (LOGOS_CHAT_CONTACT_REGISTRY_URL).

It serves the three calls the client makes (logos-chat 25f062ab,
extensions/components/src/http_auth_client.rs and contact_registry/store.rs):

  POST /v1/account/<addr>   body: the account's signed log (octet-stream)
  GET  /v1/account/<addr>   the last log posted for <addr>, or 404
  POST /v0/keypackage       JSON {device_id, payload, signature}
  GET  /v0/keypackage/<id>  JSON {payload, signature} last posted for <id>, or 404

It is a store and nothing more: it keeps the last entry posted for each
account and device, in memory, and checks no signature. The client checks
every log and key package it reads against the account address or device key
it asked for (AccountRecord::new, ContactRegistry::retrieve), so a store
cannot make a client accept what its owner did not sign; it can only lose or
withhold it. That is what Logos's registry is to a client too. It differs from
Logos's registry in what it refuses on write: nothing that has the right shape.
"""

import argparse
import base64
import binascii
import json
import re
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

# logos-chat: MAX_ARTIFACT_BYTES = 64 + MAX_PAYLOAD_BYTES (128 KiB)
MAX_ACCOUNT_LOG_BYTES = 64 + 128 * 1024
# a key-package submission: JSON around a base64 payload of the same bound
MAX_KEYPACKAGE_BODY_BYTES = 4 * MAX_ACCOUNT_LOG_BYTES
HEX32 = re.compile(r'^[0-9a-f]{64}$')


class Store:
    def __init__(self):
        self.lock = threading.Lock()
        self.accounts = {}
        self.keypackages = {}

    def put(self, table, key, value):
        with self.lock:
            getattr(self, table)[key] = value

    def get(self, table, key):
        with self.lock:
            return getattr(self, table).get(key)


def valid_keypackage(body):
    """The submission's fields as the client sends them, or None."""
    try:
        request = json.loads(body)
    except (ValueError, UnicodeDecodeError):
        return None
    if not isinstance(request, dict) or set(request) != {'device_id', 'payload', 'signature'}:
        return None
    device_id, payload, signature = request['device_id'], request['payload'], request['signature']
    if not all(isinstance(v, str) for v in (device_id, payload, signature)) or not HEX32.match(device_id):
        return None
    try:
        payload_bytes = base64.b64decode(payload, validate=True)
        signature_bytes = base64.b64decode(signature, validate=True)
    except (binascii.Error, ValueError):
        return None
    # the payload is an 8-byte timestamp then the key package
    if len(signature_bytes) != 64 or len(payload_bytes) <= 8:
        return None
    return device_id, {'payload': payload, 'signature': signature}


def handler_for(store):
    class Handler(BaseHTTPRequestHandler):
        protocol_version = 'HTTP/1.1'
        server_version = 'lez-devnet-chat-registry'

        def log_message(self, fmt, *args):
            sys.stderr.write('chat-registry: %s %s\n' % (self.address_string(), fmt % args))

        def reply(self, status, body=b'', content_type='text/plain'):
            self.send_response(status)
            if status >= 400:
                # a refused request's body may be left unread: never parse it
                # as the next request on this connection
                self.close_connection = True
                self.send_header('Connection', 'close')
            self.send_header('Content-Type', content_type)
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def body(self, limit):
            try:
                length = int(self.headers.get('Content-Length', ''))
            except ValueError:
                return None
            if length < 1 or length > limit:
                return None
            return self.rfile.read(length)

        def route(self):
            parts = self.path.split('/')
            # ['', 'v1', 'account', <addr>] / ['', 'v0', 'keypackage'(, <id>)]
            if len(parts) == 4 and parts[1:3] == ['v1', 'account'] and HEX32.match(parts[3]):
                return 'account', parts[3]
            if len(parts) == 3 and parts[1:] == ['v0', 'keypackage']:
                return 'keypackage', None
            if len(parts) == 4 and parts[1:3] == ['v0', 'keypackage'] and HEX32.match(parts[3]):
                return 'keypackage', parts[3]
            return None, None

        def do_GET(self):
            kind, key = self.route()
            if key is None:
                return self.reply(404, b'no such resource')
            if kind == 'account':
                log = store.get('accounts', key)
                return self.reply(200, log, 'application/octet-stream') if log else self.reply(404, b'no account')
            entry = store.get('keypackages', key)
            if entry is None:
                return self.reply(404, b'no key package')
            return self.reply(200, json.dumps(entry).encode(), 'application/json')

        def do_POST(self):
            kind, key = self.route()
            if kind == 'account' and key is not None:
                log = self.body(MAX_ACCOUNT_LOG_BYTES)
                if log is None:
                    return self.reply(400, b'an account log is 1 to %d bytes' % MAX_ACCOUNT_LOG_BYTES)
                store.put('accounts', key, log)
                return self.reply(200)
            if kind == 'keypackage' and key is None:
                body = self.body(MAX_KEYPACKAGE_BODY_BYTES)
                submission = valid_keypackage(body) if body is not None else None
                if submission is None:
                    return self.reply(400, b'a key package is {device_id, payload, signature}')
                store.put('keypackages', *submission)
                return self.reply(200)
            return self.reply(404, b'no such resource')

    return Handler


def serve(address, port):
    server = ThreadingHTTPServer((address, port), handler_for(Store()))
    server.daemon_threads = True
    return server


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('--listen-address', default='0.0.0.0')
    parser.add_argument('--port', type=int, default=7400)
    args = parser.parse_args()
    server = serve(args.listen_address, args.port)
    sys.stderr.write('chat-registry: listening on %s:%d\n' % (args.listen_address, args.port))
    server.serve_forever()


if __name__ == '__main__':
    main()
