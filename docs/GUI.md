# BeamForge desktop interface

The library has one backend-owned page model (up to 64 items). Grid and List
are presentation modes, not separate libraries. Opening the inspector does not
change the profile; the checkbox or inspector selection button does. The
inspector is refreshed by exact archive name and closes if that archive leaves
the page or the catalog becomes unavailable. Selection indicates the intended
profile, not proof that the mods have been deployed to the server. Apply runs
on a background worker using the draft captured at the time of the click.
Later draft edits are not part of that deployment. Start, path changes and
window close stay blocked until Apply finishes.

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

An overlap is not necessarily an incompatibility. The catalog now checks
all indexed archives for shared resource paths after scanning, even when none
are selected. The Overlaps tab filters to affected archives; its count and the
library-wide warnings do not depend on the draft. The selected set has its own
overlap count and inspector details, recalculated when selection changes.
The inspector shows bounded examples (up to six per scope); each names a
representative other archive, with a count of additional owners. No quadratic
pair list is materialized. Resource paths are compared case-insensitively;
root metadata/preview files and text documentation are excluded by the existing
index rules. Identical/shared resources or intentional patches may be harmless.
Pending or unavailable analysis is not proof that there are no conflicts.

Dup. candidates is separate from Overlaps. Matching entry metadata
(names, sizes and CRCs) identifies possible copies, not proven identical ZIPs.
Related titles, resource sets or map paths may instead indicate different
releases or unrelated modifications. The inspector shows actual archive names
and declared version when available. Choose a peer and compare ZIP bytes on
demand (up to 1 GiB per ZIP); no payload hashing is performed merely to list
candidates. A different byte stream may still contain the same packed mod.
The comparison does not identify an original or delete an archive.

Grid is the default when no saved preference is available. On Linux and Windows
the last Grid/List mode is saved on normal exit in the optional private preview
cache. Deleting the cache resets this preference. The inspector closes when filtering/paging
removes its archive and does not persist between launches. Cards put the selection
checkbox over the upper-right corner of the original preview, independently of
opening the inspector. The toolbar keeps the bulk operations and selection count
on one row. A stopped status refers to BeamForge's own process, not proof that
there is no other server running.
File reveal is available in the inspector. Archive deletion is disabled in
both the interface and backend to protect previous deployments. Profile
archiving, discarding unsaved selection on profile switch or application close,
and force-stopping a managed server use an in-app confirmation. Cancel is the
initial keyboard choice. Configuration errors remain visible until dismissed;
save or cancel an open server settings draft before closing the window.

The map list uses virtualized rows. Large catalogs keep all valid maps
selectable while loading only the selected mod thumbnail; the detail panel
loads the current map preview on demand. Unrelated archive preview updates
do not rebuild the map selector. The preview worker prioritizes the current
filtered page as it changes. Preview-only updates replace individual rows in
the existing page model; they do not reset the entire grid or list. Session
images use bounded raw RGBA files for smaller libraries and compact PNG files
when the worst-case raw size would exceed the session budget.

Remaining work: native GUI interaction tests, visual/HiDPI review on both
platforms, keyboard accessibility review, complete
on-demand conflict browser, stock vehicle/map discovery if desired, decomposition
of the remaining modal dialogs. Windows native GUI and real server validation remain required.
