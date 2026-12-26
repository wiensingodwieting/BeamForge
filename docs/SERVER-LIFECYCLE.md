# Managed server lifecycle

- Start launches the selected trusted executable (or shell wrapper) in its own
  session, with a new process group. A trusted wrapper must forward `"$@"` unchanged with `exec` to run the
  actual server and must preserve its working directory and standard I/O.
  Scripts that daemonize, create new sessions/groups, or pass pipes to external
  services are not supported.
- Stop sets a priority flag for the command writer. It requests the documented
  BeamMP console `exit` command instead of killing the process. New commands
  are refused, queued commands are discarded when the writer observes the flag;
  an already in-flight command/write cannot be cancelled. Successful queueing
  does not prove delivery or saving server state. Check the console and exit
  status. A blocked pipe may prevent even the exit command from being written.
- The button is disabled for ten seconds during graceful shutdown. After that,
  a separately labelled **Force stop** action is enabled. No timeout by itself
  sends SIGKILL. Force stop may lose unsaved server/plugin state. It signals
  only the original owned process group (not by executable name). It never
  signals a Linux group after reaping its leader. Windows uses an unnamed Job
  Object assigned before the managed process resumes, and Force stop signals
  only that job. It does not stop unrelated BeamMP processes.
- Linux observes child exit with waitid/WNOWAIT before reaping it, retains
  ownership if live session members are visible in /proc, and checks that
  /proc/self is in the expected PID namespace. If inspection fails it retains
  ownership. The supervisor is assumed to be the sole reaper of this child.
  This is not a kernel-enforced containment mechanism: /proc enumeration is
  not atomic, children can change session/group, and hidden processes may not
  be visible. Use trusted, non-daemonizing executables. An isolated cgroup or
  service would be needed for stronger process-tree guarantees.
- Restart and file mutations guarded by the supervisor remain blocked while
  a child or inherited pipe worker is active. If **Force sent** or **Pipes
  active** persists, inspect the server processes manually; do not use a
  global process-name kill or bypass the guard. An uninterruptible process,
  escaped child or a pipe passed outside the session may require manual
  intervention. On unexpected UI-loop exit the final wait is bounded (about
  twelve seconds plus inspection time) and no implicit force kill occurs.
  The server may survive BeamForge's exit or crash.
- External-server detection remains a conservative /proc/comm heuristic. It
  now recognizes the truncated prefix `BeamMP-Server` used by suffixed builds.
  Unrelated processes with that prefix may block operations, and renamed
  external servers or concurrent starts can be missed. There is no lifetime
  Target lock shared with independently launched BeamMP instances. Stop
  external servers yourself before using the same Target; use private folders.

On Windows, BeamForge requires the native .exe and checks for BeamMP process
names and the configured executable basename using a process snapshot before
mutations or launch. It refuses to proceed on detection errors; this still
cannot rule out a concurrently launched external or renamed server. Managed
process creation uses a suspended child and a private Job Object, with no
automatic kill-on-close. An explicit Force stop acts on owned processes only.
Keep the executable and its directory trusted, including any DLLs/plugins.
Shared or reparse directories and unsafe ACLs are refused.

## Session settings

Save ServerConfig.toml first. Start reads General.ResourceFolder relative to
the working directory unless absolute. It checks ownership and write permissions
on the working directory, resource root, Client, config and existing mods.json.
Use private user-owned directories without group or other write access.
The resolved executable or shell script must be a regular file owned by you
or root, not group/other-writable or set-ID. Its physical parent directories
must also be trusted; root-owned sticky directories (such as /tmp) are allowed
when the child path is privately owned. These checks are not a sandbox against
a deliberately hostile wrapper or another process running as your own user.
BeamMP receives a disposable private copy via --config inside a private temporary
directory (0600 on Linux; restricted ACL on Windows). Runtime changes to this copy expire with the session. After a crash,
protect leftover temporary directories like the original config. The launcher
removes inherited BEAMMP_* overrides. Configure managed servers through TOML.
Scripts that discard arguments, set overrides or select a different config can
invalidate these guarantees and must be updated before use.

Stop detaches from a Lua console entered via the command writer, sends exit,
and retries once after two seconds in the absence of a shutdown message.
It closes stdin to release the server's console reader. Only process exit and
worker completion release the busy state. Output containing the configured
AuthKey is suppressed before queuing. AuthKey must be a single line;
oversized console lines are suppressed when a nonempty AuthKey is configured.
Keep secrets out of console commands and protect BeamMP's own logs separately.

## Validation before release

Run the automated fixtures and then test a real BeamMP version in a dedicated
working directory with its own test configuration (do not copy production
credentials into logs). Verify that the `exit` command reaches the server,
its shutdown handlers complete, its state is saved, and no unrelated process
is stopped. Verify Start/Apply remain blocked until shutdown finishes. Test
an ignored exit command and explicitly request Force stop only on the test
server. Verify the GUI transitions, normal window close, and restart. A real server run is required before treating the candidate as release-ready; a native CI build alone is insufficient.

References: [BeamMP server manual](https://docs.beammp.dev/en/server-owners/manual.html),
[waitid(2)](https://man7.org/linux/man-pages/man2/waitid.2.html),
[setsid(2)](https://man7.org/linux/man-pages/man2/setsid.2.html).
