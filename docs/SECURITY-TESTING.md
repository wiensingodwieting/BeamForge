# Security testing — 0.4.0 candidate

Only test synthetic fixtures in a disposable environment. Do not start a real
BeamMP server, import real settings or feed private mods/configs to the fuzzer.
On a host with important data, use a disposable VM or OS sandbox with no mounts
of real user data; the script's temp directories and limits are not an OS sandbox.

## Stage 1 — deterministic smoke (no extra dependencies)

From the repository root, inside the existing Nix shell:

```sh
bash scripts/security-testing.sh smoke
```

The opt-in `security-harness` library compiles the same parser source files used
by the desktop binary. It does not modify the desktop entry point or dependency
versions. The test input is written under a private temporary directory; fixed
filenames never come from the input. For metadata and previews a valid synthetic
ZIP is constructed around the input so that mutations reach the inner parser.
Checks assert input bytes remain intact, profile path components are safe,
metadata output is bounded, and generated previews have valid dimensions.
TOML tests check a synthetic secret canary, not an actual AuthKey.

The smoke has positive/negative controls and 128 deterministic input mutations
per mode (9 modes; 1152 cases), with accepted/rejected counts for each mode.
Rejected malformed inputs are not failures. Panics, invariant failures, timeouts,
and abnormal exits are failures. The corpus generator is an explicit ignored
helper, not an additional security assertion. It writes nine synthetic seeds.
The smoke runs under a 1 GiB address-space limit and a 180 s wall-clock limit;
these are **test-only** limits, not production protections. The root lockfile is
not updated. Formatting can change source files; inspect the diff before commit.
This is not coverage-guided fuzzing and does not establish a coverage percentage.

## Stage 2 — opt-in tool campaigns (after committing the reviewed smoke)

Run each mode separately in the build environment, preferably in a disposable VM.
No global install, automatic downloads or updates are performed by the runner.
It requires the chosen tool to be installed already. `cargo-fuzz` additionally
needs nightly Rust, a compatible C++ toolchain and a cached fuzz dependency graph;
`cargo-llvm-cov` needs the LLVM tools matching the compiler. NixOS may need a
separate native/toolchain environment. If a tool is missing, stop and report it.
Do not mark that stage as passed. The command copies only `git archive HEAD` into a
new private directory (no local working tree, stash or Git remotes). Cargo caches
are inherited for compilation; no assumption of full process isolation is made.

```sh
bash scripts/security-testing.sh mutants-list
bash scripts/security-testing.sh mutants
bash scripts/security-testing.sh coverage
bash scripts/security-testing.sh fuzz
```

* `mutants-list`: preview the targeted candidate mutations. Review before running.
* `mutants`: mutate validation and profile snapshot functions, in a disposable
  copy only. One worker, 60 s per test invocation, 30 min overall budget. Inspect
  `mutants.out/outcomes.json`, `missed.txt`, `timeout.txt`, and `unviable.txt` under
  the reported scratch root. A mutation that does not compile is not a detected
  security bug; a surviving mutation or timeout needs triage. No global score gate.
* `coverage`: run the default binary test suite with LLVM instrumentation; inspect
  the JSON by file and by uncovered security branch. The opt-in harness is not
  included in this coverage run to avoid double-counting shared modules.
* `fuzz`: instrument the real parsers with libFuzzer/ASan via cargo-fuzz; one
  target dispatches by a mode byte and uses a 64 KiB input limit. The initial
  campaign is 120 s, 5 s per case, 1024 MiB RSS target, deterministic seed 1601.
  RSS enforcement is libFuzzer's check, not a kernel guarantee. Build plus run
  has a 30 min outer timeout. The separate fuzz lockfile starts from the release
  lock and is verified to use the same versions for overlapping package names.
  Its additional dev-only dependencies and lockfile remain in the scratch tree.
  Corpus, crash artifacts and the exact fuzz lockfile should be retained privately.

All modes report their exit status and a private scratch path. Optional stages
may require substantial recompilation. A timeout, incomplete run or absent report
is not evidence that the code is secure. Do not send private inputs or actual
credentials in reports.

## Remaining release gates

* Fault injection: write errors, ENOSPC, abrupt process exit and recovery in a VM;
  tests simulating a Rust panic do not prove power-loss durability.
* AuthKey exposure: permissions of existing server configs, backups, application
  logs and release artifacts. A synthetic parser canary is only one narrow check.
* Real GUI responsiveness, mod compatibility and true BeamMP lifecycle, with
  independent data copies. The harness does not test GUI or execution of mods.
* Fresh dependency audit and final independent source review, including ZIP
  compatibility, concurrent file changes, and external process boundaries.

References: [Rust Fuzz Book](https://rust-fuzz.github.io/book/cargo-fuzz/guide.html),
[cargo-mutants cautions](https://mutants.rs/cautions.html),
[cargo-llvm-cov](https://github.com/taiki-e/cargo-llvm-cov).
