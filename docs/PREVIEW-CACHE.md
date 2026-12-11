# Preview cache (Linux)

`src/mods/cache.rs` implements an optional, disposable **display-only** cache. It
is not a mod catalog, integrity database, trusted path source or deployment
manifest. Indexing and archive validation still read the current archives.

- Root: `$XDG_CACHE_HOME/beamforge/previews-v1`, or
  `$HOME/.cache/beamforge/previews-v1` when XDG_CACHE_HOME is unset/relative.
- Require absolute paths, ordinary directory components, trusted owners and
  permissions; reject symlink ancestors and a non-private cache directory.
  Existing permissions are not changed. A cache failure falls back to private
  session previews. Windows and other platforms use session previews only.
- 256 fixed slots, two candidate slots per source (the original slot and its
  opposite half). Prefer existing exact entries and empty slots, otherwise
  evict the primary valid entry. Existing v1 entries remain readable, and
  the maximum file count and disk budget are unchanged. Each slot contains a version tag, original chosen PNG/JPEG
  bytes (up to 512 KiB), dimensions and bounded raw RGBA thumbnail (up to
  640x360). The original bytes must match exactly, even if the slot collides.
  Standard Rust hashing is used only to select the slot, not authenticate data.
  Changing the source image invalidates its hit regardless of name or timestamp.
- Each entry is at most 1,445,908 bytes. Slot files consume at most about 353 MiB
  from app-created entries. At most one fixed `.pending` per slot can coexist;
  abandoned staging files can approximately double that bound (plus small view
  preference). Foreign files in the directory are neither counted nor deleted.
  This is not a filesystem quota. Source images above 512 KiB bypass the cache.
- Entry reads refuse symlinks, hardlinks, nonregular files, foreign ownership,
  nonprivate permissions and oversized entries. Lengths/dimensions are checked
  before constructing a raw pixel buffer. No cached compressed image is decoded.
- Writers use exclusive private staging files and rename. Unknown files, corrupt
  entries and existing staging files are left alone; affected slots can miss
  indefinitely until the user explicitly clears the cache. Other cache instances
  can read old or new complete entries. Cache writes are not power-loss durable;
  loss of a cache entry is harmless. No automatic recursive deletion.
- Archive input is still bounded and read from the current ZIP, so a cache hit
  avoids the original image decoder and resizer, not ZIP reading, indexing, PNG
  encoding or Slint loading. Measure real cold/warm runs rather than assuming a
  speedup. `Preview cache: N hits, M generated (enabled: true/false)` is emitted
  when a worker finishes or stops sending. Counts are per worker, not necessarily
  all archives; identical previews may hit even on the first run.
- The last Grid/List mode is saved on normal exit as a four-byte preference in
  the same private directory. Removing cache resets it; it is not a critical
  configuration file. Profiles, config.json and BeamMP are not migrated here.

## Security boundary and known limitations

Cache data is not authenticated; an actor with write access as the same user
can forge the display thumbnail. This cannot authorize deployment or replace a
mod archive. Protection against a malicious same-UID process racing directory
replacement is not complete; no dirfd-based secure traversal is implemented.
The cache is optional, and should not be enabled on a path shared with untrusted
writers. Windows ACL/reparse handling for persistent cache is not yet verified.

## Testing / manual cleanup

For every isolated GUI run, explicitly set an absolute `XDG_CACHE_HOME` inside
the unique fixture directory, including the existing manual-test launcher. Keep
that value across the cold/warm runs and change it only for a new fixture. Do not
use the normal home cache during tests. Verify cache hits, invalidation, fallback
for untrusted paths, staging collisions, Grid/List persistence and all prior
profile and server behavior. To clear test cache, close its application instances
and remove only the known disposable fixture cache after checking its path; never
recursively delete the user's actual cache, storage or config as part of tests.
