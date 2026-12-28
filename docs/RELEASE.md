# Linux release verification

This workflow builds a candidate only; it never creates a public GitHub release.
A version tag must match Cargo.toml and Cargo.lock. A manually dispatched branch
build is a candidate, not a release. Do not push tags until the remaining gates
are approved. The 0.4.0 binary targets Linux x86_64 on Ubuntu 24.04; native NixOS
builds are separate. No claim of Windows or AUR support is made.

## Candidate checks

- Review the exact clean commit and the locked graph. Run formatting, tests,
  strict Clippy and `cargo build --locked --release` on that commit.
- Refresh `cargo audit` and run `cargo deny --locked check advisories bans sources`.
  Do not suppress new advisories; explicitly document any accepted maintenance
  warning by advisory ID and affected dependency. A failed deny is not a pass.
- Run the independent security audit and close release blockers. Check secret
  handling, including AuthKey in configs, diagnostics and backup files.
- Use `scripts/package-linux.sh 0.4.0 target/release/beamforge NEW_OUTPUT_DIR`,
  followed by `scripts/smoke-linux-package.sh 0.4.0 NEW_OUTPUT_DIR`.
  The smoke test extracts the actual archive in a fresh directory with spaces,
  checks version, valid/invalid ZIP diagnostics, checksum, absence of configs,
  desktop entry and missing-binary failure without Cargo. This is not a GUI test.
- On native NixOS and ordinary Linux, test GUI, real BeamMP Start/Stop, old
  profile migration, fault recovery on copies, and representative mods. Run
  fuzzing, resource measurements and targeted mutation checks; record scope and
  limitations. Apply/Start still may block the GUI until explicitly tested/fixed.
- Check the final CI archive outside the build directory, on a clean supported
  machine without Rust/Cargo; verify required runtime libraries and desktop
  activation. No automatic publication follows from green CI.

## Upgrade from 0.3.x

Stop BeamMP normally and close BeamForge. Back up the entire old installation,
server configuration and all profile/deployment data separately. Do not use
hard links or symlinks as backups. Extract the new package into a new writable
user-owned directory. Copy the old config and profile files into the new
installation only after inspecting them; preserve backups. Verify Storage,
Target and server paths before applying anything. On Linux, the first Apply can offer **Register links** for the exact old
0.3.x layout: absolute, same-name Storage ZIP links in Client, with no
manifest or pending transaction. Confirm only after recognizing the deployment;
registration does not change the current link targets, source ZIPs, profile or
selected draft. Review the result, then use a second Apply to deploy the draft.
Unrecognized or mixed layouts are deliberately blocked and require review
according to [RECOVERY.md](RECOVERY.md). Never delete unfamiliar entries or
bypass the safety check.
Test on copies before changing a real server. Keep the old installation and
backup until verified. Do not copy a stale deployment journal into a new
configuration without reviewing recovery instructions.

## Publication (explicit maintainer action)

After all gates pass, verify the intended commit, version tag and CI run SHA.
Download the artifact from that exact tag run and verify its SHA-256 locally.
Create a GitHub draft release manually for that tag, attach the archive and
checksum, check the notes and files, then publish deliberately. Never publish
from a branch run. SHA-256 is an integrity check, not an independent signature.
No automated workflow or local helper has release-write permissions. Keep
release assets immutable where possible. AUR needs its own final package
verification and fixed checksum; see the source repository's aur/README.md.
