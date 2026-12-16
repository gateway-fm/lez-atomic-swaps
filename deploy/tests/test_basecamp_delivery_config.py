"""The Basecamp image hands chat_module v0.4.0 the parties' own Delivery
network: chat_module reads delivery_module's createNode JSON from the file
LOGOS_CHAT_DELIVERY_CONFIG_PATH names (it has no init field for it), so the
image's entrypoint writes LEZ_LOGOS_DELIVERY_CONFIG to that file
(deploy/images/basecamp-ui/delivery-config.sh) before Basecamp starts."""

import json
import os
import pathlib
import shutil
import stat
import subprocess
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
IMAGE = ROOT / 'deploy/images/basecamp-ui'
HELPER = IMAGE / 'delivery-config.sh'


def configure(directory, environment):
    script = f'. "{HELPER}"; lez_delivery_config "{directory}"; printf "%s" "${{LOGOS_CHAT_DELIVERY_CONFIG_PATH:-}}"'
    env = {k: v for k, v in os.environ.items() if k not in ('LEZ_LOGOS_DELIVERY_CONFIG', 'LOGOS_CHAT_DELIVERY_CONFIG_PATH')}
    env.update(environment)
    return subprocess.run([shutil.which('bash'), '-euc', script], env=env, check=True,
                          capture_output=True, text=True).stdout


class DeliveryConfig(unittest.TestCase):
    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)

    def test_the_stack_config_reaches_chat_module_as_its_file(self):
        config = {'mode': 'Core', 'messagingOverrides': {'cluster-id': 7341, 'tcp-port': 60000}}
        path = configure(self.tmp / 'chat', {'LEZ_LOGOS_DELIVERY_CONFIG': json.dumps(config)})
        self.assertEqual(path, str(self.tmp / 'chat/delivery-config.json'))
        self.assertEqual(json.loads(pathlib.Path(path).read_text()), config)
        self.assertEqual(stat.S_IMODE(pathlib.Path(path).stat().st_mode), 0o600)

    def test_without_a_config_chat_module_keeps_its_preset(self):
        self.assertEqual(configure(self.tmp / 'chat', {}), '')
        self.assertFalse((self.tmp / 'chat').exists())

    def test_the_entrypoint_configures_before_basecamp_starts(self):
        entrypoint = (IMAGE / 'entrypoint.sh').read_text()
        configured = entrypoint.index('lez_delivery_config ')
        self.assertLess(entrypoint.index('. /usr/local/lib/lez/delivery-config.sh'), configured)
        self.assertLess(configured, entrypoint.index('exec /opt/basecamp/bin/LogosBasecamp'))
        self.assertIn('COPY delivery-config.sh /usr/local/lib/lez/delivery-config.sh',
                      (IMAGE / 'Dockerfile').read_text())

    def test_the_desks_no_longer_pass_a_delivery_config_to_chat_init(self):
        # chat_module v0.4.0's ChatConfig has no delivery_config; our patch
        # that added it (builder/patches/logos-chat-module) is gone.
        bridge = (ROOT / 'apps/basecamp/common/logos_chat_bridge.h').read_text()
        self.assertNotIn('"delivery_config"', bridge)
        self.assertNotIn('LEZ_LOGOS_DELIVERY_CONFIG")', bridge)
        self.assertFalse((ROOT / 'deploy/builder/patches/logos-chat-module').exists())


if __name__ == '__main__':
    unittest.main()
