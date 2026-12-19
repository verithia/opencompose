"""Keep the packaged bundles within their distribution and size policy."""

import importlib.util
import json
import os
import plistlib
import subprocess
import sys
import tempfile
import unittest
import xml.etree.ElementTree as ET
import zipfile
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
TAURI = ROOT / "crates/oc-gui/frontend/src-tauri"


class ProjectFileAssociationTests(unittest.TestCase):
    def setUp(self):
        self.config = json.loads((TAURI / "tauri.conf.json").read_text())
        self.bundle = self.config["bundle"]
        (self.association,) = [item for item in self.bundle["fileAssociations"] if "ocp" in item["ext"]]

    def test_macos_exports_its_project_document_type(self):
        self.assertEqual(self.association["role"], "Editor")
        self.assertEqual(self.association["rank"], "Owner")
        exported = self.association["exportedType"]
        self.assertEqual(exported["identifier"], f"{self.config['identifier']}.project")
        self.assertEqual(set(exported["conformsTo"]), {"public.data", "public.content"})

    def test_windows_uses_the_shared_installer_association(self):
        override = json.loads((TAURI / "tauri.windows.conf.json").read_text())
        self.assertNotIn("fileAssociations", override.get("bundle", {}))
        self.assertEqual(self.association["name"], "OpenCompose Project")
        self.assertEqual(self.association["ext"], ["ocp"])

    def test_linux_bundle_payloads_map_ocp_to_the_launcher_mime_type(self):
        linux = self.bundle["linux"]
        destination = f"/usr/share/mime/packages/{self.config['identifier']}.xml"
        namespace = {"m": "http://www.freedesktop.org/standards/shared-mime-info"}
        for target in ("deb", "appimage"):
            with self.subTest(target=target):
                source = TAURI / linux[target]["files"][destination]
                root = ET.parse(source).getroot()
                entry = root.find("m:mime-type", namespace)
                self.assertEqual(entry.attrib["type"], self.association["mimeType"])
                self.assertIn({"pattern": "*.ocp"}, [glob.attrib for glob in entry.findall("m:glob", namespace)])

    def test_deb_requires_both_mime_and_desktop_handler_cache_updates(self):
        dependencies = self.bundle["linux"]["deb"]["depends"]
        self.assertIn("shared-mime-info", dependencies)
        self.assertIn("desktop-file-utils", dependencies)

    def test_linux_launcher_passes_one_file_to_the_existing_open_handler(self):
        template = (TAURI / self.bundle["linux"]["deb"]["desktopTemplate"]).read_text()
        self.assertIn("Exec={{exec}} %f", template.splitlines())
        self.assertIn("MimeType={{mime_type}};", template.splitlines())


class LinuxPackagingTests(unittest.TestCase):
    def test_deb_requires_the_alsa_runtime_on_both_package_naming_schemes(self):
        config = json.loads((TAURI / "tauri.conf.json").read_text())
        dependencies = config["bundle"]["linux"]["deb"]["depends"]
        self.assertIn("libasound2t64 | libasound2", dependencies)


class TerminalPackageTests(unittest.TestCase):
    def setUp(self):
        spec = importlib.util.spec_from_file_location("package_cli", ROOT / "scripts/package-cli.py")
        self.cli = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.cli)
        self.version = json.loads((TAURI.parent / "package.json").read_text())["version"]
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.binary = self.root / "terminal fixture"
        self.binary.write_bytes(b"client")
        self.binary.chmod(0o755)
        self.out = self.root / "downloads"

    def test_distinct_downloads_verify_extracted_executable_and_include_notices(self):
        def inspect(client, host, work, version):
            self.assertEqual(client.parent, work)
            self.assertNotEqual(client, self.binary)
            self.assertEqual(client.read_bytes(), b"client")
            self.assertEqual(version, self.version)

        with (
            mock.patch.object(subprocess, "check_output", return_value=f"ocp {self.version}"),
            mock.patch.object(self.cli, "check_session", side_effect=inspect) as check,
        ):
            for platform in self.cli.PLATFORMS:
                with self.subTest(platform=platform):
                    archive = self.cli.package(self.binary, self.binary, platform, self.out)
                    self.assertEqual(archive.name, f"OpenCompose-CLI-{self.version}-{platform}.zip")
                    name = "ocp.exe" if platform == "Windows-x86_64" else "ocp"
                    with zipfile.ZipFile(archive) as contents:
                        self.assertCountEqual(contents.namelist(), [name, "LICENSE", "THIRD_PARTY_LICENSES.txt"])
                        self.assertEqual(contents.read("LICENSE"), (ROOT / "LICENSE").read_bytes())
                        self.assertTrue(contents.read("THIRD_PARTY_LICENSES.txt"))
            self.assertEqual(check.call_count, 3)

    def test_wrong_client_version_never_starts_host_or_publishes_zip(self):
        with (
            mock.patch.object(subprocess, "check_output", return_value="ocp incompatible"),
            mock.patch.object(self.cli, "check_session") as launch,
        ):
            with self.assertRaisesRegex(RuntimeError, "version"):
                self.cli.package(self.binary, self.binary, "Linux-x86_64", self.out)
            launch.assert_not_called()
        self.assertEqual(list(self.out.iterdir()), [])

    def test_extracts_and_selects_the_native_installer_payload(self):
        for platform, directory, installer, relative_host, tool in (
            ("Linux-x86_64", "deb", "OpenCompose.deb", "usr/bin/oc-gui", "dpkg-deb"),
            ("Windows-x86_64", "msi", "OpenCompose.msi", "PFiles/OpenCompose/oc-gui.exe", "msiexec.exe"),
        ):
            with self.subTest(platform=platform):
                bundles = self.root / directory
                bundles.mkdir()
                (bundles / installer).touch()
                work = self.root / platform
                work.mkdir()
                host = work / "desktop" / relative_host

                def extract(command, *, timeout):
                    self.assertEqual(command[0], tool)
                    self.assertIn((bundles / installer).resolve(), command)
                    if directory == "msi":
                        self.assertIn(f"TARGETDIR={work / 'desktop'}", command)
                    else:
                        self.assertEqual(command[-1], work / "desktop")
                    host.parent.mkdir(parents=True)
                    host.touch(mode=0o755)
                    return subprocess.CompletedProcess(command, 0)

                with mock.patch.object(subprocess, "run", side_effect=extract):
                    self.assertEqual(self.cli.extract_host(self.root, platform, work), host)

    def test_extraction_rejects_missing_installer_failed_command_and_missing_host(self):
        bundles = self.root / "deb"
        bundles.mkdir()
        with mock.patch.object(subprocess, "run") as run:
            with self.assertRaisesRegex(RuntimeError, "one desktop installer"):
                self.cli.extract_host(self.root, "Linux-x86_64", self.root)
            run.assert_not_called()
        (bundles / "OpenCompose.deb").touch()
        work = self.root / "failed"
        work.mkdir()
        with mock.patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 2)):
            with self.assertRaisesRegex(RuntimeError, "exit code 2"):
                self.cli.extract_host(self.root, "Linux-x86_64", work)
        work = self.root / "empty"
        work.mkdir()
        with mock.patch.object(subprocess, "run", return_value=subprocess.CompletedProcess([], 0)):
            with self.assertRaisesRegex(RuntimeError, "one native desktop host"):
                self.cli.extract_host(self.root, "Linux-x86_64", work)

    def test_wait_for_host_exit_is_bounded(self):
        endpoint = self.root / "agent.json"
        endpoint.touch()
        with mock.patch.object(self.cli.time, "monotonic", side_effect=[0, 16]):
            with self.assertRaisesRegex(RuntimeError, "endpoint on exit"):
                self.cli.wait_for_host_exit(endpoint)

    def test_client_timeout_does_not_report_the_command_or_its_output(self):
        with mock.patch.object(subprocess, "run", side_effect=subprocess.TimeoutExpired(["private"], 55)):
            with self.assertRaisesRegex(RuntimeError, "^Session start timed out$") as caught:
                self.cli.check_session(self.binary, self.binary, self.root, self.version)
            self.assertTrue(caught.exception.__suppress_context__)

    def test_malformed_client_output_stays_private(self):
        def malformed(command, **options):
            return subprocess.CompletedProcess(command, 0, b"\xffprivate")

        with mock.patch.object(subprocess, "run", side_effect=malformed):
            with self.assertRaisesRegex(RuntimeError, "^Session start returned invalid JSON$") as caught:
                self.cli.check_session(self.binary, self.binary, self.root, self.version)
            self.assertTrue(caught.exception.__suppress_context__)

    def test_restart_uses_the_conversation_and_binds_to_a_fresh_host(self):
        def reply(host):
            return {
                "ok": True,
                "mode": "standalone",
                "clips": True,
                "version": self.version,
                "host": host,
                "session": "conversation",
            }

        stop = {"ok": True, "shutdown": True}
        replies = [reply("first"), {"ok": True}, stop, reply("second"), {"ok": True}, stop]
        with mock.patch.object(
            subprocess,
            "run",
            side_effect=[subprocess.CompletedProcess([], 0, json.dumps(row).encode()) for row in replies],
        ) as run:
            self.cli.check_session(self.binary, self.binary, self.root, self.version)
        restart = run.call_args_list[3].args[0]
        self.assertNotIn("--host", restart)
        self.assertNotIn("--title", restart)
        self.assertEqual(restart[-2:], ["--session", "conversation"])
        self.assertEqual(run.call_args.args[0][-5:], ["--host", "second", "--session", "conversation", "shutdown"])

    def test_status_failure_still_shuts_down_only_the_bound_host(self):
        replies = [
            {
                "ok": True,
                "session": "conversation",
                "host": "instance",
                "version": self.version,
                "mode": "standalone",
                "clips": True,
            },
            {"ok": False},
            {"ok": True, "shutdown": True},
        ]

        def invoke(command, **options):
            self.assertEqual(options["stdin"], subprocess.DEVNULL)
            self.assertTrue(options["capture_output"])
            return subprocess.CompletedProcess(command, 0, json.dumps(replies.pop(0)).encode())

        with mock.patch.object(subprocess, "run", side_effect=invoke) as run:
            with self.assertRaisesRegex(RuntimeError, "status"):
                self.cli.check_session(self.binary, self.binary, self.root, self.version)
            self.assertEqual(
                run.call_args.args[0][-5:], ["--host", "instance", "--session", "conversation", "shutdown"]
            )
            self.assertEqual(run.call_args.kwargs["env"]["OPENCOMPOSE_CONFIG_DIR"], str(self.root / "profile"))


class WindowsPackagingTests(unittest.TestCase):
    def test_default_installer_downloads_the_runtime_only_when_missing(self):
        config = json.loads((TAURI / "tauri.conf.json").read_text())
        mode = config["bundle"]["windows"]["webviewInstallMode"]
        self.assertEqual(mode["type"], "downloadBootstrapper")

    def test_windows_override_preserves_the_runtime_distribution_policy(self):
        config = json.loads((TAURI / "tauri.windows.conf.json").read_text())
        windows = config.get("bundle", {}).get("windows", {})
        self.assertNotIn("webviewInstallMode", windows)

    def test_bundle_command_is_portable_to_the_windows_default_shell(self):
        workflow = (ROOT / ".github/workflows/package.yml").read_text()
        step = workflow.split("      - name: Build the bundle\n", 1)[1].split("\n      - name:", 1)[0]
        command = next(
            line.strip().removeprefix("run: ") for line in step.splitlines() if line.strip().startswith("run: ")
        )
        self.assertTrue(command.startswith("npm run tauri build -- "), command)
        self.assertIn("--target ${{ matrix.target }}", command)
        self.assertIn("--bundles ${{ matrix.bundles }}", command)
        self.assertTrue(command.endswith("-- --locked"), command)
        self.assertNotIn("\\", command)


@unittest.skipUnless(sys.platform == "darwin", "macOS bundle validation uses plutil")
class MacOSSmokeExecutableTests(unittest.TestCase):
    def test_rejects_missing_or_invalid_declared_binary_without_running_the_sidecar(self):
        script = TAURI.parent / "scripts/smoke-macos.sh"
        cases = [
            ({}, "no valid CFBundleExecutable"),
            ({"CFBundleExecutable": 42}, "no valid CFBundleExecutable"),
            ({"CFBundleExecutable": "oc-gui"}, "declared bundle executable is missing"),
            ({"CFBundleExecutable": "./bridge"}, "invalid CFBundleExecutable name"),
        ]
        with tempfile.TemporaryDirectory() as folder:
            bundle = Path(folder) / "OpenCompose.app"
            macos = bundle / "Contents/MacOS"
            macos.mkdir(parents=True)
            sidecar = macos / "bridge"
            sidecar.write_text('#!/bin/sh\nprintf "sidecar launched\\n"\n')
            sidecar.chmod(0o755)
            for info, error in cases:
                with self.subTest(info=info):
                    (bundle / "Contents/Info.plist").write_bytes(plistlib.dumps(info))
                    run = subprocess.run(
                        ["bash", str(script), str(bundle)],
                        capture_output=True,
                        text=True,
                        timeout=10,
                    )
                    self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
                    self.assertIn(error, run.stderr)
                    self.assertNotIn("smoke: launching", run.stdout)
                    self.assertNotIn("sidecar launched", run.stdout)

    def test_removes_its_logs_when_the_declared_executable_exits(self):
        script = TAURI.parent / "scripts/smoke-macos.sh"
        version = json.loads((TAURI.parent / "package.json").read_text())["version"]
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            bundle = root / "release/bundle/macos/OpenCompose.app"
            macos = bundle / "Contents/MacOS"
            macos.mkdir(parents=True)
            (bundle / "Contents/Info.plist").write_bytes(
                plistlib.dumps(
                    {
                        "CFBundleExecutable": "oc-gui",
                        "CFBundleShortVersionString": version,
                        "CFBundleVersion": version,
                    }
                )
            )
            executable = macos / "oc-gui"
            executable.write_text('#!/bin/sh\nprintf "test launch failure\\n"\nexit 3\n')
            executable.chmod(0o755)
            run = subprocess.run(
                ["bash", str(script)],
                env=os.environ | {"TMPDIR": folder, "CARGO_TARGET_DIR": folder},
                capture_output=True,
                text=True,
                timeout=10,
            )
            self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
            self.assertIn("test launch failure", run.stderr)
            self.assertIn("app exited during startup", run.stderr)
            self.assertEqual(list(root.iterdir()), [root / "release"])


class BundleBudgetTests(unittest.TestCase):
    def budget_step(self):
        workflow = (ROOT / ".github/workflows/package.yml").read_text()
        return workflow.split("      - name: Check the bundle size budgets\n", 1)[1].split("\n      - name:", 1)[0]

    def test_every_downloadable_format_is_held_to_100_mib(self):
        step = self.budget_step()
        downloads = step.split("downloads=(", 1)[1].split(")", 1)[0]
        for pattern in ("dmg/*.dmg", "deb/*.deb", "msi/*.msi", "nsis/*.exe"):
            self.assertIn(pattern, downloads)
        self.assertIn('check-bundle-size.sh --limit-mib 100 "${downloads[@]}"', step)

    def test_self_contained_bundles_are_held_to_150_mib(self):
        step = self.budget_step()
        self_contained = step.split("self_contained=(", 1)[1].split(")", 1)[0]
        self.assertIn("macos/*.app", self_contained)
        self.assertIn("appimage/*.AppImage", self_contained)
        self.assertIn('check-bundle-size.sh --limit-mib 150 "${self_contained[@]}"', step)

    def run_check(self, *args):
        script = ROOT / "scripts/check-bundle-size.sh"
        with tempfile.TemporaryDirectory() as folder:
            artifact = Path(folder) / "artifact.bin"
            artifact.write_bytes(b"\1" * 1024 * 1024 * 2)
            env = {"PATH": "/usr/bin:/bin"}
            return subprocess.run(["bash", str(script), *args, str(artifact)], env=env, capture_output=True)

    def test_the_limit_flag_sets_the_enforced_size(self):
        self.assertEqual(self.run_check("--limit-mib", "1").returncode, 1)
        self.assertEqual(self.run_check("--limit-mib", "3").returncode, 0)

    def test_a_malformed_limit_is_a_usage_error(self):
        self.assertEqual(self.run_check("--limit-mib", "0").returncode, 2)
        self.assertEqual(self.run_check("--limit-mib", "x").returncode, 2)


class ReleaseWorkflowTests(unittest.TestCase):
    def workflow(self, name):
        return (ROOT / ".github/workflows" / name).read_text()

    def test_release_bundles_come_from_the_packaging_workflow(self):
        release = self.workflow("release.yml")
        package = self.workflow("package.yml")
        self.assertIn("uses: ./.github/workflows/package.yml\n    with:\n      tag: ${{ inputs.tag }}", release)
        self.assertIn("  workflow_call:\n", package)
        self.assertIn("ref: ${{ inputs.tag || github.ref }}", package)

    def test_the_draft_waits_for_the_served_index_and_the_bundles(self):
        release = self.workflow("release.yml")
        self.assertIn("permissions:\n  contents: read\n", release)
        draft = release.split("\n  draft:\n", 1)[1]
        self.assertIn("needs: [index, package]", draft)
        self.assertIn("permissions:\n      contents: write", draft)
        self.assertIn("--draft", draft)
        self.assertIn("--verify-tag", draft)
        index = release.split("\n  index:\n", 1)[1].split("\n  package:\n", 1)[0]
        self.assertIn("for file in index.json index.json.sig; do", index)
        self.assertIn('cmp -s "served-$file" "plugin-index/$file"', index)

    def test_the_version_gate_covers_tag_pushes_and_release_calls(self):
        package = self.workflow("package.yml")
        tag_line = next(line for line in package.splitlines() if line.strip().startswith("RELEASE_TAG:"))
        self.assertIn("inputs.tag", tag_line)
        self.assertIn("refs/tags/", tag_line)
        gate = package.split("      - name: Verify the tag matches the package version\n", 1)[1].split(
            "\n      - name:", 1
        )[0]
        self.assertIn("if: env.RELEASE_TAG != ''", gate)


if __name__ == "__main__":
    unittest.main()
