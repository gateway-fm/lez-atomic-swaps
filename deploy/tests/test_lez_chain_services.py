"""The devnet's LEZ v0.4.1 chain services: the pins from-scratch.sh builds them
from, the runtime files gen-config.sh renders for them, and the Compose
services and scripts that run them.

Nothing here builds or starts anything: the scripts are read, and gen-config.sh
runs against a stand-in for the Bedrock genesis ceremony and fakes of docker
and curl on PATH.
"""
import json
import os
import pathlib
import re
import shutil
import stat
import subprocess
import tempfile
import time
import unittest

DEPLOY = pathlib.Path(__file__).resolve().parents[1]
SCRIPTS = DEPLOY / 'scripts'
FROM_SCRATCH = (SCRIPTS / 'from-scratch.sh').read_text()
BUILDER = (DEPLOY / 'builder' / 'Dockerfile').read_text()
COMPOSE = (DEPLOY / 'compose.yaml').read_text()

LEADER = '2e03b2eff5a45478e7e79668d2a146cf2c5c7925bce927f2b1c67f2ab4fc0d26'
SEQUENCER = 'ed266e6e887b9b97059dc1aa1b7b2e19b934291753c6336a163fe4ebaa28e717'
PROVIDER = '6b2bcd3029fba573cff0c332dc4de7430faf5e261383d693d8dbb5b97665660a'
MARKET_WALLETS = ('maker-munich-01', 'maker-basel-02', 'taker-zurich-01', 'taker-limmat-02')

# Stands in for `logos-blockchain-tools-genesis`: records its arguments and
# copies of its input files, and prints deployment settings that name the
# genesis time it was given.
FAKE_CEREMONY = '''#!/bin/bash
set -eu
echo "$*" >>"$CEREMONY_LOG"
mkdir -p "$CEREMONY_INPUTS"
cp inscribe.yaml stakeholders.yaml providers.yaml consensus_excluded_keys.yaml template.yaml "$CEREMONY_INPUTS/"
printf 'eras:\\n  0: !V2\\ngenesis_block:\\n  made_for: %s\\n' "$(sed -n 's/^genesis_time: //p' inscribe.yaml)"
'''


def pin(name, text=FROM_SCRATCH):
    return re.search(rf'^readonly {name}=(\S+)$', text, re.M).group(1)


def builder_arg(name):
    return re.search(rf'^ARG {name}=(\S+)$', BUILDER, re.M).group(1)


def service(text, name):
    """The body of one Compose service."""
    lines = text.splitlines()
    start = next(i for i, line in enumerate(lines) if line == f'  {name}:')
    body = []
    for line in lines[start + 1:]:
        if line.strip() and not line.startswith('    ') and not line.startswith('  #'):
            break
        body.append(line)
    return '\n'.join(body)


class Pins(unittest.TestCase):
    def test_the_lez_release_and_its_toolchain(self):
        self.assertEqual(pin('LEZ_SOURCE_TAG'), 'v0.4.1')
        self.assertEqual(pin('LEZ_SOURCE_COMMIT'), '347821138182b9daf09b5a8472ef003d959f51b2')
        self.assertEqual(pin('LEZ_RUST'), '1.98.1')
        services = (DEPLOY / 'images/lez-services/Dockerfile').read_text()
        self.assertIn(f'org.opencontainers.image.revision="{pin("LEZ_SOURCE_COMMIT")}"', services)
        self.assertIn(f'org.opencontainers.image.version="{pin("LEZ_SOURCE_TAG")}"', services)

    def test_the_bedrock_node_is_the_released_module_of_the_release_lez_resolves(self):
        self.assertEqual(pin('LOGOS_BLOCKCHAIN_TAG'), '0.4.0')
        self.assertEqual(pin('LOGOS_BLOCKCHAIN_COMMIT'), '445493b010c45601f4f38fb99e4b124f0668aa1c')
        self.assertEqual(pin('BLOCKCHAIN_MODULE_VERSION'), '0.4.0')
        self.assertEqual(pin('BLOCKCHAIN_MODULE_SHA256'), 'e10d8cca1a11cd5e3886c9d7ca44a00d5f2aafd2a3c490509607901571d1aa5b')
        fetch = FROM_SCRATCH[FROM_SCRATCH.index('fetch_blockchain_module() {'):FROM_SCRATCH.index('build_genesis_identity() {')]
        self.assertIn('releases/download/blockchain_module-v$BLOCKCHAIN_MODULE_VERSION/blockchain_module-$BLOCKCHAIN_MODULE_VERSION.lgx', fetch)
        self.assertIn('== "$BLOCKCHAIN_MODULE_SHA256" ]] || fail', fetch)
        node = (DEPLOY / 'images/lez-network-module/Dockerfile').read_text()
        self.assertIn('blockchain_module-v0.4.0', node)
        # the image checks the staged package against the same pin
        self.assertIn(f'ARG BLOCKCHAIN_MODULE_SHA256={pin("BLOCKCHAIN_MODULE_SHA256")}', node)
        self.assertIn('echo "$BLOCKCHAIN_MODULE_SHA256  module.lgx" | sha256sum -c -', node)
        lidl = (DEPLOY.parent / 'apps/basecamp/common/deps/blockchain_module.lidl').read_text()
        self.assertIn('version "0.4.0"', lidl)
        self.assertIn('method start(config_path: tstr, deployment: tstr) -> result', lidl)

    def test_the_builder_image_carries_the_pinned_toolchains(self):
        self.assertEqual(builder_arg('RISC0_TAG'), pin('RISC0_TAG'))
        self.assertEqual(builder_arg('RISC0_RUST_VERSION'), pin('RISC0_RUST_VERSION'))
        installed = re.search(r'rustup toolchain install ([\d. ]+) --profile minimal', BUILDER).group(1).split()
        self.assertIn(pin('LEZ_RUST'), installed)
        self.assertIn(pin('LOGOS_BLOCKCHAIN_RUST'), installed)

    def test_a_builder_image_without_the_pinned_toolchains_is_refused(self):
        ensure = FROM_SCRATCH[FROM_SCRATCH.index('ensure_builder_image() {'):FROM_SCRATCH.index('# The image\'s toolchain becomes')]
        self.assertIn('builder_image_matches_pins && return 0\n    fail "$BUILDER_IMAGE does not carry the pinned toolchains', ensure)
        # a pulled image from before a pin moved is dropped, and the local build is checked too
        self.assertIn('docker rmi "$BUILDER_IMAGE"', ensure)
        self.assertIn('builder_image_matches_pins || fail', ensure)

    def test_each_stack_has_its_own_builder_image(self):
        self.assertIn('readonly BUILDER_IMAGE="${LEZ_IMAGE_PREFIX:-lez}-builder:local"', FROM_SCRATCH)

    def test_the_services_are_built_with_their_own_toolchains_and_lockfiles(self):
        lez = FROM_SCRATCH[FROM_SCRATCH.index('build_lez_services() {'):FROM_SCRATCH.index('# LEZ Logos modules built from source.')]
        for package in ('sequencer_service', 'indexer_service'):
            self.assertRegex(lez, rf'cargo \+\$LEZ_RUST build --locked --release \\\n\s+--features prove --package {package} --bin {package}')
        tools = FROM_SCRATCH[FROM_SCRATCH.index('build_bedrock_tools() {'):FROM_SCRATCH.index('fetch_blockchain_module() {')]
        self.assertRegex(tools, r'cargo \+\$LOGOS_BLOCKCHAIN_RUST build --locked --release \\\n\s+-p logos-blockchain-tools --bin logos-blockchain-tools-genesis')
        # only the genesis tool: the node is the released module
        self.assertNotIn('-p logos-blockchain-node', FROM_SCRATCH)
        self.assertIn('rev-parse HEAD) == $LOGOS_BLOCKCHAIN_COMMIT ]]', tools)

    def test_the_stage_puts_every_service_binary_into_its_image_context(self):
        stage = FROM_SCRATCH[FROM_SCRATCH.index('phase_stage() {'):FROM_SCRATCH.index('# ---- stack ---')]
        for staged in ('lez-services/sequencer_service', 'lez-services/indexer_service',
                       'bedrock-tools/logos-blockchain-tools-genesis',
                       'blockchain_module/blockchain_module-$BLOCKCHAIN_MODULE_VERSION.lgx'):
            self.assertIn(f'"$PROVISION/{staged}"', stage)
        # the network desk and the released module join the Basecamp release set
        self.assertIn('for name in maker taker network zcash chat_module delivery_module; do', stage)
        self.assertIn('"$PROVISION/blockchain_module/blockchain_module-$BLOCKCHAIN_MODULE_VERSION.lgx"', stage)
        self.assertIn('stage-basecamp-package.sh" "$release/lez_network.lgx" network', stage)
        self.assertIn('for name in lez_core lez_swap_node blockchain_module zebrad_module', stage)
        # no indexer module is built, staged or depended on
        self.assertNotIn('lez_indexer_module', FROM_SCRATCH)
        desk = json.loads((DEPLOY.parent / 'apps/basecamp/network/metadata.json').read_text())
        self.assertEqual(desk['dependencies'], ['blockchain_module'])

    def test_the_identity_helper_is_built_against_the_pinned_lez_tag(self):
        manifest = (DEPLOY / 'builder/genesis-identity/Cargo.toml').read_text()
        self.assertIn(f'tag = "{pin("LEZ_SOURCE_TAG")}"', manifest)
        step = FROM_SCRATCH[FROM_SCRATCH.index('build_genesis_identity() {'):FROM_SCRATCH.index('phase_build() {')]
        # its tests (upstream's example account) run before it is installed
        self.assertLess(step.index('cargo +$LEZ_RUST test --locked'), step.index('install -s -m 0755'))


class Workspace(unittest.TestCase):
    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        self.market = self.tmp / 'market'
        (self.market / 'identities').mkdir(parents=True)
        self.runtime = self.tmp / 'runtime'
        self.tool = self.tmp / 'ceremony'
        self.tool.write_text(FAKE_CEREMONY)
        self.tool.chmod(self.tool.stat().st_mode | stat.S_IXUSR)
        self.log = self.tmp / 'ceremony.log'
        self.inputs = self.tmp / 'ceremony-inputs'

    def identity(self, wallet, key=None, **fields):
        key = key if key is not None else '00' + format(abs(hash(wallet)) % (1 << 200), '064x')[:64]
        body = {'account_id': f'account-of-{wallet}', **({'initial_key': key} if key else {}), **fields}
        (self.market / 'identities' / f'{wallet}.json').write_text(json.dumps(body))
        return key

    def gen_config(self, check=True, **extra):
        env = {k: v for k, v in os.environ.items() if not k.startswith('LEZ_')}
        env.update(LEZ_MARKET_ROOT=str(self.market), LEZ_WALLET_IDENTITIES=str(self.market / 'identities'),
                   LEZ_BEDROCK_GENESIS_TOOL=str(self.tool), CEREMONY_LOG=str(self.log),
                   CEREMONY_INPUTS=str(self.inputs))
        env.update(extra)
        for name, value in list(env.items()):
            if value is None:
                del env[name]
        run = subprocess.run(['bash', str(SCRIPTS / 'gen-config.sh'), str(self.runtime)],
                             env=env, capture_output=True, text=True)
        if check:
            self.assertEqual(run.returncode, 0, run.stderr)
        return run

    def runtime_env(self, name):
        for line in (self.runtime / 'runtime.env').read_text().splitlines():
            if line.startswith(name + '='):
                return line.split('=', 1)[1]
        return None

    def ceremonies(self):
        return self.log.read_text().splitlines() if self.log.exists() else []


class GenesisFunding(Workspace):
    def sequencer_config(self):
        return json.loads((self.runtime / 'config/sequencer_config.json').read_text())

    def test_every_identity_is_funded_by_its_initial_key(self):
        wallets = MARKET_WALLETS + ('escrow-deployer-01', 'heartbeat-pulse-01', 'heartbeat-echo-02',
                                    'maker-lane03', 'taker-lane03', 'maker-lane09', 'taker-lane09')
        keys = [self.identity(wallet) for wallet in wallets]
        self.gen_config()
        actions = self.sequencer_config()['genesis']['actions']
        self.assertEqual([a['supply_account']['recipient'] for a in actions],
                         [{'identified': {'key': key}} for key in keys])
        for action in actions:
            self.assertEqual(set(action), {'supply_account'})
            self.assertEqual(action['supply_account']['balance'], 10 ** 12)
        self.assertEqual(self.runtime_env('LEZ_WALLET_MAKER_ALLOCATION'), str(10 ** 12))
        self.assertEqual(self.runtime_env('LEZ_WALLET_TAKER_ALLOCATION'), str(10 ** 12))
        self.assertEqual(self.runtime_env('LEZ_HEARTBEAT_ALLOCATION'), str(10 ** 12))
        self.assertEqual(self.runtime_env('LEZ_DEPLOYER_ALLOCATION'), str(10 ** 12))

    def test_a_wallet_without_an_identity_is_not_funded(self):
        self.identity('maker-munich-01')
        self.identity('heartbeat-pulse-01')  # the heartbeat needs both of its accounts
        run = self.gen_config()
        self.assertEqual(len(self.sequencer_config()['genesis']['actions']), 1)
        self.assertIn('1 of the 4 market wallets', run.stderr)
        self.assertEqual(self.runtime_env('LEZ_HEARTBEAT_ALLOCATION'), '0')
        self.assertEqual(self.runtime_env('LEZ_DEPLOYER_ALLOCATION'), '0')

    def test_an_identity_of_another_lez_release_stops_the_run(self):
        self.identity('maker-munich-01', key='')  # a v0.2 identity: an account id, no initial key
        run = self.gen_config(check=False)
        self.assertNotEqual(run.returncode, 0)
        self.assertIn('names no initial_key', run.stderr)
        self.assertFalse((self.runtime / 'runtime.env').exists())
        for malformed in ('00' + 'a' * 63, '00' + 'A' * 64, 'B1UN3hPgxacgHKBRoThcAmsPajGcUf6YXUhgB36x4DAd'):
            self.identity('maker-munich-01', key=malformed)
            self.assertIn('names no initial_key', self.gen_config(check=False).stderr)

    def test_two_identities_with_one_key_stop_the_run(self):
        key = self.identity('maker-munich-01')
        self.identity('taker-zurich-01', key=key)
        run = self.gen_config(check=False)
        self.assertNotEqual(run.returncode, 0)
        self.assertIn('the same initial key', run.stderr)

    def test_the_sequencer_config_is_the_strict_v0_4_shape(self):
        self.gen_config()
        config = self.sequencer_config()
        self.assertEqual(set(config), {'home', 'max_num_tx_in_block', 'mempool_max_size', 'block_create_timeout',
                                       'retry_pending_blocks_timeout', 'bedrock_config', 'genesis'})
        self.assertEqual(set(config['genesis']), {'channel_params', 'salt', 'actions'})
        self.assertEqual(config['home'], '/var/lib/sequencer_service')
        self.assertEqual(config['bedrock_config'], {'channel_id': self.runtime_env('LEZ_CHANNEL_ID'),
                                                    'node_url': 'http://bedrock:18080',
                                                    'priority_fee_percent': 200})
        self.assertEqual(config['block_create_timeout'], '1s')
        params = config['genesis']['channel_params']
        self.assertEqual(set(params), {'minimum_sequencer_stake', 'posting_timeframe', 'posting_timeout',
                                       'max_block_size', 'finality_depth'})
        # LEZ's own bounds: a turn outlasts the block interval, the stake
        # release depth exceeds Bedrock's security parameter (2 on the devnet)
        self.assertGreaterEqual(params['posting_timeout'], 10)
        self.assertGreater(params['finality_depth'], 2)
        # the key that pays for the inscriptions is the sequencer's own option
        self.assertEqual(self.runtime_env('LEZ_SEQUENCER_FUNDING_PUBLIC_KEY'), SEQUENCER)

    def test_the_indexer_follows_the_same_channel_and_keeps_every_event(self):
        self.gen_config()
        config = json.loads((self.runtime / 'config/indexer_config.json').read_text())
        self.assertEqual(config, {'consensus_info_polling_interval': '1s',
                                  'bedrock_config': {'addr': 'http://bedrock:18080'},
                                  'channel_id': self.runtime_env('LEZ_CHANNEL_ID'),
                                  'allow_chain_reset': True, 'event_filter': 'archival'})

    def test_each_chain_gets_a_genesis_salt_of_its_own_kept_for_its_restarts(self):
        self.gen_config()
        salt = self.runtime_env('LEZ_GENESIS_SALT')
        self.assertRegex(salt, r'^[0-9a-f]{64}$')
        self.assertEqual(self.sequencer_config()['genesis']['salt'], salt)
        self.gen_config()
        self.assertEqual(self.runtime_env('LEZ_GENESIS_SALT'), salt)
        # what up.sh --fresh-lez does: the time and the salt dropped with the chain
        env = self.runtime / 'runtime.env'
        env.write_text(''.join(line for line in env.read_text().splitlines(True)
                               if not line.startswith(('LEZ_GENESIS_TIME=', 'LEZ_GENESIS_SALT='))))
        self.gen_config()
        self.assertNotEqual(self.runtime_env('LEZ_GENESIS_SALT'), salt)
        up = (SCRIPTS / 'up.sh').read_text()
        self.assertIn("grep -v -e '^LEZ_GENESIS_TIME=' -e '^LEZ_GENESIS_SALT='", up)

    def test_a_chain_recorded_without_a_salt_is_refused(self):
        self.gen_config()
        env = self.runtime / 'runtime.env'
        env.write_text(''.join(line for line in env.read_text().splitlines(True)
                               if not line.startswith('LEZ_GENESIS_SALT=')))
        run = self.gen_config(check=False)
        self.assertNotEqual(run.returncode, 0)
        self.assertIn('no LEZ_GENESIS_SALT', run.stderr)

    def test_the_channel_signing_key_is_minted_once_and_owner_only(self):
        self.gen_config()
        key = self.runtime / 'sequencer/channel_signing_key'
        first = key.read_bytes()
        self.assertEqual(len(first), 32)
        self.assertEqual(key.stat().st_mode & 0o777, 0o600)
        self.gen_config()
        self.assertEqual(key.read_bytes(), first)


class BedrockGenesis(Workspace):
    def settings(self):
        return (self.runtime / 'config/deployment-settings.yaml').read_text()

    def test_a_new_chain_gets_a_genesis_of_its_own(self):
        self.gen_config()
        self.assertEqual(self.ceremonies(), [
            'ceremony --inscription-params inscribe.yaml --stake-holders stakeholders.yaml --providers providers.yaml '
            '--consensus-excluded-keys consensus_excluded_keys.yaml --template template.yaml'])
        time = int(self.runtime_env('LEZ_GENESIS_TIME'))
        inscribe = (self.inputs / 'inscribe.yaml').read_text()
        stamp = subprocess.run(['date', '-u', '-d', f'@{time}', '+%FT%TZ'], capture_output=True, text=True).stdout.strip()
        self.assertIn(f'genesis_time: "{stamp}"', inscribe)
        self.assertIn(f'chain_id: "lez-devnet/{time}"', inscribe)
        self.assertIn(f'made_for: "{stamp}"', self.settings())
        # the block producer's 8 notes, the provider's, the sequencer's 40
        owners = re.findall(r'- zk_id: (\w+)\n  stake: (\d+)', (self.inputs / 'stakeholders.yaml').read_text())
        self.assertEqual(owners, [(LEADER, str(10 ** 12))] * 8 + [(PROVIDER, '100000')] + [(SEQUENCER, str(10 ** 12))] * 40)
        self.assertIn(f'zk_id: {PROVIDER}', (self.inputs / 'providers.yaml').read_text())
        # upstream's consensus parameters with the devnet's two
        template = (self.inputs / 'template.yaml').read_text()
        self.assertTrue(template.startswith('0: !V2\n'))
        self.assertIn('\n    security_param: 2\n', template)
        self.assertIn('\n    slot_duration_in_seconds: 1\n', template)
        self.assertNotIn('genesis_block', template)

    def test_a_standing_chain_keeps_its_genesis(self):
        self.gen_config()
        first, time = self.settings(), self.runtime_env('LEZ_GENESIS_TIME')
        (self.runtime / 'bedrock/db').mkdir()
        self.gen_config()
        self.assertEqual(self.settings(), first)
        self.assertEqual(self.runtime_env('LEZ_GENESIS_TIME'), time)
        self.assertEqual(len(self.ceremonies()), 1)
        # lost settings are rendered again for the recorded time
        (self.runtime / 'config/deployment-settings.yaml').unlink()
        self.gen_config()
        self.assertEqual(self.settings(), first)
        self.assertEqual(len(self.ceremonies()), 2)

    def test_a_chain_started_over_gets_a_new_genesis(self):
        self.gen_config()
        first = self.settings()
        # what up.sh --fresh-lez does: the state moved away, the time dropped
        env = self.runtime / 'runtime.env'
        env.write_text(''.join(line for line in env.read_text().splitlines(True)
                               if not line.startswith('LEZ_GENESIS_TIME=')))
        time.sleep(1.1)  # the genesis time is in whole seconds
        self.gen_config()
        self.assertEqual(len(self.ceremonies()), 2)
        self.assertNotEqual(self.settings(), first)

    def test_a_chain_this_runtime_does_not_describe_is_refused(self):
        (self.runtime / 'bedrock/db').mkdir(parents=True)
        run = self.gen_config(check=False)
        self.assertNotEqual(run.returncode, 0)
        self.assertIn('whose genesis time runtime.env does not record', run.stderr)
        self.assertEqual(self.ceremonies(), [])

    def test_without_a_genesis_tool_no_runtime_is_made(self):
        fake_bin = self.tmp / 'bin'
        fake_bin.mkdir()
        docker = fake_bin / 'docker'
        docker.write_text('#!/bin/sh\nexit 1\n')  # no image, nothing to run
        docker.chmod(0o755)
        staged = DEPLOY / 'images/lez-network-module/logos-blockchain-tools-genesis'
        if staged.exists():
            self.skipTest('this checkout has a staged genesis tool')
        run = self.gen_config(check=False, LEZ_BEDROCK_GENESIS_TOOL=None,
                              PATH=f'{fake_bin}:{os.environ["PATH"]}')
        self.assertNotEqual(run.returncode, 0)
        self.assertIn('no Bedrock genesis tool', run.stderr)
        self.assertIn('build:bedrock-tools', run.stderr)
        self.assertFalse((self.runtime / 'runtime.env').exists())
        self.assertFalse((self.runtime / 'config/deployment-settings.yaml').exists())

    def test_a_failed_ceremony_leaves_no_settings(self):
        self.tool.write_text('#!/bin/sh\necho "eras:"\nexit 3\n')
        run = self.gen_config(check=False)
        self.assertNotEqual(run.returncode, 0)
        self.assertIn('genesis ceremony failed', run.stderr)
        self.assertFalse((self.runtime / 'config/deployment-settings.yaml').exists())

    def test_the_node_answers_under_the_stacks_name_for_it(self):
        self.gen_config()
        node = (self.runtime / 'config/node-config.yaml').read_text()
        self.assertIn('\n    allowed_hosts: [bedrock]\n', node)
        self.assertNotIn('logos-blockchain-node-0', node)
        # the keys the genesis notes belong to are the node's own
        self.assertIn(f'funding_pk: "{LEADER}"', node)
        self.assertIn(f'funding_pk: {SEQUENCER}', node)

    def test_the_vendored_upstream_files_are_the_ones_the_settings_were_written_for(self):
        upstream = (DEPLOY / 'assets/lez-source/bedrock/deployment-settings.yaml').read_text()
        self.assertIn('\n      security_param: 3\n', upstream)
        self.assertIn('\n      slot_duration_in_seconds: 4\n', upstream)
        self.assertEqual(upstream.count(f"pk: '{LEADER}'"), 48)


class ComposeServices(unittest.TestCase):
    def test_the_bedrock_node_is_the_logos_module_in_logoscore_under_the_alias_bedrock(self):
        network = service(COMPOSE, 'network')
        self.assertIn('build: ./images/lez-network-module', network)
        self.assertNotIn('basecamp', network)
        self.assertNotIn('entrypoint:', network)
        run = (DEPLOY / 'images/lez-network-module/run.sh').read_text()
        self.assertIn('"$L" call blockchain_module start "str:$config" "str:$deployment"', run)
        self.assertIn('"$L" call blockchain_module stop', run)
        self.assertIn('LEZ_NETWORK_NODE_CONFIG: /run-config/node-config.yaml', network)
        self.assertIn('LEZ_NETWORK_NODE_DEPLOYMENT: /run-config/deployment-settings.yaml', network)
        self.assertIn('aliases: [bedrock]', network)
        self.assertIn('- ./runtime/bedrock:/work/state', network)
        self.assertIn('- /work:rw,noexec,nosuid,size=512m,mode=1777', network)
        self.assertIn('test: ["CMD", "/usr/local/bin/lez-network-health", "18080"]', network)
        self.assertNotIn('LEZ_INDEXER', network)
        health = (DEPLOY / 'images/lez-network-module/health.sh').read_text()
        self.assertIn('GET /cryptarchia/info HTTP/1.1\\r\\nHost: bedrock\\r\\n', health)
        # the desk calls the same start() where a Basecamp speaks the module's protocol
        host = (DEPLOY.parent / 'apps/basecamp/common/lez_network_host.h').read_text()
        self.assertIn('chain.start(config, qEnvironmentVariable("LEZ_NETWORK_NODE_DEPLOYMENT"), &error)', host)

    def test_the_indexer_is_upstreams_service_on_the_stacks_indexer_port(self):
        indexer = service(COMPOSE, 'indexer')
        self.assertIn('entrypoint: ["/usr/local/bin/indexer_service"]', indexer)
        self.assertIn('command: ["/run-config/indexer_config.json", "--port", "8779", "--data-dir", "/var/lib/indexer_service"]', indexer)
        self.assertIn('- "127.0.0.1:${LEZ_INDEXER_PORT:-8779}:8779"', indexer)
        self.assertIn('- ./runtime/indexer:/var/lib/indexer_service', indexer)
        self.assertIn('container_name: ${LEZ_STACK_PREFIX:-lez}-indexer', indexer)
        self.assertIn('image: ${LEZ_IMAGE_PREFIX:-lez}-services:${LEZ_IMAGE_TAG:-local}', indexer)
        # the service name is the host name the Nodes, the sidecars and the explorer read
        self.assertIn('LEZ_INDEXER_URL: http://indexer:8779', COMPOSE)
        self.assertNotIn('aliases: [bedrock, indexer]', COMPOSE)

    def test_the_sequencer_starts_from_its_home_and_creates_the_channel(self):
        sequencer = service(COMPOSE, 'sequencer')
        self.assertIn('command: ["start", "/var/lib/sequencer_service"]', sequencer)
        for line in ('SEQUENCER_CONFIG: /run-config/sequencer_config.json', 'SEQUENCER_CREATE_CHANNEL: "true"',
                     'SEQUENCER_FUNDING_PUBLIC_KEY: ${LEZ_SEQUENCER_FUNDING_PUBLIC_KEY:-}',
                     'SEQUENCER_RPC_LISTEN_ADDRESS: 0.0.0.0:3040',
                     '- "127.0.0.1:${LEZ_SEQUENCER_PORT:-3040}:3040"',
                     '- ./runtime/sequencer:/var/lib/sequencer_service'):
            self.assertIn(line, sequencer)

    def test_the_services_stop_on_sigint_as_the_host_user(self):
        for name in ('network', 'indexer', 'sequencer'):
            body = service(COMPOSE, name)
            self.assertIn('stop_signal: SIGINT', body, name)
            self.assertIn('user: "${LEZ_HOST_UID:-1000}:${LEZ_HOST_GID:-1000}"', body, name)
            self.assertIn('read_only: true', body, name)

    def test_what_reads_the_indexer_waits_for_the_indexer(self):
        for name in ('lez-explorer', 'heartbeat', 'maker-node'):
            body = service(COMPOSE, name)
            depends = body[body.index('depends_on:'):]
            self.assertRegex(depends, r'indexer:\n\s+condition: service_healthy', name)

    def test_a_lane_never_starts_a_chain_service(self):
        lane = (DEPLOY / 'compose.lane.yaml').read_text()
        for name in ('network', 'indexer', 'sequencer'):
            self.assertIn(f'  {name}:\n    profiles: [never-in-a-lane]\n', lane)

    def test_up_starts_and_waits_for_all_three(self):
        up = (SCRIPTS / 'up.sh').read_text()
        self.assertIn('docker compose up -d --no-build bitcoin-core btc-miner zebra network indexer sequencer', up)
        self.assertIn('"$LEZ_STACK_PREFIX-network" "$LEZ_STACK_PREFIX-indexer" "$LEZ_STACK_PREFIX-sequencer"', up)
        self.assertIn('stop -t 2 lez-explorer sequencer indexer network', up)
        # the cleanup of retired containers must not take the indexer service's
        removed = re.search(r'docker rm -f "\$LEZ_STACK_PREFIX"-\{([\w,-]+)\}', up).group(1).split(',')
        self.assertNotIn('indexer', removed)
        for state in ('bedrock', 'sequencer', 'indexer'):
            self.assertIn(state, re.search(r'for d in (bedrock sequencer indexer); do\n\s+\[\[ -d "runtime/\$d" \]\]', up).group(1))


FAKE_CURL = '''#!/usr/bin/env python3
import json, os, sys
body = json.loads(sys.argv[sys.argv.index("-d") + 1])
state = os.environ["FAKE_INDEXER"]
reindexed = os.path.exists(os.path.join(os.environ["FAKE_DIR"], "started"))
if body["method"] == "getLastFinalizedBlockId":
    print(json.dumps({"result": 1 if state == "genesis" else 240}))
elif body["method"] == "getAccountAtBlock":
    if state == "broken" and not reindexed:
        print(json.dumps({"error": {"code": -32000, "message": "breakpoint missing"}}))
    else:
        print(json.dumps({"result": {"nonce": 0}}))
'''
FAKE_DOCKER = '''#!/bin/sh
echo "docker $*" >>"$FAKE_DIR/docker.log"
case "$*" in *"up -d"*) : >"$FAKE_DIR/started" ;; esac
'''
FAKE_SLEEP = '#!/bin/sh\nexit 0\n'


class RepairIndexer(unittest.TestCase):
    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        self.deploy = self.tmp / 'deploy'
        (self.deploy / 'scripts').mkdir(parents=True)
        for script in ('repair-indexer.sh', 'lane.sh', 'host.sh', 'release-env.sh'):
            shutil.copy(SCRIPTS / script, self.deploy / 'scripts')
        (self.deploy / 'runtime/indexer/rocksdb').mkdir(parents=True)
        (self.deploy / 'runtime/indexer/rocksdb/000004.log').write_text('store')
        (self.deploy / 'runtime/runtime.env').write_text('LEZ_STACK_PREFIX=lezb\nLEZ_STACK_PORT_OFFSET=1000\n')
        self.bin = self.tmp / 'bin'
        self.bin.mkdir()
        for name, text in (('curl', FAKE_CURL), ('docker', FAKE_DOCKER), ('sleep', FAKE_SLEEP)):
            (self.bin / name).write_text(text)
            (self.bin / name).chmod(0o755)

    def repair(self, state, *args):
        return subprocess.run(['bash', str(self.deploy / 'scripts/repair-indexer.sh'), *args], capture_output=True, text=True,
                              env={**{k: v for k, v in os.environ.items() if not k.startswith('LEZ_')},
                                   'PATH': f'{self.bin}:{os.environ["PATH"]}', 'FAKE_INDEXER': state, 'FAKE_DIR': str(self.tmp)})

    def docker_calls(self):
        log = self.tmp / 'docker.log'
        return log.read_text().splitlines() if log.exists() else []

    def test_a_healthy_indexer_is_left_alone(self):
        run = self.repair('healthy')
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn('serves historical reads at the tip (240)', run.stdout)
        self.assertEqual(self.docker_calls(), [])
        self.assertTrue((self.deploy / 'runtime/indexer/rocksdb/000004.log').exists())

    def test_a_fresh_chain_has_nothing_to_repair(self):
        run = self.repair('genesis')
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(self.docker_calls(), [])

    def test_check_only_reports_a_broken_indexer(self):
        run = self.repair('broken', '--check')
        self.assertEqual(run.returncode, 1)
        self.assertEqual(self.docker_calls(), [])
        self.assertTrue((self.deploy / 'runtime/indexer/rocksdb/000004.log').exists())

    def test_a_broken_store_is_emptied_between_stopping_and_starting_the_indexer_alone(self):
        run = self.repair('broken')
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        self.assertEqual(self.docker_calls(), ['docker compose stop indexer',
                                               'docker compose up -d --no-build --no-deps indexer'])
        self.assertEqual(list((self.deploy / 'runtime/indexer').iterdir()), [])
        self.assertIn('historical reads restored', run.stdout)


if __name__ == '__main__':
    unittest.main()
