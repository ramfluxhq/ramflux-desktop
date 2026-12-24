# RF design artifacts

The token snapshot, light/dark GPUI themes and navigation geometry are imported
outputs of the design compiler. Their hashes are recorded in `generated/manifest.json` and
checked by `python3 scripts/check-rf-design.py` in CI. Update these artifacts
together from the reviewed design pipeline; do not maintain another token
generator or edit the snapshot as an independent source.

The native theme adapter loads both registered GPUI Kit themes and the
RF-specific rail/avatar roles. Navigation and state stay handwritten. The first
generated conversation-row probe uses the mobile reference geometry; the desktop
adapter follows its desktop reference's 64-pixel rows and 40-pixel avatars.

The presentation catalog is imported into the navigation crate's `generated/`
directory by the design compiler's desktop sync command. Its ownership manifest
records every generated file, including the native themes; the design guard
checks those hashes. Generated modules are excluded from rustfmt so imports
remain byte-identical. Conversation behavior, native editors, selection, menus
and mutation availability remain handwritten by their feature owners.

## Themes are token sets

Every `generated/<id>.json` except `manifest.json` is a theme: the build of the
navigation crate embeds each one and registers it, so adding a theme needs no
code change. Its RF roles (rail, avatars, bubbles, radii, type sizes) come from
`tokens/rf-tokens.json` under the key `<id>`, or under the theme's mode
(`light`/`dark`) when the token file has no such key; a token the set leaves out
keeps the mode's generated value. To add one, export `<id>.json` (and optionally
the `<id>` token set) from the design pipeline, record both in the manifest, and
optionally name it in the locale files as `theme.name.<id>`. The Settings picker
lists it next to Light, Dark and Follow system.

## Recorded deviations from the design source

- Input border. The field outline is lighter than the design source draws it
  so that it reaches 3:1 contrast against the page and against the field's own
  fill: `#858585` in the light theme and `#828282` in the dark theme (the kit paints the dark field fill as a
  share of this colour over the page, so the outline has to clear 3:1 against
  that derived fill, not only against the page) (the
  source has `#E0E0E0` and `#2C2C2C`). The token snapshot, both themes, the
  Pencil variables and the generated manifests carry the new values; the
  generator's `input_sha256` and the reference boards still describe the old
  source. A later sync from the design pipeline must carry these two values
  over (or the source must be updated first), or it will undo the contrast
  fix.
- Navigation rail width. The left navigation rail is widened from `68 px` to
  `80 px` (`geometry.rail`, `geometry.rs`, `generated/rf_geometry.rs`, and the
  design manifests) so active semibold rail captions (`Messages`, `Contacts`,
  Spanish `Mensajes` / `Contactos`, and CJK labels) fit inside the rail item
  buttons with clear horizontal breathing margin and zero edge clipping. A
  later sync from the design pipeline must carry this `80 px` rail width over
  (or update the design source first).
