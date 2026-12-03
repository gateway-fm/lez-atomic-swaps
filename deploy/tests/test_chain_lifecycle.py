"""Chain lifecycle contracts of the harness scripts (#113, #103 item 5).

down.sh --wipe retires the wiped chain's escrow deployment, market-bootstrap.sh
reuses a deployment only on the chain it was made on, and reset-swaps.sh will
not forget an open swap unless told to. Docker, curl and the deployer are
replaced by fakes on PATH; nothing here needs a stack.
"""
import json
import os
import pathlib
import shutil
import stat
import subprocess
import tempfile
import unittest

SCRIPTS = pathlib.Path(__file__).resolve().parents[1] / 'scripts'
LIVE = 'a' * 64
OLD = 'b' * 64
PROGRAM = 'd0cebc709adc3b78dde805913247cbdccc9e3b55022903e8b8ab965f100fcc8d'
WALLETS = ('maker-munich-01', 'maker-basel-02', 'taker-zurich-01', 'taker-limmat-02')


def executable(path, text):
    path.write_text(text)
    path.chmod(path.stat().st_mode | stat.S_IXUSR)


class Workspace(unittest.TestCase):
    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        self.bin = self.tmp / 'bin'
        self.bin.mkdir()
        self.deploy = self.tmp / 'deploy'
        (self.deploy / 'scripts').mkdir(parents=True)
        self.market = self.tmp / 'market'
        (self.market / 'bootstrap').mkdir(parents=True)
        self.calls = self.tmp / 'calls.log'

    def env(self, **extra):
        return {**os.environ, 'PATH': f'{self.bin}:{os.environ["PATH"]}', 'CALLS': str(self.calls), **extra}

    def logged(self):
        return self.calls.read_text() if self.calls.exists() else ''


class DownWipe(Workspace):
    def setUp(self):
        super().setUp()
        shutil.copy(SCRIPTS / 'down.sh', self.deploy / 'scripts')
        shutil.copy(SCRIPTS / 'lane.sh', self.deploy / 'scripts')
        shutil.copy(SCRIPTS / 'host.sh', self.deploy / 'scripts')
        shutil.copy(SCRIPTS / 'release-env.sh', self.deploy / 'scripts')
        executable(self.bin / 'docker', '#!/bin/sh\necho "docker $*" >>"$CALLS"\n')
        (self.deploy / 'runtime').mkdir()
        (self.deploy / 'runtime' / 'runtime.env').write_text(f'LEZ_MARKET_ROOT={self.market}\n')
        (self.market / 'identities' / 'maker-munich-01').mkdir(parents=True)
        (self.market / 'identities' / 'maker-munich-01' / 'identity.json').write_text('{}')
        (self.market / 'bootstrap' / 'deployment.json').write_text('{}')
        (self.market / 'market-bootstrap.env').write_text('M3_POC_LEZ_GENESIS_BLOCK_HASH=' + OLD + '\n')

    def down(self, *args):
        return subprocess.run(['bash', str(self.deploy / 'scripts' / 'down.sh'), *args],
                              env=self.env(), capture_output=True, text=True, check=True)

    def test_wipe_retires_the_chains_deployment_and_keeps_identities(self):
        self.down('--wipe')
        self.assertFalse((self.deploy / 'runtime').exists())
        self.assertFalse((self.market / 'bootstrap' / 'deployment.json').exists())
        self.assertFalse((self.market / 'market-bootstrap.env').exists())
        self.assertEqual(len(list((self.market / 'bootstrap').glob('deployment.json.chain-*.bak'))), 1)
        self.assertEqual(len(list(self.market.glob('market-bootstrap.env.chain-*.bak'))), 1)
        self.assertTrue((self.market / 'identities' / 'maker-munich-01' / 'identity.json').exists())
        self.assertIn('down -v', self.logged())

    def test_plain_down_keeps_everything(self):
        self.down()
        self.assertTrue((self.deploy / 'runtime' / 'runtime.env').exists())
        self.assertTrue((self.market / 'bootstrap' / 'deployment.json').exists())
        self.assertTrue((self.market / 'market-bootstrap.env').exists())
        self.assertIn('docker rm -f lez-basecamp-ui', self.logged())

    def test_a_second_stacks_directory_takes_its_own_stack_down(self):
        env_file = self.deploy / 'runtime' / 'runtime.env'
        env_file.write_text(env_file.read_text() + 'LEZ_STACK_PREFIX=lezb\nLEZ_STACK_PORT_OFFSET=1000\n')
        self.down()
        self.assertIn('docker rm -f lezb-basecamp-ui', self.logged())
        self.assertNotIn(' lez-', self.logged())


# The sequencer and the indexer: getZoneId answers FAKE_ZONE, getChannelId the
# channel, getBlockById 1 the live genesis, getAccountBalance FAKE_BALANCE
# (10^12 unless set) for every account.
FAKE_CURL = '''#!/usr/bin/env python3
import json, os, sys
body = json.loads(sys.argv[sys.argv.index("-d") + 1])
method = body["method"]
if method == "getBlockById":
    print(json.dumps({"result": {"header": {"block_id": 1, "hash": os.environ["FAKE_GENESIS"]}}}))
elif method == "getZoneId":
    print(json.dumps({"result": os.environ["FAKE_ZONE"]}))
elif method == "getChannelId":
    print(json.dumps({"result": "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc"}))
elif method == "getAccountBalance":
    print(json.dumps({"result": int(os.environ.get("FAKE_BALANCE", "1000000000000"))}))
else:
    sys.exit(22)
'''

# lez-escrow-deployer: `deploy` reports the payer's deployment (FAKE_IMAGE as
# its image id, one loader transaction), `verify` the header.
FAKE_DEPLOYER = '''#!/bin/sh
echo "$1" >>"$CALLS"
case "$1" in
  deploy) cat <<EOF
{"channel_id":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","payer_account_id":"payer",
 "program":{"program_account_id":"Prog","program_account_id_hex":"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee","image_id":"${FAKE_IMAGE:-$ESCROW_IMAGE_ID}","immutable":true,"first_segment":"s"},
 "transactions":[{"target":"header","transaction_hash":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd","gas_exec":1,"gas_stor":1,"fee_paid":"9"}],
 "escrow_account_of_zero_swap_id":"z"}
EOF
  ;;
  verify) cat <<EOF
{"program_account_id":"Prog","program_account_id_hex":"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee","image_id":"${FAKE_IMAGE:-$ESCROW_IMAGE_ID}","immutable":true,"first_segment":"s"}
EOF
  ;;
esac
'''


class MarketBootstrapGenesis(Workspace):
    def setUp(self):
        super().setUp()
        executable(self.bin / 'curl', FAKE_CURL)
        executable(self.bin / 'deployer', FAKE_DEPLOYER)
        for wallet in WALLETS + ('heartbeat-pulse-01', 'heartbeat-echo-02', 'escrow-deployer-01'):
            (self.market / 'identities' / wallet).mkdir(parents=True)
            (self.market / 'identities' / wallet / 'identity.json').write_text(
                json.dumps({'account_id': f'account-{wallet}', 'account_id_hex': '1' * 64, 'initial_key': '00' + '2' * 64}))
        (self.market / 'identities' / 'escrow-deployer-01' / 'lez-signer.key').write_text('3' * 64 + '\n')

    def recorded(self, zone):
        (self.market / 'bootstrap' / 'deployment.json').write_text(json.dumps({
            'channel_id': 'c' * 64, 'payer_account_id': 'payer',
            'program': {'program_account_id': 'Prog', 'program_account_id_hex': 'e' * 64, 'image_id': PROGRAM,
                        'immutable': True, 'first_segment': 's'},
            'transactions': [], 'zone_id': zone, 'genesis_block_hash': LIVE}))
        (self.market / 'market-bootstrap.env').write_text(f'M3_POC_LEZ_ZONE_ID={zone}\n')

    def bootstrap(self, **fake):
        return subprocess.run(['bash', str(SCRIPTS / 'market-bootstrap.sh')], capture_output=True, text=True,
                              env=self.env(MARKET_ROOT=str(self.market), ESCROW_IMAGE_ID=PROGRAM,
                                           DEPLOYER=str(self.bin / 'deployer'), FAKE_GENESIS=LIVE,
                                           FAKE_ZONE=fake.pop('zone', LIVE), **fake))

    def manifest(self):
        return dict(line.split('=', 1) for line in (self.market / 'market-bootstrap.env').read_text().splitlines())

    def test_the_manifest_names_the_program_account_the_image_and_the_chain(self):
        run = self.bootstrap()
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(self.logged().split(), ['deploy', 'verify'])
        self.assertEqual(self.manifest(), {
            'M3_POC_LEZ_ESCROW_PROGRAM_ID': 'e' * 64, 'M3_POC_LEZ_ESCROW_PROGRAM_ACCOUNT_ID': 'Prog',
            'M3_POC_LEZ_ESCROW_IMAGE_ID': PROGRAM, 'M3_POC_LEZ_ZONE_ID': LIVE, 'M3_POC_LEZ_CHANNEL_ID': 'c' * 64,
            'M3_POC_LEZ_GENESIS_BLOCK_HASH': LIVE})
        recorded = json.loads((self.market / 'bootstrap' / 'deployment.json').read_text())
        self.assertEqual((recorded['zone_id'], recorded['genesis_block_hash']), (LIVE, LIVE))
        self.assertEqual(len(recorded['transactions']), 1)
        self.assertTrue((self.market / 'bootstrap' / 'verification.json').exists())

    def test_deployment_on_this_chain_is_kept_as_recorded(self):
        self.recorded(LIVE)
        run = self.bootstrap()
        self.assertEqual(run.returncode, 0, run.stderr)
        # the deployer ran (it sends nothing for a complete deployment) and the record stands
        self.assertEqual(json.loads((self.market / 'bootstrap' / 'deployment.json').read_text())['transactions'], [])
        self.assertEqual(self.manifest()['M3_POC_LEZ_ZONE_ID'], LIVE)

    def test_deployment_on_another_chain_is_retired_and_redone(self):
        self.recorded(OLD)
        run = self.bootstrap()
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn('is for another chain', run.stdout)
        self.assertEqual(len(list((self.market / 'bootstrap').glob('deployment.json.chain-*.bak'))), 1)
        self.assertEqual(len(list(self.market.glob('market-bootstrap.env.chain-*.bak'))), 1)
        self.assertEqual(json.loads((self.market / 'bootstrap' / 'deployment.json').read_text())['zone_id'], LIVE)
        self.assertEqual(self.manifest()['M3_POC_LEZ_ZONE_ID'], LIVE)

    def test_a_deployment_of_another_image_is_refused(self):
        run = self.bootstrap(FAKE_IMAGE=OLD)
        self.assertEqual(run.returncode, 2)
        self.assertIn('does not name an immutable deployment of image', run.stderr)
        self.assertFalse((self.market / 'bootstrap' / 'deployment.json').exists())
        self.assertFalse((self.market / 'market-bootstrap.env').exists())

    def test_an_account_the_genesis_did_not_fund_stops_the_bootstrap(self):
        run = self.bootstrap(FAKE_BALANCE='0')
        self.assertEqual(run.returncode, 2)
        self.assertIn('holds nothing on this chain', run.stderr)
        self.assertEqual(self.logged(), '')


# docker: both role containers run; the Taker's owner call answers FAKE_TAKER_LIST
# (empty: no answer), the Maker's store read prints FAKE_MAKER_OPEN. Every other
# call is logged and succeeds.
FAKE_DOCKER = '''#!/bin/sh
case "$1 $2" in
  "inspect -f") echo "${FAKE_RUNNING:-true}"; exit 0 ;;
  "exec lez-taker-node") case "$3" in curl) [ -n "$FAKE_TAKER_LIST" ] || exit 7; echo "$FAKE_TAKER_LIST"; exit 0 ;; esac ;;
  "exec lez-maker-node") case "$3" in python3) printf '%s' "$FAKE_MAKER_OPEN"; exit 0 ;; esac ;;
esac
echo "docker $*" >>"$CALLS"
'''


def taker_list(*states):
    return json.dumps({'result': {'swaps': [{'swap_id': f'swap-{i}', 'state': s} for i, s in enumerate(states)]}})


class ResetSwapsRefusesOpenSwaps(Workspace):
    def setUp(self):
        super().setUp()
        shutil.copy(SCRIPTS / 'reset-swaps.sh', self.deploy / 'scripts')
        shutil.copy(SCRIPTS / 'node-hold.sh', self.deploy / 'scripts')
        shutil.copy(SCRIPTS / 'lane.sh', self.deploy / 'scripts')
        shutil.copy(SCRIPTS / 'host.sh', self.deploy / 'scripts')
        shutil.copy(SCRIPTS / 'release-env.sh', self.deploy / 'scripts')
        executable(self.bin / 'docker', FAKE_DOCKER)
        (self.deploy / 'runtime').mkdir()
        (self.deploy / 'runtime' / 'runtime.env').write_text('BTC_RPC_PASSWORD=test\n')

    def reset(self, *args, **fake):
        return subprocess.run(['bash', str(self.deploy / 'scripts' / 'reset-swaps.sh'), *args],
                              env=self.env(**fake), capture_output=True, text=True)

    def assert_untouched(self):
        # neither a hold, a stop nor a store write: only the reads above ran
        self.assertEqual(self.logged(), '')

    def test_an_open_taker_swap_is_refused(self):
        run = self.reset(FAKE_TAKER_LIST=taker_list('completed', 'claim_in_progress'), FAKE_MAKER_OPEN='')
        self.assertEqual(run.returncode, 1)
        self.assertIn('taker swap-1 claim_in_progress', run.stderr)
        self.assertNotIn('swap-0', run.stderr)
        self.assertIn('--abandon-open', run.stderr)
        self.assert_untouched()

    def test_an_open_maker_actor_is_refused(self):
        run = self.reset(FAKE_TAKER_LIST=taker_list('refunded'), FAKE_MAKER_OPEN='maker swap-9 backoff\n')
        self.assertEqual(run.returncode, 1)
        self.assertIn('maker swap-9 backoff', run.stderr)
        self.assert_untouched()

    def test_a_taker_that_cannot_be_asked_is_refused(self):
        run = self.reset(FAKE_TAKER_LIST='', FAKE_MAKER_OPEN='')
        self.assertEqual(run.returncode, 1)
        self.assertIn('taker - unknown', run.stderr)
        self.assert_untouched()

    def test_abandon_open_proceeds_and_archives(self):
        run = self.reset('--abandon-open', FAKE_TAKER_LIST=taker_list('claim_in_progress'), FAKE_MAKER_OPEN='')
        self.assertIn('abandoning the open swaps below', run.stdout)
        # the role steps receive the archive stamp
        self.assertRegex(self.logged(), r'_ /var/lib/lez/taker \d{8}T\d{6}Z')
        self.assertRegex(self.logged(), r'_ /var/lib/lez/maker \d{8}T\d{6}Z')

    def test_settled_swaps_are_forgotten_without_an_archive(self):
        self.reset(FAKE_TAKER_LIST=taker_list('completed', 'refunded'), FAKE_MAKER_OPEN='')
        self.assertIn('_ /var/lib/lez/taker \n', self.logged() + '\n')
        self.assertNotRegex(self.logged(), r'\d{8}T\d{6}Z')

    def test_offline_asks_the_running_nodes_and_needs_no_compose_run(self):
        # up.sh --fresh-lez: the Taker still answers, so settled swaps leave no
        # archive; the role steps run in containers with the stopped Basecamps' mounts
        (self.deploy / 'runtime' / 'evidence').mkdir()
        (self.deploy / 'assets').mkdir()
        (self.deploy / 'assets' / 'certified-evidence-m5arm-08180005-ui.json').write_text('{}')
        run = self.reset('--offline', '--abandon-open', FAKE_TAKER_LIST=taker_list('completed'), FAKE_MAKER_OPEN='')
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertNotIn('abandoning', run.stdout)
        self.assertIn('stop maker-node taker-node', self.logged())
        self.assertIn('run --rm -i --network none --user 4713:4713 --volumes-from lez-taker-node', self.logged())
        self.assertIn('--volumes-from lez-maker-node', self.logged())
        self.assertNotIn(' run --rm -T', self.logged())
        self.assertNotRegex(self.logged(), r'\d{8}T\d{6}Z')

    def test_unknown_argument(self):
        self.assertEqual(self.reset('--bogus').returncode, 64)
        self.assert_untouched()


class FreshChainFinalityRead(unittest.TestCase):
    """up.sh --fresh-lez polls the indexer for the new chain's first finalized
    height; an indexer that does not answer yet must read as empty."""

    def test_an_unreachable_indexer_reads_as_empty_under_errexit(self):
        text = (SCRIPTS / 'up.sh').read_text()
        start = text.index('  lez_finalized() {')
        function = text[start:text.index('\n  }\n', start) + len('\n  }\n')]
        script = ('set -euo pipefail\nLEZ_STACK_INDEXER_URL=http://127.0.0.1:1/\n'
                  + function + 'first="$(lez_finalized)"\nprintf "read=[%s]\\n" "$first"\n')
        result = subprocess.run(['bash', '-c', script], capture_output=True, text=True, timeout=60)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, 'read=[]\n')


if __name__ == '__main__':
    unittest.main()
