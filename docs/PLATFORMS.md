# Platform support

The target is a single Rust + Slint codebase for Linux and Windows. The current
stable development target remains Linux; Windows is experimental and must not
be advertised as supported until native tests and manual GUI checks pass.

- `platform/mod.rs`: process and desktop integration dispatch.
- `platform/files.rs`: filename validation, regular file/directory checks,
  staging and temporary directory creation. On Unix new staging entries use
  restrictive mode bits; on Windows they inherit ACLs from the parent.
- `filesystem/deployment.rs`: public deployment boundary. Linux uses its
  existing managed-symlink transaction implementation. Other systems reject
  deployment and archive deletion without modifying the filesystem.
- `platform/windows.rs`: external server detection remains fail-closed.
  No Windows server Start, Apply or mod deletion is enabled by this stage.

The Windows workflow checks, tests, lints and builds on native Windows using
Rust 1.95.0 MSVC. It does not publish a release or launch BeamMP. Run it only
when the branch is approved for publication; it triggers on pushes to
`rewrite/v0.4.0` or `main` and PRs to `main`. A manual dispatch becomes available
when the workflow is on the default branch. No CI result is claimed until a
real runner reports it. The test fixture executable is not a shipped binary.

## Remaining work

- Windows managed-copy deployment with explicit ownership, no-clobber creation,
  file identity, case/alias collisions, free space, rollback and recovery.
- Windows external process detection, graceful stop, Job Object ownership;
  Linux process-group handling, readiness and inherited-pipe handling.
- XDG/AppData migration, safe ACL policy, handling reparse points in ancestor
  paths and descriptor/handle-based operations to prevent path substitution.
- Archive/preview resource limits, cache invalidation and memory bounds.
- Native Windows GUI and BeamMP testing, packaging and release approval.

A path/type check is not a defense against all concurrent filesystem mutations.
Use isolated test directories and never run the application with administrator
or root privileges merely to enable deployment. A Windows build passing is
not equivalent to Windows functionality being complete.
