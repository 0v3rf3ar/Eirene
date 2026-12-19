---
name: artifact-interaction
description: Build and verify working single-page eirene apps with adaptive tab bars, responsive menus, forms, and state.
---

Build one complete workflow around the user's primary task. Use a single HTML document with inline CSS and vanilla JavaScript. Keep the active view and app data in state, and derive views and controls from that state. Where users need to return to a view, use fragment navigation with working browser Back and Forward. Save durable user work with the artifact bridge when available and keep the main workflow usable in exported HTML.

Use semantic links for navigation and buttons for actions. For mobile navigation, use a disclosure button with `aria-expanded` and `aria-controls`, or a modal drawer when navigation needs to take over the screen. Close a temporary drawer after selection and on Escape, and restore focus appropriately. Use ordinary links in site navigation. Reserve ARIA menu roles for application action menus that implement arrow-key navigation. Make menus open by click, tap, and keyboard. Keep focused items visible and manage focus when a dialog opens or closes.

Include the viewport meta tag. Start with a fluid phone layout and expand to sidebars or split panes when the available width supports them. Keep essential controls reachable with comfortably sized touch targets. Let toolbars wrap and panels scroll where needed, and keep menus within the visible viewport. Show the current view and selection. Wire forms, buttons, filters, and menus to real behavior with visible feedback, useful empty states, and validation that preserves user input.

## Adaptive tabs

Use top-level tabs when the app has a few peer destinations that users switch between frequently. On phones, use a persistent bottom bar with equally sized destinations, embedded Tabler icons, short visible labels, and a distinct active indicator. Aim for three to five destinations with touch targets at least 44 CSS pixels high. On desktop, move those same destinations into a labeled sidebar or horizontal header based on the content layout. Match the artifact's own visual identity.

Use one navigation element and one destination list across breakpoints. A typical document structure is `<div class="app"><nav aria-label="Primary">…</nav><main id="main">…</main></div>`. Give each destination a real fragment link such as `href="#overview"`. On phones, place the navigation in a bottom row outside a scrolling main region, with bottom padding using `env(safe-area-inset-bottom, 0px)`. Use a viewport meta tag with `width=device-width, initial-scale=1, viewport-fit=cover`. If using fixed positioning, reserve the bar's full rendered height in the content area. On desktop, use a two-column grid for a sidebar or a top row for horizontal navigation. Keep the final content, focused controls, and open menus clear of the bar.

On initial load and every `hashchange`, resolve the fragment to a known view or the default view. Render or reveal that view and set `aria-current="page"` on its link. Keep inactive views out of the tab order. Preserve unfinished edits and relevant filters when switching views. Use CSS for breakpoint changes so resizing preserves the current destination, app state, and focus. When a route change removes focused content, move focus to the new view heading or main region.

For tabs that switch panels within a view, use a labeled `role="tablist"`, buttons with `role="tab"` and `aria-controls`, and matching `role="tabpanel"` elements with `aria-labelledby`. Synchronize `aria-selected`, roving `tabindex`, and panel visibility. Support arrow keys along the tab list's orientation, Home and End, and Enter or Space for manual activation. On narrow screens, keep labels readable and scroll the selected tab into view when the strip overflows.

Check each destination by tap and keyboard, then verify direct links, Back and Forward, and a resize while a secondary view is active. Check long labels, visible focus, and whether the bottom bar covers content on a narrow phone.

Before publishing, open the artifact at representative phone and desktop widths when browser tools are available. Complete the primary workflow with keyboard and touch or touch emulation, open and dismiss menus, check resizing and navigation, and test persistence or export where implemented. Fix clipping, overflow, focus loss, and broken actions before delivery. Check the exported HTML offline when the workflow includes export.

Use motion to explain causality. For example, when a track moves in a queue, measure the old and new row positions, translate by the difference and animate back to zero over 180ms with ease-out. Cancel prior animations on rapid input. Keep the underlying order correct even when animation is disabled. Skip page-wide entrance sequences and looping decorative effects. On touch, commit a drag only after a movement threshold and handle pointercancel by restoring the prior state.
