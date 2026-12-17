"""monero-lane.py's reads of a role's own wallet on the wallet-rpc it shares
with its Node: the Node's Monero tools close or switch the open wallet at any
moment (the 178c1969 full run's xmr-kill-maker: "No wallet file" between the
open and the read), so a read is made again until one ran on the role's wallet
throughout, a bounded number of times."""
import importlib.util
import pathlib
import subprocess
import unittest
from unittest.mock import patch

SCRIPT = pathlib.Path(__file__).resolve().parents[1] / 'scripts' / 'monero-lane.py'
LANE = {'LEZ_MONERO': '1', 'LEZ_CONTAINER_PREFIX': 'lez', 'LEZ_LANE_RUNTIME': 'runtime', 'LEZ_LANE': '1',
        'LEZ_MONEROD_PORT': '18081', 'LEZ_XMR_FUNDING_WALLET_PORT': '18083'}


def load():
    environment = b'\0'.join(f'{k}={v}'.encode() for k, v in LANE.items())
    names = subprocess.CompletedProcess([], 0, stdout=environment, stderr=b'')
    with patch.object(subprocess, 'run', lambda *a, **k: names):
        spec = importlib.util.spec_from_file_location('monero_lane', SCRIPT)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
    return module


lane = load()
NO_WALLET = '{"code": -13, "message": "No wallet file"}'


class RoleWallet:
    """A role's wallet-rpc whose Node takes the wallet away on the calls listed
    in `taken` (by call number): closes it (-13) or opens a swap's wallet."""

    def __init__(self, taken=None):
        self.taken = taken or {}
        self.calls = []
        self.open = None

    def __call__(self, where, method, params=None):
        self.calls.append(method)
        action = self.taken.get(len(self.calls))
        if action == 'close':
            self.open = None
        elif action == 'switch':
            self.open = 'swap'
        if method == 'open_wallet':
            self.open = params['filename']
            return {}
        if self.open is None:
            raise lane.Failure(f'{where} {method}: {NO_WALLET}')
        if method == 'get_address':
            return {'address': f'{self.open}-address'}
        if method == 'get_balance':
            return {'balance': 7 if self.open == 'maker' else 99, 'unlocked_balance': 7}
        if method == 'get_transfers':
            return {'in': [], 'out': []}
        return {}


class RoleRead(unittest.TestCase):
    def balance(self, wallet):
        logged = []
        with patch.object(lane, 'call', wallet), patch.object(lane, 'wait_ready', lambda where: None), \
                patch.object(lane, 'log', logged.append), patch.object(lane.time, 'sleep', lambda s: None):
            return lane.balance('maker'), logged

    def test_an_undisturbed_read_is_made_once(self):
        wallet = RoleWallet()
        result, logged = self.balance(wallet)
        self.assertEqual(result['balance'], 7)
        self.assertEqual(wallet.calls.count('open_wallet'), 1)
        self.assertEqual(logged, [])

    def test_a_wallet_closed_during_the_read_is_read_again(self):
        # the xmr-kill-maker failure: closed between the open and get_address
        wallet = RoleWallet({2: 'close'})
        result, logged = self.balance(wallet)
        self.assertEqual(result['balance'], 7)
        self.assertEqual(wallet.calls.count('open_wallet'), 2)
        self.assertIn('reading again', logged[0])

    def test_a_wallet_switched_during_the_read_is_not_reported(self):
        # a swap's wallet opened before get_balance: its 99 is never returned
        wallet = RoleWallet({4: 'switch'})
        result, logged = self.balance(wallet)
        self.assertEqual(result['balance'], 7)
        self.assertIn('another wallet was opened', logged[0])

    def test_a_wallet_taken_on_every_read_fails_on_the_bound(self):
        wallet = RoleWallet({n: 'close' for n in range(2, 200, 2)})
        with self.assertRaises(lane.Failure) as failed:
            self.balance(wallet)
        self.assertIn(f'each of {lane.ROLE_READ_ATTEMPTS} reads', str(failed.exception))
        self.assertEqual(wallet.calls.count('open_wallet'), lane.ROLE_READ_ATTEMPTS)

    def test_any_other_failure_ends_the_read(self):
        wallet = RoleWallet()

        def broken(where, method, params=None):
            if method == 'refresh':
                raise lane.Failure(f'{where} refresh: {{"code": -1, "message": "daemon is busy"}}')
            return wallet(where, method, params)
        with self.assertRaises(lane.Failure) as failed:
            self.balance(broken)
        self.assertIn('daemon is busy', str(failed.exception))


if __name__ == '__main__':
    unittest.main()
