"""lanes.sh up checks that each lane wallet holds LEZ on the chain, except a
wallet the chain's genesis deferred (LEZ_GENESIS_DEFERRED_FUNDING in
runtime.env): regress.sh full runs both zec-balance-refusal tests on lanes 1
and 2 of a chain whose genesis created maker-basel-02 with nothing.

lanes.sh runs with a fake curl (every account holds 0) and a gen-config.sh
that records the lane and stops it: the funding check comes before it."""

import json
import os
import pathlib
import shutil
import subprocess
import tempfile
import unittest

SCRIPTS = pathlib.Path(__file__).resolve().parents[1] / 'scripts'
LANE_2 = ('maker-basel-02', 'taker-limmat-02')


def executable(path, text):
    path.write_text(text)
    path.chmod(0o755)


class LaneFunding(unittest.TestCase):
    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        self.deploy = self.tmp / 'deploy'
        scripts = self.deploy / 'scripts'
        scripts.mkdir(parents=True)
        for name in ('lanes.sh', 'lane.sh', 'host.sh'):
            shutil.copy(SCRIPTS / name, scripts)
        self.reached = self.tmp / 'gen-config'
        executable(scripts / 'gen-config.sh', f'#!/bin/sh\necho "$LEZ_LANE" >> {self.reached}\nexit 1\n')
        self.bin = self.tmp / 'bin'
        self.bin.mkdir()
        executable(self.bin / 'curl', '#!/bin/sh\necho \'{"jsonrpc":"2.0","id":1,"result":{"balance":0}}\'\n')
        executable(self.bin / 'docker', '#!/bin/sh\nexit 1\n')
        self.market = self.tmp / 'market'
        for wallet in LANE_2:
            identity = self.market / 'identities' / wallet
            identity.mkdir(parents=True)
            (identity / 'identity.json').write_text(json.dumps({'account_id': f'acct-{wallet}'}))
        (self.deploy / 'runtime').mkdir()

    def lanes_up(self, deferred):
        (self.deploy / 'runtime' / 'runtime.env').write_text(
            f'LEZ_MARKET_ROOT={self.market}\nLEZ_GENESIS_DEFERRED_FUNDING={deferred}\n')
        env = {k: v for k, v in os.environ.items() if not k.startswith('LEZ_')}
        env['PATH'] = f'{self.bin}:{env["PATH"]}'
        run = subprocess.run(['bash', str(self.deploy / 'scripts' / 'lanes.sh'), 'up', '2'], env=env,
                             capture_output=True, text=True, timeout=60)
        log = (self.deploy / 'runtime' / 'lanes' / '2' / 'lanes.log').read_text()
        return self.reached.exists(), log

    def test_a_wallet_the_genesis_deferred_passes_the_funding_check(self):
        reached, log = self.lanes_up('taker-zurich-01,maker-basel-02')
        self.assertIn('maker-basel-02: funding deferred at genesis', log)
        # taker-limmat-02 was not deferred and holds nothing: still refused
        self.assertIn('taker-limmat-02 holds no LEZ on this chain', log)
        self.assertFalse(reached)

    def test_both_wallets_deferred_reach_the_lane_files(self):
        reached, log = self.lanes_up('maker-basel-02,taker-limmat-02')
        self.assertNotIn('holds no LEZ', log)
        self.assertTrue(reached)

    def test_an_unfunded_wallet_the_genesis_did_not_defer_is_refused(self):
        reached, log = self.lanes_up('taker-zurich-01')
        self.assertIn('maker-basel-02 holds no LEZ on this chain', log)
        self.assertFalse(reached)

    def test_a_name_is_matched_whole(self):
        reached, log = self.lanes_up('maker-basel-0,aker-basel-02')
        self.assertIn('maker-basel-02 holds no LEZ on this chain', log)


if __name__ == '__main__':
    unittest.main()
