# <img src="ui/icons/beamforge.svg" width="40" height="40" align="absmiddle" valign="middle" /> BeamForge

A fast and lightweight mod and profile manager for BeamMP dedicated servers.

<p align="center">
  <img src="screenshots/preview.png" alt="BeamForge UI with a disposable example catalog" width="100%" />
</p>

The preview is rendered by the actual BeamForge UI using an isolated demo catalog and profiles.

## Features

- **Mod Profiles**: Create, save, and switch mod presets (drift, rally, race, vanilla) in one click.
- **Car & Map Previews**: Shows preview pictures for vehicles and maps directly in the list, loaded smoothly in the background.
- **Resource Overlaps & Duplicate Candidates**: Flags overlapping resource paths and possible duplicate mods for review. A warning is not proof of incompatibility or byte-identical archives.
- **Mod Management**: Instant search, category filters (Cars, Maps, Wheels, Other), and opening mod files in your file manager.
- **Live Server Console**: Start/stop your BeamMP server and enter console commands directly from the UI.
- **Visual Config Editor**: Easily edit `ServerConfig.toml` (name, max players, port, auth key) and select maps with visual previews.

## How it works

1. **Storage**: Central folder with all your downloaded `.zip` mods.
2. **Server Target**: Folder where the BeamMP server serves mods to players.
3. Select or create a profile, then use **Apply mods** to deploy the draft. The save icon saves only the selected profile, separately from Apply. When upgrading a recognized old Linux deployment, the first Apply may offer **Register links**; review and confirm only familiar links, then Apply again to deploy the draft. See [legacy migration](docs/RECOVERY.md#explicit-migration-of-legacy-linux-links).
4. **Start applied** starts the last applied deployment from the target manifest, not the current draft. Apply an empty profile once if no mods are wanted. Set Target to `Client` under the configured `General.ResourceFolder` (default `Resources`). Move unmanaged ZIPs out of Target before starting.
5. Archive deletion in BeamForge is disabled to protect earlier deployments. Profile archiving requires confirmation and retains a backup. See [recovery instructions](docs/RECOVERY.md).

## Archive inspection

Catalog scans and Apply/Start inspect ZIP structure under explicit metadata limits; they do not fully decode or authenticate every resource. See [archive checks and compatibility limits](docs/ARCHIVE-CHECKS.md) for the separate read-only payload verification command, resource limits and known limitations.

## Server shutdown

**Stop server** requests BeamMP's console `exit` command; normal commands are
then refused. After 10 seconds, **Force stop** becomes available if the managed
process session has not stopped. Force stop can lose unsaved state. BeamForge
never automatically escalates to a process-name kill. See [server lifecycle and
limitations](docs/SERVER-LIFECYCLE.md).

## Installation & Running

### Portable Linux x86_64 (glibc)

The 0.4.0 release is not ready until the candidate passes the checklist in
[release verification](docs/RELEASE.md). Download the archive and its SHA-256
file from the same trusted release. In a new user-owned directory:

```bash
sha256sum -c beamforge-v0.4.0-linux-x86_64.tar.gz.sha256 && tar -xzf beamforge-v0.4.0-linux-x86_64.tar.gz && cd beamforge-v0.4.0-linux-x86_64 && ./run.sh
```

Stop if the checksum fails. A checksum detects corruption, not replacement of
both files by an attacker. Keep this directory writable by your own account;
never launch BeamForge as root. Native graphics and display libraries are
required. The candidate CI binary targets Ubuntu 24.04. Older glibc distributions and
NixOS portable compatibility are not assumed. The extracted archive must still
pass a native test on a clean supported Linux machine without Rust/Cargo. Windows has a separate candidate workflow below.

### Building from source

The candidate CI toolchain is Rust 1.95.0 (minimum supported Rust is not yet
verified). Install the development libraries listed in the Linux CI workflow.

```bash
git clone https://github.com/wiensingodwieting/beamforge.git
cd beamforge
cargo build --locked --release
./run.sh
```

### Windows x86_64 (candidate)

The Windows workflow builds a native MSVC executable and runs automated tests.
A successful build alone is not a release or a real BeamMP compatibility test.
Use a Windows candidate only after the checks in [platform support](docs/PLATFORMS.md).

Choose a private local server directory and its native `BeamMP-Server.exe`;
batch files and scripts are not supported on Windows. No administrator
privileges or symlink permission is needed. Windows Apply creates independently
managed copies of ZIPs rather than symlinks, so allow enough free disk space.
Source mods and unmanaged files are never deleted by Apply.

Build on Windows with the MSVC C++ build tools and Rust 1.95.0:

```powershell
cargo build --locked --release
.\target\release\beamforge.exe
```

### NixOS

Build natively rather than assuming the Ubuntu binary works:

```bash
nix-shell --run 'cargo build --locked --release && ./run.sh'
```

The desktop launcher does not initialize a Nix shell; on NixOS use the command
above unless the native binary has the required runtime environment already.

### Desktop launcher (optional)

Run `bash install-desktop.sh` from a supported portable or source installation.
The entry uses the installation's absolute path (spaces are supported). Paths
with ambiguous desktop-entry characters are rejected explicitly. Reinstall the
launcher if you move BeamForge. AUR packaging is withdrawn for 0.4.0; see
[Arch packaging status](aur/README.md) in the source repository.

## Configuration

On first run, BeamForge prompts you to set up your directory paths:

1. **Storage**: Directory containing your `.zip` mods.
2. **Server Target**: Path to `Resources/Client`.
3. **Server executable**: Select BeamMP itself. Linux also accepts a trusted script that must forward all arguments using `exec /path/to/BeamMP-Server "$@"` and preserve the working directory. Save ServerConfig.toml before starting. See [session settings](docs/SERVER-LIFECYCLE.md).

On Linux, paths are saved in `config.json` and profiles in `profiles/` in
the existing working directory. On Windows, both live under
`%LOCALAPPDATA%\BeamForge`. Back up both before upgrading; moving the
application executable does not migrate the configuration. Older experimental
Windows configurations can be migrated manually, without overwriting existing files. See
[recovery and legacy migration](docs/RECOVERY.md).

## License

GPL-3.0-or-later. See [LICENSE](LICENSE) for details.
