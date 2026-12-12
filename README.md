# <img src="ui/icons/beamforge.svg" width="40" height="40" align="absmiddle" valign="middle" /> BeamForge

A fast and lightweight mod and profile manager for BeamMP dedicated servers.

<p align="center">
  <img src="screenshots/preview.png" alt="BeamForge UI" width="100%" />
</p>

## Features

- **Mod Profiles**: Create, save, and switch mod presets (drift, rally, race, vanilla) in one click.
- **Car & Map Previews**: Shows preview pictures for vehicles and maps directly in the list, loaded smoothly in the background.
- **Conflict Detector**: Alerts you if active mods overwrite each other (e.g. duplicate versions of the same car or map) to prevent crashes.
- **Mod Management**: Instant search, category filters (Cars, Maps, Wheels, Other), and opening mod files in your file manager.
- **Live Server Console**: Start/stop your BeamMP server and enter console commands directly from the UI.
- **Visual Config Editor**: Easily edit `ServerConfig.toml` (name, max players, port, auth key) and select maps with visual previews.

## How it works

1. **Storage**: Central folder with all your downloaded `.zip` mods.
2. **Server Target**: Folder where the BeamMP server serves mods to players.
3. Select or create a profile, then use **Apply mods** to deploy the draft. The save icon saves only the selected profile, separately from Apply.
4. **Start applied** starts the last applied deployment from the target manifest, not the current draft. Apply an empty profile once if no mods are wanted. The target must be the selected server's `Resources/Client` directory.
5. Archive deletion in BeamForge is disabled to protect earlier deployments. Profile archiving requires confirmation and retains a backup. See [recovery instructions](docs/RECOVERY.md).

## Archive inspection

Catalog scans and Apply/Start inspect ZIP structure under explicit metadata limits; they do not fully decode or authenticate every resource. See [archive checks and compatibility limits](docs/ARCHIVE-CHECKS.md) for the separate read-only payload verification command, resource limits and known limitations.

## Server shutdown (Linux)

**Stop server** requests BeamMP's console `exit` command; normal commands are
then refused. After 10 seconds, **Force stop** becomes available if the managed
process session has not stopped. Force stop can lose unsaved state. BeamForge
never automatically escalates to a process-name kill. See [server lifecycle and
limitations](docs/SERVER-LIFECYCLE.md).

## Installation & Running

### Pre-built binary (Recommended)

Download the latest release archive from [Releases](https://github.com/wiensingodwieting/beamforge/releases):

```bash
tar -xzvf beamforge-*-linux-x86_64.tar.gz
cd beamforge-*-linux-x86_64
./run.sh
```

### Building from source

Requirements: Rust 1.75+ and system libraries (`wayland`, `libxkbcommon`, `libGL` / `mesa`, `fontconfig`).

```bash
git clone https://github.com/wiensingodwieting/beamforge.git
cd beamforge
cargo run --release
```

### Arch Linux (AUR / PKGBUILD)

```bash
cd aur && makepkg -si
```

### NixOS

```bash
./run.sh
```

### Desktop launcher (optional)

To integrate BeamForge into your desktop application menu:

```bash
./install-desktop.sh
```

## Configuration

On first run, BeamForge prompts you to set up your directory paths:

1. **Storage**: Directory containing your `.zip` mods.
2. **Server Target**: Path to `Resources/Client`.
3. **Server Script / Binary**: Path to `start-server.sh` or `BeamMP-Server`.

Paths are saved locally in `config.json` (ignored by git).

## License

GPL-3.0-or-later. See [LICENSE](LICENSE) for details.
