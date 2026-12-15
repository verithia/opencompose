"""Check the shared Ubuntu runner package setup without invoking apt."""

import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


class UbuntuDependenciesTests(unittest.TestCase):
    def test_package_install_uses_the_same_sources_and_stops_on_refresh_failure(self):
        script = (ROOT / "scripts/install-ubuntu-deps.sh").read_text()
        with tempfile.TemporaryDirectory() as temp:
            apt = Path(temp) / "sources.list.d"
            apt.mkdir()
            (apt / "ubuntu.sources").write_text("Types: deb\n")
            # A shell function records the two commands without touching the host.
            probe = 'sudo() { echo "$@"; return "$status"; }\n' + script.replace("/etc/apt", temp)

            def run(status):
                return subprocess.run(
                    ["bash", "-c", f"status={status}\n{probe}", "install", "desktop"],
                    capture_output=True,
                    text=True,
                )

            options = f"apt-get -o Dir::Etc::sourcelist={apt}/ubuntu.sources -o Dir::Etc::sourceparts=-"
            failed = run(100)
            self.assertEqual(failed.returncode, 100)
            self.assertEqual(failed.stdout.splitlines(), [options + " update"])
            success = run(0)
            self.assertEqual(success.returncode, 0, success.stderr)
            refresh, install = success.stdout.splitlines()
            self.assertEqual(refresh, options + " update")
            self.assertTrue(install.startswith(options + " install -y "))
            self.assertIn("libasound2-dev", install.split())
