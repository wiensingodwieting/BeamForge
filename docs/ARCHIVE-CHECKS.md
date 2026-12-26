# ZIP inspection and verification

BeamForge links archives rather than extracting their contents. A structural
check is not a claim that a mod is trustworthy or compatible with BeamMP. Mod
scripts and the downstream server/client's archive handling remain outside
BeamForge's trust boundary. Use private Storage and Target directories and do
not modify archives concurrently with scanning, deployment or verification.

## Admission policy (Linux 0.4.0)

- Regular file, at most 16 GiB; ordinary ZIP and standard ZIP64 with single-disk,
  absolute archive-relative offsets. Maximum 100,000 physical central records.
- At most 32 MiB central directory, 4096 raw/decoded name bytes per entry,
  32 MiB summed names, 2 MiB summed central extra fields, 4 MiB summed central
  per-entry comments. ZIP64 end record must use the standard 44-byte payload.
- The central directory must end at the selected footer. Duplicate raw names,
  ambiguous EOCD signatures in the metadata search region, inconsistent counts,
  encrypted entries, ZIP symlink entries and overlapping local entry ranges
  are rejected. Admission cross-checks each listed local header against its central
  record and requires a supported reader (stored or deflate). Trailing garbage, shifted-offset/self-extracting variants,
  central digital signatures and ZIP64 extensible sectors are unsupported.
- Admission reads only the footer and bounded directory, then gives the exact
  checked metadata snapshot to the pinned zip 9.5.1 constructor. The ZIP library
  parses entry semantics, offsets and compression. During construction the
  reader masks all earlier bytes to prevent fallback to embedded end records.
  After construction the snapshot is discarded and the same open file is read.
  Do not upgrade the pinned ZIP version without rechecking this contract.
- Limits constrain parser input, not a guaranteed whole-process RSS ceiling.
  Scanner, preview worker and synchronous GUI actions may overlap in memory.
  Local headers and payloads are not immutable; file stamp checks only detect
  ordinary edits. This is not a sandbox against a racing local writer.
- Catalog text is separately budgeted (24 MiB string capacities at indexing;
  titles and authors at most 256 Unicode scalars). Existing resource index and
  preview limits still apply. This is not a bound on every allocation in Slint.

Refresh can reuse previously inspected catalog records within the same running
process when the storage path and full file identity/change stamp still match.
Reuse is limited to supported local filesystems: Linux ext-family volumes
with subsecond change timestamps, XFS, Btrfs, tmpfs and F2FS; Windows fixed
local NTFS/ReFS volumes. Unknown, remote, or coarse timestamp filesystems
fall back to a full scan. The stamp detects ordinary edits, not malicious
concurrent writers. Changed or new ZIPs undergo structural inspection, and
removed or rejected archives disappear. Resource budgets still apply and overlap/duplicate summaries
are recomputed. A fresh process always scans ZIP structures; no persisted
index can supply authoritative validation or resource paths. Apply and Start
reopen and validate selected archives independently.

## Separate read-only diagnostic commands

From a repository with the binary freshly built, e.g. inside `nix-shell`:

```sh
./target/debug/beamforge --check-archive /absolute/path/to/mod.zip
timeout --kill-after=3s 180s ./target/debug/beamforge --verify-archive /absolute/path/to/mod.zip
```

`--check-archive` performs the same structural checks as catalog admission.
`--verify-archive` additionally streams every listed resource to EOF, checking its CRC and
actual decoded length. It permits up to 8 GiB per decoded entry and 32 GiB
summed decoded bytes; it never extracts or writes payloads. Unsupported
compression fails verification. CRC detects corruption, not authenticity or
malicious mod scripts. It does not search gaps for unlisted local headers or
certify the BeamMP/client parser. The optional full verification is not run
automatically for the whole collection. Use a timeout/process resource limit
for hostile samples. On Linux the diagnostic prints peak RSS (`VmHWM`) in KiB.

## Tests and remaining work

`cargo test --locked --test archive_cli -- --nocapture` runs the actual
headless diagnostic binary against temporary fixtures, including a valid
20,000-entry ZIP, a real 100,001-entry ZIP64, and CRC-corrupted stored content.
The Linux subprocesses are capped at 1 GiB virtual memory and 60 seconds
(with kill after 3 seconds), and must report peak RSS below 512 MiB on these
specific fixtures. This is a test budget, not a production resource guarantee.
The sparse ZIP64 offset test covers the >4 GiB directory position without
allocating a multi-GiB payload on disk. Use a sparse-capable test filesystem.

Full fuzzing, actual large mod compatibility, a separate parser process with
hard production resource limits, GUI responsiveness measurements, moving
Apply/Start I/O into a serialized background operation, and lazy map image
loading remain open. Do not mark BF-07/BF-08/BF-12 resolved solely from a green
test report. See the independent audit and release gate.
