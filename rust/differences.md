# Differences from the Qt build

Each needs Tony's approval before the switch.

- The right-click menu is drawn inside the window, so it scrolls in a small one.
- Image formats only KImageFormats reads show the info card.
- `map` works with an emoji as a key. The Qt build splits it into two halves, so the binding never runs.
- A tab in a folder whose name isn't valid UTF-8 is restored. `state.json` holds its exact path under `tab-urls`, which the Qt build ignores.
- A `state.json` that can't be read, for example because of its permissions, is left alone and saving fails. The Qt build treats it as empty and replaces it.
- A base16 color with an alpha channel (`#AARRGGBB`) is drawn opaque.
