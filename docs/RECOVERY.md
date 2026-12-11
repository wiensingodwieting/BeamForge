# Application settings and deployment recovery (Linux)

## Settings

`config.json` remains in the existing application working directory. A missing
file is a first run; malformed JSON, a non-object, an oversized file (>1 MiB),
a symbolic link or an unreadable file is an error. BeamForge preserves the file,
shows an error, and refuses to persist changes in that session. Back up and
repair the configuration outside BeamForge, then restart it. Do not replace a
corrupt file with an empty settings file unless you intend to configure all paths
again. Unknown JSON fields survive a successful save. The GUI changes its
in-memory settings only after the file was saved successfully.

Settings are staged beside the original, synced and atomically published; if the
original changed since load the write is refused. This is optimistic concurrency
checking, not an inter-process lock or protection from an attacker who can mutate
the same directory between checks. Directory-entry power-loss durability of
settings is not guaranteed. Linux uses O_NOFOLLOW/O_NONBLOCK for leaf reads.
Windows ACL and path-race behavior still require native tests. XDG/AppData data
migration is not part of this change.

## Pending deployment

The target mod directory may contain `.beamforge-transaction` following an
interrupted Apply, a failed rollback or a cleanup error. BeamForge intentionally
refuses any further Apply, Start or archive deletion for that target while the
marker directory exists. Never delete the marker to bypass the check.

For new transactions the marker contains:

- `before.json`: the previous logical managed-link manifest.
- `before.present`: `present` or `absent` at the start of the transaction.
- `after.json`: the intended new manifest, retained until successful cleanup.
- `manifest.new`: the staged replacement, consumed by the commit rename.
- `keep`: the recovery marker while mutations may have taken place.

Older transactions may have fewer files or incomplete snapshots. Absence of
`keep` or `manifest.new` does not prove that the transaction is safe to unlock.
The journal is synced before target entries are modified. The target directory
is synced before and after committing the manifest; rollback also syncs the
restored target before releasing the marker. A post-commit sync failure retains
the journal and reports an uncertain outcome instead of attempting a rollback.
Filesystems which refuse directory fsync may now refuse Apply; do not bypass this
safety behavior. Actual power-loss testing remains required.

### Recovery procedure (manual, no automatic destructive action)

1. Stop BeamForge and every BeamMP instance using the target. Do not use a global
   process kill. Verify no other writer is using this directory.
2. Back up the target directory, the managed manifest and transaction directory,
   preserving symlinks **as symlinks** (do not follow them into storage). Back up
   `config.json` and profiles separately. Do not overwrite previous backups.
3. Inspect both journal snapshots and the current manifest, and compare every
   recorded path with the actual link target. Check storage and target roots,
   missing source archives, unmanaged ZIPs and links separately. Do not trust
   a journal copied from an unrelated target. If the journal is incomplete,
   ambiguous, or contains unexpected entries, leave it in place and request
   assistance. The manifest is not cryptographic proof of ownership.
4. Restore a verified known-good target from backup in a separate directory or
   reconcile the exact managed links with expert assistance, preserving every
   unrelated file. Only after verification and while all writers remain stopped
   may the reviewed marker be archived away. Do not blindly run rm -rf, follow
   symlinks or run a bulk deletion/migration command.
5. Verify the recovered target, then select it in BeamForge and retry with an
   isolated copy first. For legacy 0.3.x unmanaged links, do not claim ownership
   automatically. Back up and use a clean dedicated target or manually migrate
   only links of known origin. Do not move/delete the storage archives.

This procedure is intentionally conservative. It is not automatic recovery,
not full multi-file atomicity, and not protection against hostile concurrent
modification by another process of the same user. Complete TOCTOU protection,
strong source identity (including after deployment), legacy migration tooling, and Windows deployment remain open.

PATCH-0011 adds a metadata-based stale archive check before Apply/Start/Delete,
not a cryptographic content guarantee. Refresh after replacing an archive.
Apply/Start/Delete and server-config save also refuse a changed config.json.
Profiles exceeding 2 MiB or 4096 entries, or containing invalid archive names,
are refused; malformed existing profiles are preserved on save.

PATCH-0011.1: Linux permits one BeamForge process per effective UID in the same
network namespace, using a kernel-owned abstract Unix socket. A second start
exits before creating the UI or modifying configuration. Closing the process
releases the socket without a stale lockfile. This deliberately also blocks
independent BeamForge configurations for the same UID. Other UIDs, separate
network namespaces, older builds and external BeamMP launches are not covered;
continue to use trusted private directories and stop other writers. A local
process may occupy the socket name and deny startup. Do not bypass the guard.
The guard is not inherited as a server lifetime lock; a surviving server after
a crash still requires the existing external-process preflight.

File opens on Linux compare metadata before and after opening, and deletion
rechecks the scanned archive stamp inside the deployment transaction lock
just before unlink. External writers can still race the final check; neither
this nor metadata stamps guarantee immutable content. Windows is not changed
into a supported deployment backend.
