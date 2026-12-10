# Testing BeamForge

Use `nix-shell` from the project root. The shell uses the local nixpkgs channel;
package availability and Rust version depend on that channel. Do not install
random Cargo binaries globally to work around a failed shell evaluation.

- `just test`: locked debug test suite.
- `just lint`: Clippy, including test targets (existing warnings are reported).
- `just audit`: RustSec advisories and cargo-deny advisories, bans and sources.
- `just release-check`: locked checks, tests, strict Clippy, audit and release build.
- `just format-check`: read-only formatting check; legacy formatting debt may fail.

These recipes stop on the first failed command. Audit databases may need network
access. A failed or skipped command is not a passing check. Run commands individually
for a complete failure report. The release recipe is a preliminary gate, not a
certification of safety; license policy, fuzzing, coverage, Miri, Loom and real
functional regression tests are future work.

The integration tests currently test the infrastructure itself, not the BeamForge
backend. They use unique TempDir roots, a fixed shell child and a loopback TCP
fixture with an OS-selected port. They do not invoke BeamMP, change the process
working directory globally, or read local application configuration. Do not run
destructive backend operations on real data. Future tests must inject explicit
sandbox paths and owned process handles; never exercise global pkill against the
host. Keep unresolved vulnerability details and private reports outside Git.
