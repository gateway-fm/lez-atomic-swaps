"""scripts/chat-registry.py serves the three calls chat_module 0.4.0's
client makes (ADR 0230): an account's signed log by address, and a device's
key package by device key; it keeps the last of each and refuses what does
not have the client's shape."""

import base64
import http.client
import importlib.util
import json
import pathlib
import threading
import unittest

SCRIPT = pathlib.Path(__file__).resolve().parents[1] / 'scripts' / 'chat-registry.py'
spec = importlib.util.spec_from_file_location('chat_registry', SCRIPT)
chat_registry = importlib.util.module_from_spec(spec)
spec.loader.exec_module(chat_registry)

ADDR = 'ab' * 32
DEVICE = 'cd' * 32


def keypackage(device=DEVICE, payload=b'\x01' * 8 + b'key package', signature=b'\x02' * 64):
    return json.dumps({'device_id': device, 'payload': base64.b64encode(payload).decode(),
                       'signature': base64.b64encode(signature).decode()})


class Registry(unittest.TestCase):
    def setUp(self):
        self.server = chat_registry.serve('127.0.0.1', 0)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)

    def call(self, method, path, body=None, content_type='application/octet-stream'):
        connection = http.client.HTTPConnection('127.0.0.1', self.server.server_address[1], timeout=5)
        headers = {'Content-Type': content_type} if body is not None else {}
        connection.request(method, path, body=body, headers=headers)
        response = connection.getresponse()
        result = response.status, response.read()
        connection.close()
        return result

    def test_an_account_log_reads_back_as_posted_the_last_one_kept(self):
        self.assertEqual(self.call('GET', f'/v1/account/{ADDR}')[0], 404)
        self.assertEqual(self.call('POST', f'/v1/account/{ADDR}', b'first log')[0], 200)
        self.assertEqual(self.call('POST', f'/v1/account/{ADDR}', b'second log')[0], 200)
        self.assertEqual(self.call('GET', f'/v1/account/{ADDR}'), (200, b'second log'))
        self.assertEqual(self.call('GET', f'/v1/account/{"ef" * 32}')[0], 404)

    def test_a_key_package_reads_back_as_the_client_parses_it(self):
        self.assertEqual(self.call('GET', f'/v0/keypackage/{DEVICE}')[0], 404)
        self.assertEqual(self.call('POST', '/v0/keypackage', keypackage(), 'application/json')[0], 200)
        status, body = self.call('GET', f'/v0/keypackage/{DEVICE}')
        self.assertEqual(status, 200)
        fetched = json.loads(body)
        self.assertEqual(set(fetched), {'payload', 'signature'})
        self.assertEqual(base64.b64decode(fetched['payload']), b'\x01' * 8 + b'key package')
        self.assertEqual(base64.b64decode(fetched['signature']), b'\x02' * 64)

    def test_what_has_not_the_clients_shape_is_refused(self):
        for body in (keypackage(device='CD' * 32), keypackage(device='cd' * 31), keypackage(signature=b'\x02' * 63),
                     keypackage(payload=b'\x01' * 8), '{}', 'not json',
                     json.dumps({'device_id': DEVICE, 'payload': '!!', 'signature': 'AA=='})):
            self.assertEqual(self.call('POST', '/v0/keypackage', body, 'application/json')[0], 400, body)
        self.assertEqual(self.call('GET', f'/v0/keypackage/{DEVICE}')[0], 404)
        oversized = b'x' * (chat_registry.MAX_ACCOUNT_LOG_BYTES + 1)
        self.assertEqual(self.call('POST', f'/v1/account/{ADDR}', oversized)[0], 400)
        self.assertEqual(self.call('POST', f'/v1/account/{ADDR}', b'')[0], 400)
        for path in ('/v1/account/xyz', f'/v1/account/{ADDR}/more', '/v2/keypackage', '/', f'/v0/keypackage/{ADDR}x'):
            self.assertEqual(self.call('GET', path)[0], 404, path)
        self.assertEqual(self.call('POST', f'/v0/keypackage/{DEVICE}', keypackage(), 'application/json')[0], 404)


if __name__ == '__main__':
    unittest.main()
