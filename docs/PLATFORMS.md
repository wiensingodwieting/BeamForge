# Platform support

BeamForge shares the Rust and Slint application across Linux and Windows.
Linux retains managed symlink deployment. The Windows candidate implements
managed copies and native server process supervision, but requires native
verification and a real BeamMP test before being considered release-ready.

| Operation | Linux | Windows candidate |
| --- | --- | --- |
| ZIP catalog, duplicates, overlaps and profiles | Supported | Supported |
| Deployment | Managed symlinks | Managed copies on fixed local drives |
| Server process | Private process group/session | Native .exe in an owned Job Object |
| Data directory | Existing application working directory | `%LOCALAPPDATA%\BeamForge` |
| Persistent display-only preview cache | Optional | Optional |

Windows uses private user-owned directories, rejects reparse paths, file/device
aliases, unsafe write permissions and hardlinks in managed files. It cannot
claim files from another deployment. Use an ordinary account, not an elevated
process. A failed security check is not a reason to disable ACL checks or run
as administrator; move the test server to a private local directory instead.

Windows Apply copies only new or changed selected archives. It requires space
for the existing deployment plus staging copies during the transaction.
Unchanged owned copies are reused when their identities still match. The
library remains untouched; archive deletion is disabled. Apply snapshots the
draft and runs on a background worker. See [recovery](RECOVERY.md) if it stops
with a pending transaction, and [lifecycle](SERVER-LIFECYCLE.md) for process
and configuration limitations.

The Windows workflow builds, tests and lints on a native Windows MSVC runner,
then builds and packages a release candidate if all checks pass. It does not
publish a release, connect to the user's server or certify a real BeamMP run.
Linux checks also run on the Windows-support branch. A cross-target Rust
check is not native testing.

## Before promoting a Windows release

- Run the native tests for ACLs, junctions, hardlinks, case collisions, copy
  and rollback, external-process detection, owned process trees and config.
- In a fresh directory, start the candidate GUI, choose fresh paths, scan
  several real ZIPs, apply a profile, restart and verify the settings and
  applied deployment. Check Unicode paths, Grid/List, keyboard and HiDPI.
- Test an actual BeamMP server and clean test config, including Stop, Force
  stop of only the test server, restart, and preservation of unrelated files.
- Test interrupted deployment on disposable data; review recovery before
  removing any pending marker.
- Confirm Linux checks and NixOS usage remain functional.

On Windows the optional preview cache is stored in the private application
data directory under `previews-v1`; on Linux it uses the user cache directory.
A cache failure does not prevent normal archive scanning or preview generation.

Automatic recovery of interrupted transactions and full protection against
hostile concurrent same-user writers remain open. Do not assume support for network/removable drives or
unsafe shared directories.
