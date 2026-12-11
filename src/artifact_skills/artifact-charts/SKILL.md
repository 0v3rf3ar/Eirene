---
name: artifact-charts
description: Design responsive, accessible charts and interactive data views when an Eirene artifact benefits from visualization.
---

Start with what the reader needs to learn. Use bars for comparisons, lines for trends, histograms or box plots for distributions, scatterplots for relationships, and stacked bars for part-to-whole comparisons. Use heatmaps, maps, timelines, or other specialized forms when the question and data call for them. A table suits precise lookup. Keep source values and units intact, distinguish sample data, and mark missing observations separately from zeros.

Render from the artifact's data with responsive SVG, HTML/CSS, or Canvas for dense views. Keep rendering code and assets embedded. Use a zero baseline for bars, explicit scales and units, readable ticks, and meaningful legends. Reflow labels or use horizontal bars or small multiples on phones. For Canvas, size the backing buffer for the device pixel ratio and redraw when the container changes size.

When exploration helps, implement working filters, series toggles, drill-downs, or range selectors. Update the chart, summary, and accessible data together from the same state. Important values must be reachable by keyboard and touch when tooltips are used. Provide a text summary and a semantic table where readers need exact values. Use labels, patterns, or shapes alongside color. Check both themes and test long labels, empty filters, missing values, and narrow layouts.
