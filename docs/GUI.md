# BeamForge desktop interface

The library has one backend-owned page model (up to 64 items). Grid and List
are presentation modes, not separate libraries. Opening the inspector does not
change the profile; the checkbox or inspector selection button does. The
inspector is refreshed by exact archive name and closes if that archive leaves
the page or the catalog becomes unavailable. Selection indicates the intended
profile, not proof that the mods have been deployed to the server.

- `ui/appwindow.slint`: window, toolbar, existing sidebar and modal dialogs.
- `ui/models.slint`: shared `ModItem` schema, re-exported for Rust.
- `ui/components/controls.slint`: reusable action button and checkbox.
- `ui/components/mod-library.slint`: thumbnail, card, list row, inspector.
- `src/app.rs`: authoritative page and inspector snapshot synchronization.
- `src/mods/catalog.rs`: bounded indexed resource overlap summaries.

The original logo and font assets are unchanged. The preview is the image
provided by the existing validated archive preview pipeline; missing previews
use a plain category glyph. Existing stock map selector assets remain untouched.
No fake images or new stock-game extraction, external fonts, or remote assets.

An overlap is not necessarily an incompatibility. The inspector shows the
number of shared indexed resource paths in the current selection and up to six
examples; each names a representative other archive, with a count of any
additional owners. This intentionally does not materialize all pairs. Long
example strings are abbreviated. Pending analysis is shown as pending, not as
proof of no conflicts.

Grid is the default when no saved preference is available. On Linux the last
Grid/List mode is saved on normal exit in the optional private preview cache.
Deleting the cache resets this preference. Windows still defaults to Grid until
its persistent storage is implemented. The inspector closes when filtering/paging
removes its archive and does not persist between launches. Cards put the selection
checkbox over the upper-right corner of the original preview, independently of
opening the inspector. The toolbar keeps the bulk operations and selection count
on one row. A stopped status refers to BeamForge's own process, not proof that
there is no other server running.
File reveal and deletion are accessible in the inspector; delete goes through
the existing confirmation and backend checks. No new file mutation path.

Remaining work: native GUI interaction tests, visual/HiDPI review on both
platforms, keyboard accessibility review, native Windows cache, complete
on-demand conflict browser, stock vehicle/map discovery if desired, decomposition
of the remaining modal dialogs. Windows deployment remains disabled.
