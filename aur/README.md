# Arch Linux packaging — not supported in 0.4.0

The old binary PKGBUILD is withdrawn: it used an outdated release and skipped
its checksum. BeamForge 0.4.0 stores configuration and profiles relative to its
working directory. A system-wide package needs a user-owned data directory,
explicit migration, a fixed checksum of the final published archive, runtime
library verification, and an actual `makepkg`/installed-app smoke test.
Use the portable installation or a native source build instead. Do not simply
change the version of the old recipe or reuse `SKIP`.
