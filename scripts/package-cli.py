#!/usr/bin/env python3
"""Package the terminal client and exercise the extracted binary with its native host."""

import argparse
import json
import os
import shutil
import subprocess
import tempfile
import time
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
FRONTEND = ROOT / "crates/oc-gui/frontend"
PLATFORMS = ("Linux-x86_64", "Windows-x86_64", "macOS-universal")


def extract_host(bundle_dir, platform, work):
    if platform == "Linux-x86_64":
        installers = sorted((bundle_dir / "deb").glob("*.deb"))
    elif platform == "Windows-x86_64":
        installers = sorted((bundle_dir / "msi").glob("*.msi"))
    else:
        raise RuntimeError(f"Installer extraction is unsupported for {platform}")
    if len(installers) != 1:
        raise RuntimeError(f"Expected one desktop installer for {platform}, found {len(installers)}")

    installer = installers[0].resolve(strict=True)
    payload = work / "desktop"
    payload.mkdir()
    if platform == "Linux-x86_64":
        command = ["dpkg-deb", "-x", installer, payload]
    else:
        command = ["msiexec.exe", "/a", installer, "/qn", "/norestart", f"TARGETDIR={payload}"]
    print("Extracting the desktop installer")
    result = subprocess.run(command, timeout=180)
    if result.returncode != 0:
        raise RuntimeError(f"Installer extraction failed for {platform} with exit code {result.returncode}")

    if platform == "Linux-x86_64":
        host = payload / "usr/bin/oc-gui"
        hosts = [host] if host.is_file() and os.access(host, os.X_OK) else []
    else:
        hosts = [path for path in payload.rglob("oc-gui.exe") if path.is_file()]
    if len(hosts) != 1:
        raise RuntimeError(f"Expected one native desktop host for {platform}, found {len(hosts)}")
    return hosts[0]


def wait_for_host_exit(endpoint):
    deadline = time.monotonic() + 15
    while endpoint.exists():
        if time.monotonic() >= deadline:
            raise RuntimeError("Host did not remove its endpoint on exit")
        time.sleep(0.1)


def check_session(client, host, work, version):
    project = work / "First pass.ocp"
    shutil.copyfile(FRONTEND / "src/ai/clip-example.ocp", project)
    env = dict(os.environ, OPENCOMPOSE_CONFIG_DIR=str(work / "profile"), OPENCOMPOSE_AGENT_PORT="0")

    def invoke(binding, *args):
        print(f"Checking session {args[0]}")
        # Exercise the same reply pipes as a terminal harness. Session start
        # must close both writers even while the desktop host stays alive.
        try:
            reply = subprocess.run(
                [client, "session", *binding, *args],
                env=env,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                timeout=55,
                cwd=work,
            )
        except subprocess.TimeoutExpired:
            raise RuntimeError(f"Session {args[0]} timed out") from None
        # Never print session arguments, discovery responses or profile contents.
        if reply.returncode:
            raise RuntimeError(f"Session {args[0]} failed with exit code {reply.returncode}")
        try:
            data = json.loads(reply.stdout)
        except (UnicodeError, json.JSONDecodeError):
            raise RuntimeError(f"Session {args[0]} returned invalid JSON") from None
        if not isinstance(data, dict) or data.get("ok") is not True:
            raise RuntimeError(f"Session {args[0]} failed")
        return data

    def cycle(previous=None):
        scope = ["--workspace", str(work), "--project", str(project)]
        selection = ["--session", previous["session"]] if previous else ["--title", "Package check"]
        ready = invoke(scope, "start", "--host-bin", str(host), *selection)
        scope.extend(["--host", ready["host"], "--session", ready["session"]])
        try:
            if ready["mode"] != "standalone" or not ready["clips"] or ready["version"] != version:
                raise RuntimeError("Unexpected host mode or version")
            if previous and (ready["host"] == previous["host"] or ready["session"] != previous["session"]):
                raise RuntimeError("Restart did not restore the conversation on a fresh host")
            invoke(scope, "status")
        finally:
            if invoke(scope, "shutdown").get("shutdown") is not True:
                raise RuntimeError("Host did not acknowledge shutdown")
            wait_for_host_exit(work / "profile" / "agent.json")
        return ready

    first = cycle()
    cycle(first)


def package(binary, host, platform, output, *, bundle_dir=None):
    version = json.loads((FRONTEND / "package.json").read_text(encoding="utf-8"))["version"]
    name = "ocp.exe" if platform == "Windows-x86_64" else "ocp"
    destination = output / f"OpenCompose-CLI-{version}-{platform}.zip"
    output.mkdir(parents=True, exist_ok=True)
    # Windows profiles must live under the local application data directory.
    with tempfile.TemporaryDirectory(dir=os.environ.get("LOCALAPPDATA") if os.name == "nt" else None) as tmp:
        work = Path(tmp).resolve()
        print("Packaging the terminal client")
        archive = work / destination.name
        with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED) as bundle:
            bundle.write(binary, name)
            bundle.write(ROOT / "LICENSE", "LICENSE")
            bundle.write(FRONTEND / "src-tauri/resources/THIRD_PARTY_LICENSES.txt", "THIRD_PARTY_LICENSES.txt")
        with zipfile.ZipFile(archive) as bundle:
            client = Path(bundle.extract(name, work))
            if os.name != "nt":
                mode = bundle.getinfo(name).external_attr >> 16
                if not mode & 0o100:
                    raise RuntimeError("Archived client is not executable")
                client.chmod(0o700)
        print("Checking the extracted client version")
        actual = subprocess.check_output([client, "--version"], timeout=15, text=True).strip()
        if actual != f"ocp {version}":
            raise RuntimeError("Client version differs from the desktop manifest")
        native_host = extract_host(bundle_dir, platform, work) if bundle_dir else host
        check_session(client, native_host.resolve(strict=True), work, version)
        print("Session stopped, copying the verified archive")
        shutil.copyfile(archive, destination)
    return destination


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    desktop = parser.add_mutually_exclusive_group(required=True)
    desktop.add_argument("--host", type=Path)
    desktop.add_argument("--bundle-dir", type=Path)
    parser.add_argument("--platform", choices=PLATFORMS, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    print(package(args.binary, args.host, args.platform, args.output, bundle_dir=args.bundle_dir))
