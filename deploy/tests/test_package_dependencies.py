"""The release set's dependency requirements admit only the packages it was
built and tested with, and each dependency is declared once.

logosctl 0.3.x resolves every entry of a manifest's `dependencies` on its own
and prefers the highest version that matches. A range on a patched upstream
module (`~0.8.0-sign.1`) also matches the Logos catalog's official lez_core
0.8.0 and its patch releases, and a bare name next to a pinned entry pulls in
the newest official release as well. pin-package-dependencies.sh is run
here on a set of small packages laid out as the module builder writes them
(bare dependency names from metadata.json) and on the set as v0.3.0 pinned it
(each name twice); stage-basecamp-package.sh then installs each package with
its manifest as it is, as Basecamp 0.4.0 verifies it. The catalog's set carries Logos's
chat_module release as fetch-chat-module.sh takes it, the Chat the desks are
built against: the desks require `~` its version and, of Delivery, what it
declares. Nothing here needs Docker or the network; the staging test needs jq.
"""
import hashlib
import io
import json
import pathlib
import re
import shutil
import subprocess
import tarfile
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
PIN = ROOT / 'deploy/scripts/pin-package-dependencies.sh'
STAGE = ROOT / 'deploy/scripts/stage-basecamp-package.sh'
CHAT = ROOT / 'deploy/scripts/fetch-chat-module.sh'

OURS = {
    'lez_atomic_swap_maker': 'apps/basecamp/maker/metadata.json',
    'lez_atomic_swap_taker': 'apps/basecamp/taker/metadata.json',
    'lez_network': 'apps/basecamp/network/metadata.json',
    'lez_zcash_node': 'apps/basecamp/zcash/metadata.json',
    'lez_swap_node': 'modules/lez-swap-node/metadata.json',
    'lez_maker_node': 'modules/lez-maker-node/metadata.json',
    'lez_taker_node': 'modules/lez-taker-node/metadata.json',
}
# Patched upstream modules, and zebrad_module (an unreleased commit that kept
# its last release's version): the version is the one their contracts name.
PATCHED = {
    'lez_core': 'apps/basecamp/common/deps/lez_core.lidl',
    'zebrad_module': 'apps/basecamp/common/deps/zebrad_module.lidl',
}
BLOCKCHAIN_VERSION = re.search(
    r'^readonly BLOCKCHAIN_MODULE_VERSION=(\S+)$',
    (ROOT / 'deploy/scripts/from-scratch.sh').read_text(), re.M).group(1)
# The Logos modules taken as released, at the versions the stack runs.
OFFICIAL = {'chat_module': ('0.4.0', [{'name': 'delivery_module', 'version': '>=0.4.0'}]),
            'delivery_module': ('0.4.0', []), 'blockchain_module': (BLOCKCHAIN_VERSION, [])}



def lidl_version(path):
    return re.search(r'^\s*version "([^"]+)"', (ROOT / path).read_text(), re.M).group(1)


ICON = b'\x89PNG icon'


def write_lgx(path, manifest):
    """A package as the builder lays it out: manifest.json, its assets and one variant."""
    with tarfile.open(path, 'w:gz') as t:
        for name, data in (('manifest.json', json.dumps(manifest, indent=2).encode()),
                           ('assets/icon.png', ICON),
                           ('variants/linux-arm64/assets/icon.png', ICON),
                           ('variants/linux-arm64/' + manifest['main']['linux-arm64'], b'\0plugin')):
            info = tarfile.TarInfo(name)
            info.size = len(data)
            t.addfile(info, io.BytesIO(data))


def read_manifest(path):
    with tarfile.open(path, 'r:gz') as t:
        return json.load(t.extractfile('manifest.json'))


def chat_module(what):
    return subprocess.run(['bash', str(CHAT), '--print', what], check=True,
                          capture_output=True, text=True).stdout.strip()


def release_set(directory, dependencies_of=None):
    """The release set's packages, each with the builder's bare names or with
    dependencies_of(name, names, versions) when given."""
    versions = {n: json.loads((ROOT / p).read_text())['version'] for n, p in OURS.items()}
    versions.update({n: lidl_version(p) for n, p in PATCHED.items()})
    versions.update({n: v for n, (v, _) in OFFICIAL.items()})
    pathlib.Path(directory).mkdir(parents=True, exist_ok=True)
    paths = []
    for name, version in versions.items():
        if name in OURS:
            names = json.loads((ROOT / OURS[name]).read_text())['dependencies']
        else:
            names = OFFICIAL.get(name, (None, []))[1]
        deps = dependencies_of(name, names, versions) if dependencies_of else list(names)
        path = pathlib.Path(directory) / f'{name}.lgx'
        kind = 'ui_qml' if OURS.get(name, '').startswith('apps/') else 'core'
        write_lgx(path, {'name': name, 'version': version, 'type': kind, 'manifestVersion': '0.3.0',
                         'dependencies': deps, 'main': {'linux-arm64': f'{name}_plugin.so'},
                         'hashes': {'root': hashlib.sha256(name.encode()).hexdigest(),
                                    'variants/linux-arm64': hashlib.sha256(b'\0plugin').hexdigest()}})
        paths.append(path)
    return versions, paths


def v030_pins(name, names, versions):
    """What pin-package-dependencies.sh wrote at v0.3.0: a range, then the bare name."""
    if name not in OURS:
        return list(names)
    return [{'name': n, 'version': '~' + versions[n]} for n in names] + list(names)


def pin(paths, out, check=True):
    run = subprocess.run(['bash', str(PIN), '--out', str(out), *map(str, paths)], check=check,
                         capture_output=True, text=True)
    if not check:
        return run
    return {p.stem: read_manifest(p) for p in pathlib.Path(out).glob('*.lgx')}


class PinnedDependencies(unittest.TestCase):
    def setUp(self):
        self.tmp = pathlib.Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)

    def check_set(self, versions, pinned):
        for name in OURS:
            deps = pinned[name]['dependencies']
            self.assertTrue(deps, name)
            # (2) every dependency once, and never as a bare name
            self.assertTrue(all(isinstance(d, dict) for d in deps), f'{name}: bare name in {deps}')
            listed = [d['name'] for d in deps]
            self.assertEqual(len(listed), len(set(listed)), f'{name} lists a dependency twice: {listed}')
            self.assertEqual(listed, json.loads((ROOT / OURS[name]).read_text())['dependencies'], name)
            for d in deps:
                if d['name'] == 'delivery_module' and d['version'] == '>=0.4.0':
                    # (5) what the set's chat_module 0.4.0 requires of it
                    continue
                if d['name'] in OFFICIAL and '-' not in versions[d['name']]:
                    # (4) the Logos modules we take unchanged: a patch release may stand in
                    self.assertEqual(d['version'], '~' + versions[d['name']], f'{name} -> {d}')
                else:
                    # (1) the patched upstream modules and (3) our own packages:
                    # exactly the version in the set, which no official release is
                    self.assertEqual(d['version'], versions[d['name']], f'{name} -> {d}')

    def test_the_builders_set_is_pinned_exactly_and_once(self):
        versions, paths = release_set(self.tmp / 'in')
        self.check_set(versions, pin(paths, self.tmp / 'out'))

    def test_the_v0_3_0_set_pins_again_to_the_same_manifests(self):
        versions, paths = release_set(self.tmp / 'in', v030_pins)
        again = pin(paths, self.tmp / 'again')
        self.check_set(versions, again)
        _, fresh = release_set(self.tmp / 'fresh')
        self.assertEqual(again, pin(fresh, self.tmp / 'out'))

    def test_the_patched_modules_are_required_exactly(self):
        versions, paths = release_set(self.tmp / 'in')
        pinned = pin(paths, self.tmp / 'out')
        required = {d['name']: d['version'] for n in OURS for d in pinned[n]['dependencies']}
        self.assertEqual(required['lez_core'], '0.8.0-sign.1')
        self.assertEqual(required['zebrad_module'], '0.2.0')
        for name in PATCHED:
            self.assertNotRegex(required[name], r'^[~^<>=*]', name)

    def test_only_our_manifests_change(self):
        _, paths = release_set(self.tmp / 'in')
        out = self.tmp / 'out'
        pinned = pin(paths, out)
        for path in paths:
            name = path.stem
            if name not in OURS:
                self.assertEqual((out / path.name).read_bytes(), path.read_bytes(), name)
            self.assertEqual(pinned[name]['hashes'], read_manifest(path)['hashes'], name)
        rows = {r.split('\t')[0]: r.split('\t') for r in (out / 'packages.tsv').read_text().splitlines()[1:]}
        self.assertEqual(rows['lez_swap_node'][3], 'lez_core 0.8.0-sign.1')

    def test_the_catalogs_chat_is_the_release_the_desks_are_built_against(self):
        # the set's Chat is Logos's release at the tag apps/basecamp/flake.lock
        # pins, and the desks require `~` its version: no cut of Chat of our own
        lock = json.loads((ROOT / 'apps/basecamp/flake.lock').read_text())
        ref = lock['nodes'][lock['nodes'][lock['root']]['inputs']['chat_module']]['original']['ref']
        self.assertEqual(ref, 'v' + chat_module('version'))
        self.assertEqual(OFFICIAL['chat_module'][0], chat_module('version'))
        self.assertNotIn('-', chat_module('version'))

    def test_ours_take_the_requirement_chat_0_4_declares(self):
        # chat_module 0.4.0 requires delivery_module >=0.4.0; a desk's own
        # `~0.4.0` beside it would be a second requirement of one name
        _, paths = release_set(self.tmp / 'in')
        pinned = pin(paths, self.tmp / 'out')
        for desk in ('lez_atomic_swap_maker', 'lez_atomic_swap_taker'):
            required = {d['name']: d['version'] for d in pinned[desk]['dependencies']}
            self.assertEqual(required['delivery_module'], '>=0.4.0', desk)
            self.assertEqual(required['chat_module'], '~0.4.0', desk)

    def test_two_requirements_of_one_name_are_refused(self):
        def two_ways(name, names, versions):
            if name == 'chat_module':
                return [{'name': 'delivery_module', 'version': '>=0.3.0'}]
            if name == 'blockchain_module':
                return [{'name': 'delivery_module', 'version': '~0.4.0'}]
            return list(names)
        _, paths = release_set(self.tmp / 'in', two_ways)
        run = pin(paths, self.tmp / 'out', check=False)
        self.assertNotEqual(run.returncode, 0)
        self.assertIn('delivery_module is required in more than one way', run.stderr)

    def chat_package(self, path, sha_of=None, **manifest):
        """A Chat package and the fetch script, its pinned sha256 set to the
        package's (or sha_of's), run on it."""
        write_lgx(path, {'name': 'chat_module', 'version': chat_module('version'),
                         'dependencies': [{'name': 'delivery_module', 'version': '>=0.4.0'}],
                         'main': {'linux-arm64': 'chat_module_plugin.so'}, 'hashes': {'root': '0' * 64}, **manifest})
        digest = hashlib.sha256((sha_of or path).read_bytes()).hexdigest()
        script = self.tmp / 'repo/deploy/scripts/fetch-chat-module.sh'
        script.parent.mkdir(parents=True, exist_ok=True)
        (self.tmp / 'repo/apps/basecamp').mkdir(parents=True, exist_ok=True)
        shutil.copy(ROOT / 'apps/basecamp/flake.lock', self.tmp / 'repo/apps/basecamp/flake.lock')
        script.write_text(re.sub(r'^readonly CHAT_MODULE_SHA256=\S+$', f'readonly CHAT_MODULE_SHA256={digest}',
                                 CHAT.read_text(), flags=re.M))
        out = self.tmp / 'out' / 'chat_module.lgx'
        return subprocess.run(['bash', str(script), '--from', str(path), '--out', str(out)],
                              capture_output=True, text=True), out

    def test_the_chat_module_is_the_pinned_release_unchanged(self):
        self.assertRegex(chat_module('source-sha256'), r'^[0-9a-f]{64}$')
        fake = self.tmp / 'chat_module.lgx'
        write_lgx(fake, {'name': 'chat_module', 'version': chat_module('version'),
                         'dependencies': [{'name': 'delivery_module', 'version': '>=0.4.0'}],
                         'main': {'linux-arm64': 'chat_module_plugin.so'}})
        run = subprocess.run(['bash', str(CHAT), '--from', str(fake), '--out', str(self.tmp / 'out.lgx')],
                             capture_output=True, text=True)
        self.assertEqual(run.returncode, 65, run.stderr)
        self.assertIn(f"not the chat_module {chat_module('version')} release", run.stderr)
        self.assertFalse((self.tmp / 'out.lgx').exists())
        # a package with the pinned digest is written byte for byte
        run, out = self.chat_package(self.tmp / 'release.lgx')
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(out.read_bytes(), (self.tmp / 'release.lgx').read_bytes())

    def test_a_chat_with_a_bare_delivery_is_refused(self):
        # issue #147: a bare delivery_module plans the newest Delivery beside
        # the desks' requirement
        run, out = self.chat_package(self.tmp / 'bare.lgx', dependencies=['delivery_module'])
        self.assertEqual(run.returncode, 1, run.stderr)
        self.assertIn('with a versioned delivery_module', run.stderr)
        self.assertFalse(out.exists())

    @unittest.skipUnless(shutil.which('jq'), 'jq is required by stage-basecamp-package.sh')
    def test_the_images_install_each_package_as_basecamp_0_4_verifies_it(self):
        # Basecamp 0.4.0 checks an installed package against the hashes of the
        # manifest beside it (lgx_verify_installed_tree), the package's assets/
        # included, and refuses one whose manifest was rewritten.
        _, paths = release_set(self.tmp / 'in')
        pin(paths, self.tmp / 'out')
        deploy = self.tmp / 'deploy'
        (deploy / 'scripts').mkdir(parents=True)
        shutil.copy(STAGE, deploy / 'scripts')
        stage = deploy / 'scripts' / STAGE.name
        for name, kind in (('lez_atomic_swap_maker', 'maker'), ('lez_swap_node', 'module'),
                           ('lez_core', 'module')):
            subprocess.run(['bash', str(stage), str(self.tmp / 'out' / f'{name}.lgx'), kind, 'linux-arm64'],
                           check=True, capture_output=True, text=True)
        installed = {
            'lez_atomic_swap_maker': deploy / 'images/basecamp-ui/assets/maker-user/plugins/lez_atomic_swap_maker',
            'lez_swap_node': deploy / 'images/basecamp-ui/assets/bundle/modules/lez_swap_node',
            'lez_core': deploy / 'images/basecamp-ui/assets/bundle/modules/lez_core',
        }
        for name, directory in installed.items():
            with tarfile.open(self.tmp / 'out' / f'{name}.lgx', 'r:gz') as t:
                packaged = t.extractfile('manifest.json').read()
            self.assertEqual((directory / 'manifest.json').read_bytes(), packaged, name)
            self.assertEqual((directory / 'assets/icon.png').read_bytes(), ICON, name)
            self.assertFalse((directory / 'assets/assets').exists(), name)
            self.assertEqual((directory / 'variant').read_text(), 'linux-arm64\n', name)
            self.assertEqual((directory / f'{name}_plugin.so').read_bytes(), b'\0plugin', name)
        self.assertEqual(json.loads((installed['lez_swap_node'] / 'manifest.json').read_text())['dependencies'],
                         [{'name': 'lez_core', 'version': json.loads(
                             (installed['lez_core'] / 'manifest.json').read_text())['version']}])

    def test_the_role_images_install_their_node_package_as_packaged(self):
        for role in ('maker', 'taker'):
            dockerfile = (ROOT / f'deploy/images/{role}-node/Dockerfile').read_text()
            self.assertIn('cp "$unpacked/manifest.json" "$module/manifest.json"', dockerfile, role)
            # merged into the variant's tree, never nested as assets/assets
            self.assertIn('cp -R "$unpacked/assets/." "$module/assets/"', dockerfile, role)
            self.assertNotIn('.dependencies |= map', dockerfile, role)


if __name__ == '__main__':
    unittest.main()
