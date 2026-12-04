"""up.sh's image step builds the wallet-module image as well.

The wallet-module image (compose services `tools` and `heartbeat`, outside the
default profile) carries the escrow deployer and the identity tool the market
bootstrap runs. `docker compose build` leaves it out; if up.sh built it only
when it was missing, `up.sh --build` after a re-pinned escrow guest ran the
bootstrap with the old deployer, and the bootstrap refused the deployment of
the old image id.

The test runs the `[2/6] images` step of up.sh on its own, with a fake
`docker` on PATH that logs each call and reports every image present.
"""
import os
import pathlib
import re
import stat
import subprocess
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[2]
UP = ROOT / 'deploy/scripts/up.sh'

FAKE_DOCKER = """#!/usr/bin/env bash
printf '%s\\n' "$*" >> "$DOCKER_LOG"
case "$*" in
  "image inspect "*) [[ " ${MISSING_IMAGES:-} " != *" ${3} "* ]] ;;
  *) exit 0 ;;
esac
"""


def image_step() -> str:
    text = UP.read_text()
    start = text.index('echo "[2/6] images…"')
    end = text.index('\nesac\n', start) + len('\nesac\n')
    return text[start:end]


class UpImageStep(unittest.TestCase):
    def run_step(self, build: int, missing: str = '') -> list[str]:
        with tempfile.TemporaryDirectory() as tmp:
            tmp = pathlib.Path(tmp)
            (tmp / 'bin').mkdir()
            docker = tmp / 'bin/docker'
            docker.write_text(FAKE_DOCKER)
            docker.chmod(docker.stat().st_mode | stat.S_IXUSR)
            (tmp / 'compose.yaml').write_text('services: {}\n')
            (tmp / 'images').mkdir()
            log = tmp / 'docker.log'
            script = (f'set -euo pipefail\nBUILD={build}\nmonero_services=()\nmonero_profile=()\n'
                      + image_step())
            env = dict(os.environ, PATH=f"{tmp / 'bin'}:{os.environ['PATH']}", DOCKER_LOG=str(log),
                       MISSING_IMAGES=missing, LEZ_IMAGE_PREFIX='t', LEZ_IMAGE_TAG='local', LEZ_IMAGES='build')
            subprocess.run(['bash', '-c', script], cwd=tmp, env=env, check=True,
                           stdout=subprocess.DEVNULL)
            return log.read_text().splitlines() if log.exists() else []

    def test_build_rebuilds_the_wallet_module_image_that_is_present(self):
        calls = self.run_step(build=1)
        self.assertIn('compose build', calls)
        self.assertIn('compose --profile tools build tools', calls)

    def test_a_missing_wallet_module_image_is_built_without_build(self):
        calls = self.run_step(build=0, missing='t-wallet-module:local')
        self.assertIn('compose --profile tools build tools', calls)

    def test_without_build_a_present_wallet_module_image_is_kept(self):
        calls = self.run_step(build=0)
        self.assertFalse([c for c in calls if re.search(r'\bbuild\b', c)], calls)


if __name__ == '__main__':
    unittest.main()
