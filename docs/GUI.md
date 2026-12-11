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

Grid is the default each session. View and inspector do not yet persist between
launches. The inspector closes when filtering/paging removes its archive.
File reveal and deletion are accessible in the inspector; delete goes through
the existing confirmation and backend checks. No new file mutation path.

Remaining work: native GUI interaction tests, visual/HiDPI review on both
platforms, keyboard accessibility review, persistent preview cache, complete
on-demand conflict browser, stock vehicle/map discovery if desired, decomposition
of the remaining modal dialogs. Windows deployment remains disabled.
