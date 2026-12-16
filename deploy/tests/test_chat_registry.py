"""The devnet publishes nothing to a public service. chat_module v0.4.0
publishes its account to a contact registry at init (by default Logos's
public one; LOGOS_CHAT_CONTACT_REGISTRY_URL overrides it). The direct
transport's Basecamps name a loopback address nothing listens on (ADR 0229);
the Logos transport's name the devnet's own registry, compose.yaml's
chat-registry (ADR 0230). No deploy file names any other registry."""

import pathlib
import re
import unittest
from urllib.parse import urlparse

ROOT = pathlib.Path(__file__).resolve().parents[2]
DEPLOY = ROOT / 'deploy'
PUBLIC = 'chat-kc' + '.logos.co'  # the public registry's domain
SETTING = re.compile(r'LOGOS_CHAT_CONTACT_REGISTRY_URL[=:]\s*["\']?([^\s"\'\\]+)')
DEVNET_REGISTRY = 'http://${LEZ_CONTAINER_PREFIX:-${LEZ_STACK_PREFIX:-lez}}-chat-registry:7400'


def deploy_files():
    for path in DEPLOY.rglob('*'):
        if path.is_file() and 'runtime' not in path.relative_to(DEPLOY).parts[:1] \
                and path.suffix in ('.yaml', '.yml', '.sh', '.py', '.env', '') or path.name == 'Dockerfile':
            if path.is_file() and 'assets' not in path.parts:
                yield path


def service_block(compose, name):
    block = compose[compose.index(f'\n  {name}:'):]
    following = re.search(r'\n  [a-z][a-z0-9-]*:\n', block[1:])
    return block[:following.start() + 1] if following else block


class ContactRegistry(unittest.TestCase):
    def test_every_named_registry_is_loopback_or_the_devnets(self):
        named = []
        for path in deploy_files():
            if path.name == 'test_chat_registry.py':
                continue
            try:
                text = path.read_text()
            except (UnicodeDecodeError, OSError):
                continue
            for value in SETTING.findall(text):
                named.append((path, value))
                if value != DEVNET_REGISTRY:
                    self.assertIn(urlparse(value).hostname, ('127.0.0.1', 'localhost', '::1'), f'{path}: {value}')
            self.assertNotIn(PUBLIC, text, path)
        self.assertTrue(named)
        self.assertEqual(sorted(str(p.relative_to(DEPLOY)) for p, v in named if v == DEVNET_REGISTRY),
                         ['compose.logos.yaml', 'compose.logos.yaml'])

    def test_the_direct_transport_names_one_nothing_listens_on(self):
        compose = (DEPLOY / 'compose.yaml').read_text()
        for role in ('maker', 'taker'):
            block = compose[compose.index(f'\n  {role}-node:'):]
            block = block[:block.index('\n    volumes:')]
            self.assertIn('LOGOS_CHAT_CONTACT_REGISTRY_URL: http://127.0.0.1:9', block, role)
        self.assertIn('LOGOS_CHAT_CONTACT_REGISTRY_URL=http://127.0.0.1:9',
                      (DEPLOY / 'images/basecamp-ui/Dockerfile').read_text())

    def test_the_logos_transport_names_the_devnets_registry_for_both_roles(self):
        logos = (DEPLOY / 'compose.logos.yaml').read_text()
        for role in ('maker', 'taker'):
            self.assertIn(f'LOGOS_CHAT_CONTACT_REGISTRY_URL: {DEVNET_REGISTRY}', service_block(logos, f'{role}-node'), role)

    def test_the_registry_service_runs_only_for_the_logos_transport(self):
        block = service_block((DEPLOY / 'compose.yaml').read_text(), 'chat-registry')
        self.assertIn('profiles: [logos]', block)
        self.assertIn('container_name: ${LEZ_CONTAINER_PREFIX:-${LEZ_STACK_PREFIX:-lez}}-chat-registry', block)
        self.assertIn('/registry/chat-registry.py", "--port", "7400"', block)
        self.assertIn('read_only: true', block)
        self.assertIn('cap_drop: ["ALL"]', block)
        self.assertNotIn('ports:', block)
        ui_e2e = (DEPLOY / 'scripts/ui-e2e.sh').read_text()
        self.assertIn('--profile logos up -d --no-build --no-deps --wait chat-registry', ui_e2e)
        self.assertIn('--profile logos', (DEPLOY / 'scripts/down.sh').read_text())
        self.assertIn('--profile logos down', (DEPLOY / 'scripts/lanes.sh').read_text())


if __name__ == '__main__':
    unittest.main()
