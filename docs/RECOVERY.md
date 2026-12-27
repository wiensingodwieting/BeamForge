# Application settings and deployment recovery

## Settings

On Linux, `config.json` remains in the existing application working directory.
On Windows, settings and profiles live under `%LOCALAPPDATA%\BeamForge`. A missing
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
the same directory between checks. Linux syncs the parent directory after publishing settings. An error after
publication means the result may already be visible; restart and inspect it.
Actual power-loss durability is not yet verified. Linux uses O_NOFOLLOW/O_NONBLOCK for leaf reads.
Windows checks trusted directories and file ACLs. Existing experimental Windows
data is not silently imported. Close BeamForge, back up the old config.json and
profiles, and copy only verified regular files to the new data directory when
the destination does not already exist. Select the new absolute paths in the GUI
if a previous config used relative paths. Never overwrite existing settings or
profile names. Linux path migration is not part of this change.

## Pending deployment (Linux)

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
   isolated copy first. Do not move/delete the storage archives.

## Explicit migration of legacy Linux links

BeamForge 0.3.x created absolute, same-name Storage ZIP symlinks in Client,
without a managed manifest. With no manifest or pending transaction, Apply can
offer a separate **Register links** confirmation for this exact layout. Confirm
only if you recognize the old deployment. This registers all existing matching
links; it does not change links, archives, a profile, or the selected draft.
A second Apply is needed to deploy the draft normally.

Migration requires private, canonical Storage and Client directories, verified
same-name regular sources, and direct raw link targets. Relative, dangling,
foreign ZIP links, regular ZIP files, mixed layouts, or non-ZIP links into
Storage are not adopted. An existing manifest or pending transaction is never
replaced to force migration. Review blocked layouts and back up the Client
entries (symlinks as symlinks) outside Client instead of removing originals.

The confirmed paths and file identities are rechecked under the transaction
lock. Only an initially absent manifest is published with no overwrite. An
interrupted migration leaves a recovery marker; the before manifest was absent
and no Client link was added or removed. The normal Start preflight still
checks all listed ZIPs and refuses foreign archives. A successful migration is
not a payload validation or cryptographic proof of past ownership.

This procedure is intentionally conservative. It is not automatic recovery,
not full multi-file atomicity, and not protection against hostile concurrent
modification by another process of the same user. Complete TOCTOU protection,
strong source identity (including after deployment) and complete native Windows verification remain open.

PATCH-0011 adds a metadata-based stale archive check before Apply/Start,
not a cryptographic content guarantee. Refresh after replacing an archive.
Apply/Start and server-config save also refuse a changed config.json.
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

File opens on Linux compare metadata before and after opening. External
writers can still race the final check; metadata stamps do not guarantee
immutable content. Windows uses a separate managed-copy backend described below.

## PATCH-0012: profile and archive safety

- Archive deletion is disabled in both the GUI and backend. A manifest for the
  current Target cannot prove that older Targets do not reference a ZIP. Do
  not move archives to a trash folder as a substitute for deactivating them:
  that would also break links. Use a separate reviewed maintenance procedure.
- No profile is selected automatically on startup. Select or create one to
  edit/apply it. Save changes only to the selected profile; Apply never saves a
  profile implicitly. Start checks the last applied manifest, not the draft;
  it refuses missing/changed archives, invalid links, legacy storage links and
  pending deployment markers. Existing foreign target files are still not
  managed by BeamForge. Start requires the configured target to resolve to
  the configured ResourceFolder's `Client` directory and refuses unmanaged ZIPs. Wrappers that change the server
  working directory are outside the supported configuration.
- Missing/rejected archives can be removed explicitly from the draft with
  Remove missing. Save and Apply separately. No files are deleted by this action.
- Profile writes compare exact loaded bytes and refuse missing/changed files.
  Before replacing a profile, BeamForge writes and syncs a private backup under
  `profiles/.beamforge-profile-backup-*/<profile>.json`. Archiving the selected
  profile requires confirmation, keeps a copy and moves the original to
  `archived-original` in the same backup directory. Archiving does not change
  the deployed links. Backups are not automatically pruned.
- To restore a profile: close BeamForge, back up the entire profiles directory,
  inspect the chosen backup JSON, then copy it to a **new, unused** profile
  filename in `profiles/` (do not overwrite a current profile). Restart and
  select it. Do not copy `archived-original` if it is a link or nonregular file.
- If a `profiles/.<name>.json.pending` directory exists, do not delete it blindly.
  Close BeamForge and other writers, back up the directory and inspect the
  current JSON, staged `new` file (if present), and backups. After confirming
  a valid profile is restored, move the pending directory to a separate backup
  location before restarting. An I/O error after publication or cleanup is
  an uncertain outcome, not proof that nothing changed.
- Linux now syncs profile/config parent directories and the target after
  transaction marker cleanup. This improves crash durability but does not
  establish power-loss guarantees without VM/filesystem testing.

These measures assume trusted private directories and cooperative writers.
They do not pin all ancestor directories or prevent arbitrary same-user races,
changes to a hard-linked ZIP, or a server launched externally after preflight.
Full BF-05/BF-06 testing and additional containment remain open. ZIP resource
limits, GUI blocking I/O and graceful server shutdown are separate work.

## Pending deployment (Windows candidate)

Windows stores source and deployed-copy identities in its own
`.beamforge-managed.json` manifest. It makes new files under
`.beamforge-transaction/new`, moves previous owned copies into `backup`,
and publishes a new manifest without overwriting foreign files. The pending
directory blocks Apply and Start. A failed rollback, interrupted copy or
cleanup failure may leave a partial journal or a bare marker.

Stop every BeamMP instance using the target and close BeamForge. Keep the
entire pending directory, current manifest, target files and source library
intact. Make a separate backup without following reparse points or modifying
the source archives. Compare before.json, before.present, after.json and commit.json (if present),
staged files, backups, and current manifest. If any record is missing,
inconsistent or ambiguous, do not delete the marker to bypass the guard. Use a
fresh, empty, private Client directory for a new deployment or obtain assistance
reconciling the old one. Do not copy a manifest into a new directory: identities
are bound to the original roots. Never overwrite or delete an unrelated ZIP.

Windows transaction cleanup and rollback are tested separately from Linux
directory fsync. Power loss, forced process termination and hostile concurrent
same-user writes are not guaranteed to be recoverable automatically.
