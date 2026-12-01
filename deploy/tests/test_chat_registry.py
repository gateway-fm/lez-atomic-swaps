"""The devnet publishes nothing to a public service. chat_module v0.4.0
publishes its account to a contact registry at init (by default Logos's
public one; LOGOS_CHAT_CONTACT_REGISTRY_URL overrides it); every Basecamp of the stack names a loopback address instead, and no
deploy file names any other registry (ADR 0229)."""

import pathlib
import re
import unittest
from urllib.parse import urlparse

ROOT = pathlib.Path(__file__).resolve().parents[2]
DEPLOY = ROOT / 'deploy'
PUBLIC = 'chat-kc' + '.logos.co'  # the public registry's domain
SETTING = re.compile(r'LOGOS_CHAT_CONTACT_REGISTRY_URL[=:]\s*["\']?([^\s"\'\\]+)')


def deploy_files():
    for path in DEPLOY.rglob('*'):
        if path.is_file() and 'runtime' not in path.relative_to(DEPLOY).parts[:1] \
                and path.suffix in ('.yaml', '.yml', '.sh', '.py', '.env', '') or path.name == 'Dockerfile':
            if path.is_file() and 'assets' not in path.parts:
                yield path


class ContactRegistry(unittest.TestCase):
    def test_every_named_registry_is_loopback(self):
        named = []
        for path in deploy_files():
            try:
                text = path.read_text()
            except (UnicodeDecodeError, OSError):
                continue
            for value in SETTING.findall(text):
                named.append((path, value))
                self.assertIn(urlparse(value).hostname, ('127.0.0.1', 'localhost', '::1'), f'{path}: {value}')
            self.assertNotIn(PUBLIC, text, path)
        self.assertTrue(named)

    def test_both_role_basecamps_and_the_image_set_it(self):
        compose = (DEPLOY / 'compose.yaml').read_text()
        for role in ('maker', 'taker'):
            block = compose[compose.index(f'\n  {role}-node:'):]
            block = block[:block.index('\n    volumes:')]
            self.assertIn('LOGOS_CHAT_CONTACT_REGISTRY_URL: http://127.0.0.1:9', block, role)
        self.assertIn('LOGOS_CHAT_CONTACT_REGISTRY_URL=http://127.0.0.1:9',
                      (DEPLOY / 'images/basecamp-ui/Dockerfile').read_text())


if __name__ == '__main__':
    unittest.main()
