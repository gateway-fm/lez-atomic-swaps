"""The tools image's LEZ wallet scripts (images/lez-wallet-module) against
lez_core 0.8.0 (+ deploy/builder/patches/logos-execution-zone-module).

logoscore (/opt/logoscore/AppRun), curl and socat are replaced by fakes; the
scripts run from a copy whose fixed paths point at them. Nothing here needs a
stack or the image.
"""
import json
import os
import pathlib
import shutil
import stat
import subprocess
import tempfile
import unittest

IMAGE = pathlib.Path(__file__).resolve().parents[1] / 'images' / 'lez-wallet-module'
ACCOUNT = 'ab' * 32
ZONE = 'cd' * 32
OTHER = 'ef' * 32

# logoscore: logs every call to $CALLS and answers lez_core as 0.8.0-sign.1
# does; FAKE_SIGN is what sign_public_transaction_message returns.
FAKE_LOGOSCORE = r'''#!/usr/bin/env python3
import functools, json, os, sys
json.dumps = functools.partial(json.dumps, separators=(",", ":"))
args = sys.argv[1:]
with open(os.environ["CALLS"], "a") as log:
    log.write(json.dumps(args) + "\n")
def ok(result):
    print(json.dumps({"status": "ok", "result": result}))
if args[0] == "daemon":
    import time; time.sleep(3)
elif args[0] == "load-module":
    print(json.dumps({"status": "ok", "module": "lez_core", "version": "0.8.0-sign.1"}))
elif args[0] == "call":
    method = args[2]
    state = os.path.join(os.environ["FAKE_DIR"], "imported")
    if method == "create_new":
        ok("mnemonic words")
    elif method == "list_accounts":
        accounts = [{"account_id": "11" * 32, "is_public": True}]
        if os.path.exists(state):
            accounts.append({"account_id": os.environ["FAKE_ACCOUNT"].upper(), "is_public": True})
        ok(accounts)
    elif method == "import_public_account":
        open(state, "w").close(); ok(0)
    elif method == "sign_public_transaction_message":
        ok(os.environ["FAKE_SIGN"])
    elif method == "get_balance":
        ok("1000")
    elif method == "transfer_public":
        ok(json.dumps({"success": True, "tx_hash": "AA" * 32, "error": ""}))
    else:
        print(json.dumps({"status": "error"})); sys.exit(1)
'''

# curl: the sequencer and the indexer of one chain in zone FAKE_ZONE.
FAKE_CURL = r'''#!/usr/bin/env python3
import json, os, sys
body = json.loads(sys.argv[sys.argv.index("-d") + 1])
m = body["method"]
answers = {"getZoneId": os.environ["FAKE_ZONE"], "getLastBlockId": 40, "getLastFinalizedBlockId": 37,
           "getTransactionReceipt": {"success": True, "fee": {"gas_exec": 1, "gas_stor": 2, "fee_base": 3, "tip": 0, "refund": 0}}}
print(json.dumps({"jsonrpc": "2.0", "id": 1, "result": answers.get(m)}))
'''


def executable(path, text):
    path.write_text(text)
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


class WalletTools(unittest.TestCase):
    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        self.bin = self.tmp / 'bin'
        self.bin.mkdir()
        executable(self.bin / 'AppRun', FAKE_LOGOSCORE)
        executable(self.bin / 'curl', FAKE_CURL)
        lib = self.tmp / 'wallet-lib.sh'
        lib.write_text((IMAGE / 'wallet-lib.sh').read_text().replace('L=/opt/logoscore/AppRun', f'L={self.bin}/AppRun'))
        for script in ('signer.sh', 'heartbeat.sh', 'transfer.sh'):
            executable(self.tmp / script, (IMAGE / script).read_text()
                       .replace('/usr/local/lib/lez-wallet-lib.sh', str(lib))
                       .replace('/usr/local/bin/lez-wallet-signer', str(self.tmp / 'signer.sh')))
        self.key = self.tmp / 'lez-signer.key'
        self.key.write_text('12' * 32 + '\n')
        self.key.chmod(0o600)
        self.calls = self.tmp / 'calls.log'

    def env(self, **extra):
        return {**os.environ, 'PATH': f'{self.bin}:{os.environ["PATH"]}', 'CALLS': str(self.calls),
                'FAKE_DIR': str(self.tmp), 'FAKE_ACCOUNT': ACCOUNT, 'FAKE_ZONE': ZONE, 'TMPDIR': str(self.tmp),
                'FAKE_SIGN': json.dumps({'auth_data': '01' * 97, 'next': '00' + '02' * 32}), **extra}

    def logged(self):
        return [json.loads(line) for line in self.calls.read_text().splitlines()] if self.calls.exists() else []

    def serve_one(self, request, **extra):
        run = subprocess.run(['bash', str(self.tmp / 'signer.sh'), '--serve-one', ACCOUNT], input=request + '\n',
                             capture_output=True, text=True, env=self.env(**extra))
        return json.loads(run.stdout)

    def test_a_message_for_the_held_account_gets_the_wallets_witness_entry(self):
        reply = self.serve_one(json.dumps({'account_id': ACCOUNT.upper(), 'message': '0A0b0c'}))
        self.assertEqual(reply, {'auth_data': '01' * 97, 'next': '00' + '02' * 32})
        self.assertIn(['call', 'lez_core', 'sign_public_transaction_message', f'str:{ACCOUNT}', 'str:0a0b0c'], self.logged())

    def test_requests_the_signer_cannot_take_are_refused_unsigned(self):
        for request, error in ((json.dumps({'account_id': OTHER, 'message': '0a'}), 'another account'),
                               (json.dumps({'account_id': ACCOUNT, 'message': '0a0'}), 'the request must be'),
                               (json.dumps({'account_id': ACCOUNT, 'message_hash': '0a' * 32}), 'the request must be')):
            self.assertIn(error, self.serve_one(request)['error'])
        self.assertEqual(self.logged(), [])

    def test_a_wallet_error_is_passed_on_and_no_entry_is_made_up(self):
        reply = self.serve_one(json.dumps({'account_id': ACCOUNT, 'message': '0a'}),
                               FAKE_SIGN=json.dumps({'error': 'sign_public_transaction_message: wallet FFI error 7'}))
        self.assertEqual(reply, {'error': 'sign_public_transaction_message: wallet FFI error 7'})

    def start_wallet(self, zone=''):
        script = f'source {self.tmp}/wallet-lib.sh; wallet_start http://sequencer:3040 {self.key} "{zone}"; ' \
                 'jq -c . "$WALLET_DIR/wallet_config.json"; echo "$WALLET_ACCOUNT $WALLET_ZONE $WALLET_VERSION"'
        return subprocess.run(['bash', '-c', script], capture_output=True, text=True, env=self.env())

    def test_the_wallet_signs_for_the_zone_the_sequencer_serves(self):
        run = self.start_wallet()
        self.assertEqual(run.returncode, 0, run.stderr)
        config_line, facts = run.stdout.strip().splitlines()
        config = json.loads(config_line)
        self.assertEqual(config['sequencer'], {'sequencer_addr': 'http://sequencer:3040'})
        self.assertEqual(config['zone_id'], ZONE)
        self.assertEqual(facts, f'{ACCOUNT} {ZONE} 0.8.0-sign.1')
        create = next(call for call in self.logged() if call[:3] == ['call', 'lez_core', 'create_new'])
        # create_new(config_path, storage_path, password, force_rpc): the wallet uses the sequencer's RPC
        self.assertEqual(len(create), 7)
        self.assertEqual(create[-1], 'true')
        self.assertIn(['call', 'lez_core', 'import_public_account', 'str:' + '12' * 32], self.logged())

    def test_a_sequencer_of_another_zone_is_refused(self):
        run = self.start_wallet(zone=OTHER)
        self.assertNotEqual(run.returncode, 0)
        self.assertIn(f'serves zone {ZONE}, not {OTHER}', run.stderr)
        self.assertEqual(self.logged(), [])

    def test_the_heartbeat_sends_a_native_transfer_and_records_its_receipt(self):
        status = self.tmp / 'status.json'
        proc = subprocess.Popen(['bash', str(self.tmp / 'heartbeat.sh'), '--sequencer-url', 'http://sequencer:3040',
                                 '--indexer-url', 'http://indexer:8779', '--private-key-file', str(self.key),
                                 '--recipient-account-id', OTHER, '--zone-id', ZONE, '--interval-seconds', '20',
                                 '--stall-seconds', '60', '--status-file', str(status)],
                                env=self.env(), stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        try:
            for _ in range(200):
                if status.exists():
                    break
                subprocess.run(['sleep', '0.1'])
        finally:
            proc.terminate()
            proc.communicate(timeout=30)
        record = json.loads(status.read_text())
        self.assertEqual(record['zone_id'], ZONE)
        self.assertEqual(record['last_transaction_id'], 'aa' * 32)
        self.assertTrue(record['last_transaction_included'])
        self.assertEqual(record['last_transaction_receipt']['success'], True)
        self.assertEqual((record['tip'], record['finalized']), (40, 37))
        transfer = next(call for call in self.logged() if call[:3] == ['call', 'lez_core', 'transfer_public'])
        amount = '01' + '00' * 15
        self.assertEqual(transfer[3:], [f'str:{ACCOUNT}', f'str:{OTHER}', f'str:{amount}', 'str:', 'false'])

    def test_a_funding_transfer_is_reported_once_its_receipt_succeeded_and_it_is_final(self):
        run = subprocess.run(['bash', str(self.tmp / 'transfer.sh'), '--sequencer-url', 'http://sequencer:3040',
                              '--indexer-url', 'http://indexer:8779', '--private-key-file', str(self.key),
                              '--recipient-account-id', OTHER, '--amount', '1000000000000', '--zone-id', ZONE],
                             capture_output=True, text=True, env=self.env(), timeout=120)
        self.assertEqual(run.returncode, 0, run.stderr)
        record = json.loads(run.stdout)
        self.assertEqual((record['transaction_id'], record['amount'], record['zone_id'], record['finalized']),
                         ('aa' * 32, 10 ** 12, ZONE, True))
        self.assertTrue(record['receipt']['success'])
        transfer = next(call for call in self.logged() if call[:3] == ['call', 'lez_core', 'transfer_public'])
        self.assertEqual(transfer[3:6], [f'str:{ACCOUNT}', f'str:{OTHER}', 'str:' + (10 ** 12).to_bytes(16, 'little').hex()])

    def test_a_reverted_funding_transfer_reports_nothing(self):
        curl = (self.bin / 'curl').read_text().replace('"success": True', '"success": False')
        (self.bin / 'curl').write_text(curl)
        run = subprocess.run(['bash', str(self.tmp / 'transfer.sh'), '--sequencer-url', 'http://sequencer:3040',
                              '--indexer-url', 'http://indexer:8779', '--private-key-file', str(self.key),
                              '--recipient-account-id', OTHER, '--amount', '5'],
                             capture_output=True, text=True, env=self.env(), timeout=120)
        self.assertNotEqual(run.returncode, 0)
        self.assertEqual(run.stdout, '')
        self.assertIn('reverted', run.stderr)

    def test_the_image_carries_the_v0_4_tools_and_no_vault_claim(self):
        dockerfile = (IMAGE / 'Dockerfile').read_text()
        self.assertIn('COPY --chmod=0555 lez-escrow-deployer lez-genesis-identity /usr/local/bin/', dockerfile)
        self.assertNotIn('vault', dockerfile)
        self.assertFalse((IMAGE / 'vault-claim.sh').exists())
        self.assertNotIn('authenticated', (IMAGE / 'heartbeat.sh').read_text())


if __name__ == '__main__':
    unittest.main()
