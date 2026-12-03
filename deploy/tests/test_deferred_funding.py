"""Deferred funding (LEZ_BOOTSTRAP_DEFER_FUNDING): a wallet the genesis
leaves out holds nothing on the new chain, and the market bootstrap, run
again without it named, has funder-01 pay it its allocation with a native
transfer whose receipt reports success and which the indexer serves (final).
The zec-balance-refusal scenarios run on such a chain.

gen-config.sh runs against a stand-in genesis ceremony; market-bootstrap.sh
runs against fakes of curl, the deployer and lez-wallet-transfer; the
harness's check of the funding record runs on files.
"""
import importlib.util
import json
import os
import pathlib
import shutil
import stat
import subprocess
import tempfile
import unittest
from unittest.mock import patch

DEPLOY = pathlib.Path(__file__).resolve().parents[1]
SCRIPTS = DEPLOY / 'scripts'
IMAGE_ID = 'd0cebc709adc3b78dde805913247cbdccc9e3b55022903e8b8ab965f100fcc8d'
ZONE = 'a' * 64
WALLETS = ('maker-munich-01', 'maker-basel-02', 'taker-zurich-01', 'taker-limmat-02',
           'heartbeat-pulse-01', 'heartbeat-echo-02', 'escrow-deployer-01', 'funder-01')

CEREMONY = '''#!/bin/bash
printf 'eras:\\n  0: !V2\\ngenesis_block:\\n  made: 1\\n'
'''

# getAccountBalance answers 0 for the accounts named in FAKE_EMPTY until a
# funding record for them exists in FAKE_FUNDED (the fake transfer writes it).
FAKE_CURL = r'''#!/usr/bin/env python3
import json, os, sys
body = json.loads(sys.argv[sys.argv.index("-d") + 1])
m = body["method"]
if m == "getAccountBalance":
    account = body["params"][0]
    empty = os.environ.get("FAKE_EMPTY", "").split()
    funded = os.path.exists(os.path.join(os.environ["FAKE_FUNDED"], account))
    print(json.dumps({"result": 0 if account in empty and not funded else 1000000000000}))
elif m == "getZoneId":
    print(json.dumps({"result": os.environ["FAKE_ZONE"]}))
elif m == "getChannelId":
    print(json.dumps({"result": "c" * 64}))
elif m == "getBlockById":
    print(json.dumps({"result": {"header": {"hash": "b" * 64}}}))
else:
    sys.exit(22)
'''

FAKE_DEPLOYER = r'''#!/bin/sh
program='{"program_account_id":"Prog","program_account_id_hex":"''' + 'e' * 64 + r'''","image_id":"'"$ESCROW_IMAGE_ID"'","immutable":true,"first_segment":"s"}'
case "$1" in
  deploy) echo "{\"channel_id\":\"''' + 'c' * 64 + r'''\",\"payer_account_id\":\"p\",\"program\":$program,\"transactions\":[]}" ;;
  verify) echo "$program" ;;
esac
'''

# lez-wallet-transfer: records the call and marks the recipient funded (by
# its base58 id, which the fake curl asks for) unless FAKE_TRANSFER_REVERTS.
FAKE_TRANSFER = r'''#!/bin/bash
echo "transfer $*" >>"$CALLS"
while (( $# )); do case "$1" in --recipient-account-id) to="$2" ;; --amount) amount="$2" ;; --zone-id) zone="$2" ;; esac; shift 2; done
success=true; [[ -z "${FAKE_TRANSFER_REVERTS:-}" ]] || success=false
for f in "$MARKET_ROOT"/identities/*/identity.json; do
  [[ "$(jq -r .account_id_hex "$f")" == "$to" ]] && touch "$FAKE_FUNDED/$(jq -r .account_id "$f")"
done
echo "{\"transaction_id\":\"''' + 'd' * 64 + r'''\",\"sender\":\"f\",\"recipient\":\"$to\",\"amount\":$amount,\"zone_id\":\"$zone\",\"receipt\":{\"success\":$success},\"finalized\":true}"
'''


def executable(path, text):
    path.write_text(text)
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


class Workspace(unittest.TestCase):
    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        self.market = self.tmp / 'market'
        self.runtime = self.tmp / 'runtime'
        self.bin = self.tmp / 'bin'
        self.bin.mkdir()
        self.funded = self.tmp / 'funded'
        self.funded.mkdir()
        self.calls = self.tmp / 'calls.log'
        for i, wallet in enumerate(WALLETS):
            directory = self.market / 'identities' / wallet
            directory.mkdir(parents=True)
            identity = {'account_id': f'acct-{wallet}', 'account_id_hex': format(i + 1, '064x'),
                        'initial_key': '00' + format(i + 1, '064x')}
            (directory / 'identity.json').write_text(json.dumps(identity))
            (self.market / 'identities' / f'{wallet}.json').write_text(json.dumps(identity))
            (directory / 'lez-signer.key').write_text(format(i + 7, '064x') + '\n')

    def env(self, **extra):
        base = {k: v for k, v in os.environ.items() if not k.startswith('LEZ_')}
        return {**base, 'PATH': f'{self.bin}:{os.environ["PATH"]}', 'CALLS': str(self.calls),
                'FAKE_FUNDED': str(self.funded), 'FAKE_ZONE': ZONE, **extra}


class GenesisLeavesTheDeferredWalletOut(Workspace):
    def gen_config(self, **extra):
        executable(self.tmp / 'ceremony', CEREMONY)
        run = subprocess.run(['bash', str(SCRIPTS / 'gen-config.sh'), str(self.runtime)], capture_output=True, text=True,
                             env=self.env(LEZ_MARKET_ROOT=str(self.market), LEZ_WALLET_IDENTITIES=str(self.market / 'identities'),
                                          LEZ_BEDROCK_GENESIS_TOOL=str(self.tmp / 'ceremony'), **extra))
        self.assertEqual(run.returncode, 0, run.stderr)
        return run

    def funded_keys(self):
        actions = json.loads((self.runtime / 'config/sequencer_config.json').read_text())['genesis']['actions']
        return {a['supply_account']['recipient']['identified']['key']: a['supply_account']['balance'] for a in actions}

    def key(self, wallet):
        return '00' + format(WALLETS.index(wallet) + 1, '064x')

    def test_the_deferred_wallet_is_not_in_the_genesis_and_funder_01_holds_ten_allocations(self):
        run = self.gen_config(LEZ_BOOTSTRAP_DEFER_FUNDING='taker-zurich-01 maker-basel-02')
        keys = self.funded_keys()
        # created with nothing: a transfer to an account that does not exist reverts
        self.assertEqual(keys[self.key('taker-zurich-01')], 0)
        self.assertEqual(keys[self.key('maker-basel-02')], 0)
        self.assertEqual(keys[self.key('maker-munich-01')], 10 ** 12)
        self.assertEqual(keys[self.key('funder-01')], 10 ** 13)
        self.assertIn('taker-zurich-01: funded with nothing at genesis', run.stdout)
        env = (self.runtime / 'runtime.env').read_text()
        self.assertIn('LEZ_GENESIS_DEFERRED_FUNDING=taker-zurich-01,maker-basel-02\n', env)
        self.assertNotIn('LEZ_BOOTSTRAP_DEFER_FUNDING=', env)

    def test_two_deferred_wallets_leave_a_runtime_env_bash_can_source(self):
        # regress.sh's balance-refusal chain defers two wallets; up.sh, lanes.sh
        # and the harness source runtime.env with bash
        self.gen_config(LEZ_BOOTSTRAP_DEFER_FUNDING='taker-zurich-01 maker-basel-02')
        first = self.funded_keys()
        sourced = subprocess.run(['bash', '-c', 'set -ea; source "$1"; printf %s "$LEZ_GENESIS_DEFERRED_FUNDING"',
                                  'bash', str(self.runtime / 'runtime.env')], capture_output=True, text=True)
        self.assertEqual((sourced.returncode, sourced.stderr), (0, ''))
        self.assertEqual(sourced.stdout, 'taker-zurich-01,maker-basel-02')
        self.gen_config()
        self.assertEqual(self.funded_keys(), first)

    def test_a_standing_chain_keeps_what_its_genesis_deferred(self):
        self.gen_config(LEZ_BOOTSTRAP_DEFER_FUNDING='taker-zurich-01')
        first = self.funded_keys()
        self.gen_config()
        self.assertEqual(self.funded_keys(), first)

    def test_without_a_deferral_every_wallet_is_funded(self):
        self.gen_config()
        self.assertEqual(len(self.funded_keys()), len(WALLETS))


class TheBootstrapFundsWhatTheGenesisDeferred(Workspace):
    def bootstrap(self, **extra):
        executable(self.bin / 'curl', FAKE_CURL)
        executable(self.bin / 'deployer', FAKE_DEPLOYER)
        executable(self.bin / 'transfer', FAKE_TRANSFER)
        return subprocess.run(['bash', str(SCRIPTS / 'market-bootstrap.sh')], capture_output=True, text=True,
                              env=self.env(MARKET_ROOT=str(self.market), ESCROW_IMAGE_ID=IMAGE_ID,
                                           DEPLOYER=str(self.bin / 'deployer'), TRANSFER=str(self.bin / 'transfer'),
                                           FAKE_EMPTY='acct-taker-zurich-01', **extra))

    def transfers(self):
        return [line for line in (self.calls.read_text().splitlines() if self.calls.exists() else []) if line.startswith('transfer')]

    def test_a_named_wallet_stays_unfunded(self):
        run = self.bootstrap(LEZ_BOOTSTRAP_DEFER_FUNDING='taker-zurich-01')
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn('taker-zurich-01: acct-taker-zurich-01 holds nothing; its funding is deferred', run.stdout)
        self.assertEqual(self.transfers(), [])

    def test_run_again_funder_01_pays_it_its_allocation_and_the_record_is_kept(self):
        run = self.bootstrap(LEZ_WALLET_ALLOCATION='1000000000000')
        self.assertEqual(run.returncode, 0, run.stderr)
        transfer, = self.transfers()
        self.assertIn('/identities/funder-01/lez-signer.key', transfer)
        self.assertIn(f'--recipient-account-id {format(WALLETS.index("taker-zurich-01") + 1, "064x")}', transfer)
        self.assertIn('--amount 1000000000000', transfer)
        self.assertIn(f'--zone-id {ZONE}', transfer)
        record = json.loads((self.market / 'bootstrap/taker-zurich-01-funding.json').read_text())
        self.assertEqual((record['amount'], record['receipt']['success'], record['finalized']), (10 ** 12, True, True))
        self.assertIn('taker-zurich-01: funded by funder-01', run.stdout)

    def test_a_reverted_funding_stops_the_bootstrap(self):
        run = self.bootstrap(FAKE_TRANSFER_REVERTS='1')
        self.assertEqual(run.returncode, 2)
        self.assertIn('taker-zurich-01 funding record invalid', run.stderr)
        self.assertFalse((self.market / 'bootstrap/taker-zurich-01-funding.json').exists())
        self.assertFalse((self.market / 'market-bootstrap.env').exists())


class TheScenarioChecksTheFunding(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        spec = importlib.util.spec_from_file_location('node_e2e_funding', SCRIPTS / 'node-e2e.py')
        cls.e2e = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cls.e2e)

    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        (self.tmp / 'market/bootstrap').mkdir(parents=True)
        (self.tmp / 'runtime.env').write_text(f'LEZ_MARKET_ROOT={self.tmp / "market"}\n')
        (self.tmp / 'market-bootstrap.env').write_text(f'M3_POC_LEZ_ZONE_ID={ZONE}\n')

    def record(self, **fields):
        body = {'transaction_id': 'd' * 64, 'amount': 10 ** 12, 'sender': 'f', 'zone_id': ZONE,
                'receipt': {'success': True}, 'finalized': True, **fields}
        (self.tmp / 'market/bootstrap/taker-zurich-01-funding.json').write_text(json.dumps(body))

    def check(self):
        with patch.object(self.e2e, 'RUNTIME', self.tmp):
            return self.e2e.lez_deferred_funding('taker-zurich-01')

    def test_a_final_successful_transfer_of_this_chain_counts(self):
        self.record()
        self.assertEqual(self.check()['transaction_id'], 'd' * 64)

    def test_no_record_a_revert_an_unfinalized_or_another_chains_transfer_is_refused(self):
        with self.assertRaisesRegex(self.e2e.Failure, 'no funding record'):
            self.check()
        for fields in ({'receipt': {'success': False}}, {'finalized': False}, {'zone_id': 'f' * 64}):
            self.record(**fields)
            with self.assertRaises(self.e2e.Failure):
                self.check()


if __name__ == '__main__':
    unittest.main()
