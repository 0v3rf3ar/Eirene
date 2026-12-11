---
name: artifact-frontend
description: Design and review the user-facing pages of a standalone Eirene artifact.
---

Before writing HTML, choose the audience, the first action they should take, and the element their eyes should land on. For each view, decide its composition and what changes after an interaction. Give different tasks different layouts. A visual studio puts the canvas first, a report favors readable measures and clear reading order, and a planner foregrounds the time grid. Carry one visual language between views through type, spacing, and controls.

Create a cohesive visual identity derived from the subject. Use a small palette, a deliberate typography scale, and a spacing rhythm. Give the artifact real content and a useful initial state. Design active, hover, focus, validation, empty, and disabled states for controls that need them. Use one dominant action per view. Save decoration for places where it helps the subject.

Build complete light and dark palettes with semantic CSS tokens for page, surface, raised surface, text, muted text, border, accent, and focus. Put light values on `:root`, dark values on `html[data-theme="dark"]`, and include a `prefers-color-scheme: dark` fallback for `html:not([data-theme])`. Use the tokens on every view, inputs, menus, charts, and canvas surroundings. Eirene sets `document.documentElement.dataset.theme` in preview. For portable HTML include a theme control or respect the system preference. Keep contrast and readable chart labels in both themes. Preserve the artwork's intended colors unless its UI explicitly edits them.

Use Eirene's neutral gray dark palette for the application chrome: page `#212529`, surface `#343A40`, raised surface `#495057`, border `#6C757D`, muted text `#ADB5BD`, secondary text `#CED4DA`, focus and active accents `#DEE2E6` and `#E9ECEF`, and main text `#F8F9FA`. Use dark text on light filled buttons. Content colors, including the artwork and chart series, can carry the artifact's own palette.

Before publishing, review each view at wide and narrow widths in both palettes. Check content hierarchy, scrolling, touch targets, keyboard focus, and the primary workflow from start to finish. Fix clipped controls, unresolved placeholders, and demo-only interactions. If browser tools are available, exercise the riskiest interaction and fix the result before publishing.
