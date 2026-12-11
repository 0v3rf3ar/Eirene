---
name: artifact-icons
description: Source and embed premade SVG icons for navigation, headings, and controls in Eirene artifacts.
---

Use [Tabler Icons](https://github.com/tabler/tabler-icons) for standard UI symbols. Browse the repository's `icons/outline` and `icons/filled` directories or use the official `@tabler/icons` package if it is available locally. For example, use the outline SVGs `menu-2.svg`, `search.svg`, and `x.svg` for opening navigation, search, and closing a panel. Select the actual upstream markup during authoring. Use one icon family and stroke weight throughout the app, with filled variants where they communicate selection. If source access is unavailable, use clear text labels for any symbols you cannot source.

Embed only the SVGs the app uses. Inline each icon or define it once as a local `<symbol>` and reference it with `<use href="#…">`. Preserve the source viewBox, use `currentColor` for theme-aware strokes or fills, and size the icon separately from its button's hit area. Keep the upstream MIT license and copyright notice in the published HTML when embedding Tabler assets. The preview and exported app must render icons without network access.

Hide decorative SVGs from assistive technology with `aria-hidden="true"`. Give icon-only buttons accessible action names and give unfamiliar actions visible text. Use subject-specific symbols in view headings where they improve orientation. The publish tool's `icon_path` is a separate, original 24×24 icon for the artifact itself.
