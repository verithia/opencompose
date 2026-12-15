# Repository scripts

The CI entry points are wired in `.github/workflows/ci.yml`. These manual
harnesses are kept for targeted investigations; run them from the repository
root.

## `install-ubuntu-deps.sh`

CI uses the Ubuntu image's distribution sources for both package refresh and
installation. The source selection applies only to those two commands. The
runner's repository files and signature checks stay intact. Rust jobs and
the documentation site use `desktop`. Packaging adds its tools with `bundle`.
The extension and layout jobs use `lsp` and `fonts` respectively. Playwright
manages its own browser dependencies.

## `check-test-binaries.py`

Verify the integration-test binary budget: every crate keeps one aggregate
`all` binary unless it has an explicit entry in the script's allowlist.

```sh
python3 scripts/check-test-binaries.py
```

## `test-cases.sh`

Run named cases from one already-built test binary without linking a binary per
case:

```sh
printf 'mixdown::a_track\ndynamics::the_ratio\n' | scripts/test-cases.sh oc-engine
```

The second argument selects a non-default test target. The script reads names
from stdin and forwards them to `cargo test -p <crate> --test <binary> -- ...`.

## `check-random-patches.py`

Render seeded `ocp randomize` variations and check they stay inside the factory
bounds. The harness loads `check-factory-presets.py` for the probe, bounds and
meter:

```sh
python3 scripts/check-random-patches.py --ocp target/debug/ocp --count 100
```

Use `--determinism` to prove that the same seed produces byte-identical output,
and `--keep` to retain the generated `.ocp` and WAV files.

## `doc-coverage.sh`

Measure documented public items and enforce the current floor (also called by
the documentation gate in a separate CI job):

```sh
scripts/doc-coverage.sh --min 58
```

## `publish-plugin-index.sh` and `check-plugin-index-live.sh`

Sign the plugin catalog into `plugin-index/`, then, after the push deploys,
check that both index origins serve the committed bytes:

```sh
scripts/publish-plugin-index.sh --key ~/.config/opencompose/plugin-index-release/plugin-index.key
scripts/check-plugin-index-live.sh --wait 900
```

See [docs/plugin-index.md](../docs/plugin-index.md) section 7.
