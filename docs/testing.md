# Testing and verification

Run the tests that cover your change during development. Run the workspace
and frontend suites once before handing off a batch of changes.

## Rust

Most crates collect integration cases in a single executable named `all`.
Pass a test name or module prefix to the executable to run the relevant cases.

```sh
cargo check -p oc-engine --all-targets
cargo test -p oc-engine --test all -- sf2::
cargo test --workspace
```

Use `--lib` for a library test. A test that requires its own process, such as
one that replaces the global allocator, has a separate target.

Run multiple filters against the same target in one invocation. For example,
`cargo test -p oc-engine --test all -- sf2:: mixdown::` runs both groups.
Keep different profiles and feature sets separate. Check that each requested
group actually ran.

The normal debug jobs cover the SIMD kernels, engine output and CLI output
bytes. The DSP job also prints the chosen backend. GUI command tests use an
in-memory credential store. They do not verify a native keychain. The release
job runs the isolated first-block cases with the exact GUI test executable
reported by Cargo for that run.

## Frontend

From `crates/oc-gui/frontend`, install dependencies with `npm ci`, then run
TypeScript and the relevant Vitest file. Omit the filename for the full suite.

```sh
npx tsc -b --noEmit
npx vitest run src/__tests__/i18n.test.ts
```

Use `npm run layout-check` for browser-based geometry checks. Install Playwright
Chromium and WebKit and have Chrome available for the routing check. Passing
checks write no layout artifacts by default. Set `OCP_LAYOUT_ARTIFACT_DIR` to a
directory to keep their screenshots and the routing fixture HTML.

Cases with screenshot diagnostics save the failed page in
`private/layout-check/failures` before closing it. Set
`OCP_LAYOUT_FAILURE_ARTIFACT_DIR` to choose another directory. CI uploads
those screenshots when the layout step fails.

## Documentation and repository checks

```sh
scripts/check-docs.sh
scripts/check-conflict-markers.sh
```

The documentation checker validates chapter membership, local links, agent
tool names, and parseable OCP examples. Use `--no-snippets` to check the
documentation structure without compiling the DSL example checker.

## Performance

The throughput and CPU-budget harnesses use the opt-in `perf-tests` feature
and the optimized `perf` profile.

```sh
cargo test --locked -p oc-dsl -p oc-dsp -p oc-engine -p oc-synth-core --features perf-tests --profile perf
```

Record the build profile, thread count, platform, and load when you report a
timing. See [Performance targets](performance-targets.md) for the measurement
protocol.
