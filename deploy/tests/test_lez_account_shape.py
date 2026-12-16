"""The devnet harness reads LEZ v0.4.1 accounts: getAccount (sequencer:
actor states as byte arrays; indexer: base64) and getAccountAtBlock carry
{nonce, data: {actor_states}}, the native balance being the 16-byte
little-endian state under the native token program. The v0.2 shape
({balance, nonce}) is gone. The JSON below is what the lez04 devnet's
services answered for a genesis-funded account."""

import importlib.util
import os
import pathlib
import unittest
from unittest.mock import patch

ROOT = pathlib.Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / 'deploy/scripts'
NATIVE = '1' * 32


def load():
    clean = {k: v for k, v in os.environ.items() if not k.startswith('LEZ_')}
    with patch.dict(os.environ, clean, clear=True):
        spec = importlib.util.spec_from_file_location('node_e2e_shape', SCRIPTS / 'node-e2e.py')
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
    return module


e2e = load()


class AccountShape(unittest.TestCase):
    def test_the_sequencers_and_the_indexers_encodings(self):
        sequencer = {'nonce': 0, 'data': {'actor_states': {NATIVE: [0, 16, 165, 212, 232] + [0] * 11}}}
        indexer = {'nonce': 3, 'data': {'actor_states': {NATIVE: 'ABCl1OgAAAAAAAAAAAAAAA=='}}}
        self.assertEqual(e2e.lez_native_balance_and_nonce(sequencer), (1_000_000_000_000, 0))
        self.assertEqual(e2e.lez_native_balance_and_nonce(indexer), (1_000_000_000_000, 3))

    def test_no_native_state_and_an_unknown_account(self):
        other = {'nonce': 4, 'data': {'actor_states': {'7NETSts1DqojGHKFPcz76LkiBexzy4hJ2TQVAa2c9BvE': 'AQID'}}}
        self.assertEqual(e2e.lez_native_balance_and_nonce(other), (0, 4))
        self.assertEqual(e2e.lez_native_balance_and_nonce(None), (0, 0))

    def test_the_v02_shape_is_refused(self):
        with self.assertRaises(e2e.Failure):
            e2e.lez_native_balance_and_nonce({'balance': 5, 'nonce': 1})

    def test_the_readers_use_it(self):
        harness = (SCRIPTS / 'node-e2e.py').read_text()
        self.assertNotIn('["result"]["balance"]', harness)
        self.assertNotIn('["result"]["nonce"]', harness)
        evidence = (SCRIPTS / 'record-evidence.py').read_text()
        self.assertNotIn("['height', height])['balance']", evidence)
        self.assertIn("E.lez_native_balance_and_nonce(\n                    X.indexer('getAccountAtBlock'", evidence)
        vm = (ROOT / 'scripts/run-maker-node-systemd-vm.sh').read_text()
        self.assertNotIn('"getAccount\\\\",', vm)
        self.assertIn('getAccountSummary', vm)


if __name__ == '__main__':
    unittest.main()
