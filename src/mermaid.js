// Runs in a dedicated Web Worker or in the local terminal renderer.
async function diagram(source, terminal = false, graphics = true) {
  if (source.length > 8192 || source.split(/[;\n]/).length > 120) return {};
  source = source.replace(/^[ \t]*%%[^\n]*/gm,"").trim();
  source=source.replace(/^---\s*\n[\s\S]*?\n---\s*\n/,"").trim();
  if (/^(?:pie|gantt)\b/i.test(source)) {
    const lines=source.replace(/^(?:pie(?:\s+showData)?|gantt)\b/i,"").split("\n").map(line=>line.trim());
    const chart = /^pie\b/i.test(source) ? pieChart : ganttChart;
    const result = chart(lines);
    if (terminal) {
      const wide = chart===pieChart ? asciiPie(lines,result) : result.text;
      result.layouts = [wide, chart(lines,true).text].map(normalizeArt).filter(Boolean);
      if (!graphics) delete result.svg;
    }
    return result;
  }
  if (!/^(?:graph|flowchart|sequenceDiagram|classDiagram|stateDiagram(?:-v2)?|erDiagram)\b/i.test(source)) {
    return terminal ? {layouts:asciiLayouts(source)} : {};
  }
  if (/^(?:graph|flowchart)\b/i.test(source)) {
    // Separate compact edges such as A-->B without rewriting label contents.
    source = source.replace(/"[^"]*"|\[[^\]]*\]|\([^)]*\)|\{[^}]*\}|\|[^|\n]*\||;|<?(?:-->|==>|-\.->|---|===|-\.-)/g, part => {
      if (part === ";") return "\n";
      if (/^[-<=]/.test(part)) return " " + part;
      return part;
    }).trim();
    source=source.replace(/((?:-->|==>|-\.->)\s*\|[^|\n]+\|)(?=\w)/g,"$1 ");
    if (/(?:-->|==>|-\.->)\s*$/m.test(source)) return {};
  }
  if (!source.includes("\n")) return {};
  const layouts = terminal ? asciiLayouts(source) : undefined;
  if (!graphics) return {layouts};
  let text, svg;
  if (!terminal) try {
    text = beautifulMermaid.renderMermaidAscii(source, {paddingX:3,paddingY:2,boxBorderPadding:0});
    if (text.length > 32768 || !text.trim()) text = undefined;
  } catch {}
  try {
    const colors = {
      text:"#e6edf7", "text-sec":"#bcc9db", "text-muted":"#a1aec4","text-faint":"#8090a6",
      line:"#93a9c5", arrow:"#82ccff", "node-fill":"#233147", "node-stroke":"#7299c9",
      "group-fill":"#151e2f", "group-hdr":"#223148", "inner-stroke":"#475d7a", "key-badge":"#354965"
    };
    // Use fixed local colors and fonts for SVG viewers without CSS variables.
    const result = (await beautifulMermaid.renderMermaid(source,{padding:18,font:"sans-serif"}))
      .replace(/<style>[\s\S]*?<\/style>/g,"")
      .replace(/ style="--bg:[^"]*"/,' font-family="sans-serif"')
      .replace(/var\(--_([\w-]+)\)/g,(_,key)=>colors[key] || colors.text)
      .replace(/<svg [^>]+>/,tag=>tag+'<rect width="100%" height="100%" fill="#111827"/>');
    if (result.length < 524288 && !/<(?!\/?(?:svg|g|rect|line|path|text|tspan|defs|marker|polyline|polygon|circle|ellipse|title)\b)|(?:href|on\w+)\s*=|url\((?!#)|@import/i.test(result)) svg = result;
  } catch {}
  return {text,svg,layouts};
}

if (typeof self !== "undefined") {
  self.onmessage = async event => self.postMessage(await diagram(event.data));
}
