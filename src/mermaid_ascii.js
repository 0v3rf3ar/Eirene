function asciiPie(lines, chart) {
  const values = lines.map(s=>s.match(/^"([^"]+)"\s*:\s*(\d+(?:\.\d+)?)\s*;?$/)).filter(Boolean);
  if (!chart.text || values.length<2 || values.length>12) return chart.text;
  const total=values.reduce((n,m)=>n+Number(m[2]),0);
  let cumulative=0;
  const limits=values.map(m=>cumulative+=Number(m[2])/total);
  const key=i=>String.fromCharCode(65+i);
  const title=lines.find(s=>/^title\s/i.test(s));
  const result=title?[title.slice(6).trim(),""]:[];
  const legend=values.map((m,i)=>{
    const pct=Number((100*Number(m[2])/total).toFixed(1))+"%";
    return key(i)+"  "+m[1].padEnd(Math.max(...values.map(v=>v[1].length)))+"  "+pct.padStart(6)+"  "+m[2];
  });
  const canvas=Array.from({length:15},()=>Array(31).fill(" "));
  const dots=" .:-=+*#@";
  for (let y=-7;y<=7;y++) {
    for (let x=-15;x<=15;x++) {
      const radius=Math.hypot(x/15,y/7);
      if (radius>1.045) continue;
      const angle=(Math.atan2(x/15,-y/7)/(2*Math.PI)+1)%1;
      const slice=limits.findIndex(limit=>limit>angle);
      canvas[y+7][x+15]=radius>.93?"*":dots[1+(slice*3)%8];
    }
  }
  for (let i=0;i<values.length;i++) {
    const angle=((limits[i-1]||0)+limits[i])*Math.PI;
    const x=Math.round(15+9*Math.sin(angle)), y=Math.round(7-4.5*Math.cos(angle));
    if (Number(values[i][2])/total>=.06) canvas[y].splice(x-1,3," ",key(i)," ");
  }
  for (const [i,row] of canvas.entries()) {
    const label=legend[i-7+Math.floor(legend.length/2)];
    result.push(row.join("")+(label?"   "+label:""));
  }
  return result.join("\n");
}

// Reuse the flowchart router for nodes with explicit relationships.
function asFlowchart(source) {
  const nodes=new Map(),edges=[];
  for (const raw of source.split("\n").slice(1)) {
    const line=raw.trim();
    const node=line.match(/^(?:service|junction)\s+([\w-]+)(?:\([^)]*\))?(?:\[([^\]]+)\])?/) ||
      line.match(/^(?:Person|System|Container|Component|Deployment_Node)(?:_\w+)?\(\s*([\w-]+)\s*,\s*"([^"]+)"/i);
    if (node) { nodes.set(node[1],node[2]||node[1]); continue; }
    const rel=line.match(/^Rel(?:_\w+)?\(\s*([\w-]+)\s*,\s*([\w-]+)\s*,\s*"([^"]+)"/i);
    if (rel) {edges.push(rel[1]+" -->|"+rel[3]+"| "+rel[2]); continue;}
    const link=line.match(/^([\w-]+)(?:\{group\})?:[TBRL]\s*(<?-->?)\s*[TBRL]:([\w-]+)/);
    if (link) {
      const [,from,arrow,to]=link;
      edges.push(arrow==="<--" ? to+" --> "+from : from+" "+(arrow==="--"?"---":arrow)+" "+to);
    }
  }
  if (!nodes.size || !edges.length) return;
  return ["flowchart LR",...[...nodes].map(([id,label])=>id+"["+label+"]"),...edges].join("\n");
}

// Additional terminal layouts. Keep model-provided labels as data, never markup.
const unquote = value => value.trim().replace(/^"(.*)"$/, "$1");
const meter = (ratio, width) => {
  const count = Math.max(0, Math.min(width, Math.round(width * ratio)));
  return "#".repeat(count) + ".".repeat(width - count);
};
function asciiTree(lines) {
  const root = {children:[],depth:-1};
  const parents = [root];
  for (const line of lines) {
    if (!line.trim() || /^\s*::/.test(line)) continue;
    const depth = line.search(/\S/);
    const raw = line.trim().split(":::")[0].replace(/\s*@\{.*\}$/, "");
    const label = raw.match(/^[\w-]*[({\[]+(.+?)[)}\]]+$/)?.[1] || raw;
    const node = {depth,label:unquote(label),children:[]};
    while (depth <= parents.at(-1).depth) parents.pop();
    parents.at(-1).children.push(node);
    parents.push(node);
  }
  const output = [];
  function visit(parent, prefix) {
    parent.children.forEach((node,i) => {
      const last = i === parent.children.length-1;
      const branch = parent === root ? "" : last ? "'-- " : "|-- ";
      output.push(prefix + branch + node.label);
      visit(node, prefix + (parent === root ? "" : last ? "    " : "|   "));
    });
  }
  visit(root,"");
  return output.join("\n");
}

function asciiTimeline(lines, journey) {
  const output = [];
  for (const line of lines) {
    if (/^section\s+/i.test(line)) {
      output.push("", "[ " + line.slice(8).trim() + " ]");
      continue;
    }
    const [label, ...values] = line.split(/\s*:\s*/);
    if (!values.length) return;
    if (journey) {
      const score = Number(values.shift());
      if (!Number.isInteger(score) || score<1 || score>5) return;
      output.push("[" + meter(score/5,5) + "] " + label + (values.length ? " ("+values.join(": ")+")" : ""));
    } else {
      if (label) output.push("o  " + label);
      for (const value of values) output.push("|  +-- " + value);
    }
  }
  return output.join("\n").trim();
}

function asciiGit(lines) {
  const branches = ["main"], output = [];
  let current = 0, number = 0;
  for (const line of lines) {
    const [verb,name] = line.split(/\s+/);
    const lanes = branches.map(() => "|   ");
    const id = line.match(/\bid:\s*"([^"]+)"/)?.[1];
    const tag = line.match(/\btag:\s*"([^"]+)"/)?.[1];
    if (verb==="branch" && name) {
      if (branches.includes(name)) return;
      branches.push(name);
      lanes[current] = "+" + "-".repeat((lanes.length-current)*4-2) + ">";
      output.push(lanes.slice(0,current+1).join("") + " " + name);
      current = branches.length-1;
      continue;
    }
    if (verb==="checkout" || verb==="switch") {
      current = branches.indexOf(name);
      if (current<0) return;
      continue;
    }
    if (verb==="merge" || verb==="cherry-pick") {
      const from = branches.indexOf(name);
      if (verb==="merge" && from<0) return;
      if (from>=0) {
        const a=Math.min(from,current), b=Math.max(from,current);
        for (let i=a;i<b;i++) lanes[i]=i===a?"+---":"----";
        lanes[b]="+   ";
      }
    } else if (verb!=="commit") return;
    lanes[current]="*"+lanes[current].slice(1);
    const action = verb==="merge" ? "merge "+name : verb==="cherry-pick" ? "pick "+id : id || "commit "+(++number);
    output.push(lanes.join("") + branches[current] + "  " + action + (tag ? " ["+tag+"]" : ""));
  }
  return output.join("\n");
}

function asciiXY(lines, width) {
  const data = [];
  let labels = [];
  for (const line of lines) {
    const match=line.match(/^(bar|line|x-axis)\b[^[]*\[([^\]]+)\]/i);
    if (!match) continue;
    const items=match[2].split(",").map(unquote);
    if (match[1]==="x-axis") labels=items;
    else data.push({kind:match[1],values:items.map(Number)});
  }
  const all=data.flatMap(s=>s.values);
  if (!all.length || !all.every(Number.isFinite) || all.length>256) return;
  const min=Math.min(...all,0), max=Math.max(...all,0);
  const x = n => Math.round((n-min)/(max-min||1)*(width-1));
  const output=[];
  for (const [series,{kind,values}] of data.entries()) {
    if (data.length>1) output.push(kind.toUpperCase()+"  "+(series+1));
    const names=values.map((_,i)=>labels[i]||String(i+1));
    const size=Math.max(...names.map(s=>s.length));
    for (const [i,value] of values.entries()) {
      const row=Array(width).fill(" ");
      row[x(0)]="|";
      if (kind==="bar") {
        for (let j=Math.min(x(0),x(value));j<=Math.max(x(0),x(value));j++) {
          if (j!==x(0)) row[j]="#";
        }
      } else {
        if (i) {
          const a=x(values[i-1]),b=x(value);
          for (let j=Math.min(a,b);j<Math.max(a,b);j++) row[j]=".";
        }
        row[x(value)]="*";
      }
      output.push(names[i].padEnd(size)+"  "+row.join("")+"  "+value);
    }
  }
  return output.join("\n");
}

function asciiQuadrant(lines, width) {
  const points=[], labels=[], names={};
  for (const line of lines) {
    const pair=line.match(/^(.+?)\s*:\s*\[([.\d]+),\s*([.\d]+)\]/);
    const quadrant=line.match(/^quadrant-(\d)\s+(.+)/);
    if (pair) {
      const [,name,x,y]=pair;
      if (![+x,+y].every(n=>n>=0 && n<=1)) return;
      points.push({name,x:+x,y:+y});
    } else if (quadrant) names[quadrant[1]]=quadrant[2];
    else if (/^[xy]-axis\s/.test(line)) labels.push(line.replace("-axis ",": "));
  }
  if (!points.length || points.length>26) return;
  const mid=Math.floor(width/2);
  const grid=Array.from({length:11},(_,y)=>Array.from({length:width+1},(_,x)=>
    x===mid ? y===5?"+":"|" : y===5?"-":" "));
  points.forEach(({x,y},i)=>{
    const row=grid[Math.round(10*(1-y))], pos=Math.round(x*width);
    row[pos]=/[A-Z*]/.test(row[pos])?"*":String.fromCharCode(65+i);
  });
  const title=(a,b)=>(names[a]||"").padEnd(mid+1)+(names[b]||"");
  return [title(2,1),...grid.map(row=>row.join("")),title(3,4),...labels,
    ...points.map((p,i)=>String.fromCharCode(65+i)+"  "+p.name+" ("+p.x+", "+p.y+")")].join("\n");
}

function asciiExtra(source, width) {
  const [header,...raw] = source.split("\n");
  const kind=header.split(/\s/)[0].toLowerCase().replace(/-beta$/,"");
  const lines=raw.map(s=>s.trim()).filter(Boolean);
  const title=lines.find(s=>/^title\s/.test(s));
  const data=lines.filter(line=>line!==title);
  let result;
  switch (kind) {
    case "mindmap": case "kanban": case "treemap":
      result=asciiTree(raw); break;
    case "timeline": case "journey":
      result=asciiTimeline(data,kind==="journey"); break;
    case "gitgraph": result=asciiGit(data); break;
    case "xychart": result=asciiXY(data,width); break;
    case "quadrantchart": result=asciiQuadrant(data,width); break;
    case "packet": {
      const rows=[];
      for (const line of data) {
        const match=line.match(/^(\d+)(?:-(\d+))?\s*:\s*"(.+)"$/);
        if (!match) return;
        const [,first,last=first,name]=match;
        const bits=Number(last)-Number(first)+1;
        if (!(bits>0 && bits<=65536)) return;
        rows.push((first+"-"+last).padEnd(9)+" ["+"=".repeat(Math.min(bits,width))+"] "+name+" ("+bits+"b)");
      }
      result=rows.join("\n"); break;
    }
    case "sankey": {
      const rows=data.map(line=>line.split(/\s*,\s*/).map(unquote));
      if (rows.some(parts=>parts.length!==3 || !(+parts[2]>=0) || !Number.isFinite(+parts[2]))) return;
      const peak=Math.max(...rows.map(r=>+r[2]))||1;
      result=rows.map(([from,to,value])=>from+"  +"+ "=".repeat(Math.round(+value/peak*width)) +"> "+to+"  "+value).join("\n");
      break;
    }
    case "requirementdiagram": {
      const rows=[];
      for (const line of data) {
        if (line==="}") continue;
        if (line.endsWith("{")) rows.push("["+line.slice(0,-1).trim()+"]");
        else if (line.includes("->") || line.includes("<-")) rows.push("  "+line);
        else if (line.includes(":")) rows.push("  | "+line);
        else return;
      }
      result=rows.join("\n"); break;
    }
  }
  if (result) return (title ? unquote(title.slice(6))+"\n\n" : "")+result;
}

function normalizeArt(text) {
  if (!text || text.length>32768) return "";
  return text.replace(/[─━]/g,"-").replace(/[│┃]/g,"|").replace(/[┌-╿]/g,"+")
    .replace(/[█▓]/g,"#").replace(/[░▒]/g,".").replace(/[►▶→]/g,">")
    .replace(/[◀◄←]/g,"<").replace(/▼/g,"v").replace(/▲/g,"^")
    .replace(/◆/g,"*").replace(/ · /g," / ").replace(/–/g,"-")
    .split("\n").map(line=>line.trimEnd()).join("\n").replace(/^\n+|\n+$/g,"");
}

function asciiLayouts(source) {
  const layouts=[];
  if (/^(?:architecture-beta|C4(?:Context|Container|Component|Deployment))\b/i.test(source)) {
    source=asFlowchart(source);
    if (!source) return [];
  }
  if (/^stateDiagram/i.test(source)) {
    source=source.replace(/\[\*\](?=\s*-->)/g,"Start").replace(/(-->\s*)\[\*\]/g,"$1End");
  }
  if (/^classDiagram/i.test(source)) {
    source=source.replace(/^\s*([\w-]+)\s*--\|>\s*([\w-]+)/gm,"$2 <|-- $1");
  }
  if (/^(?:graph|flowchart|sequenceDiagram|classDiagram|stateDiagram(?:-v2)?|erDiagram)\b/i.test(source)) {
    const vertical=source.replace(/^((?:graph|flowchart)\s+)(?:LR|RL)\b/i,"$1TD");
    for (const [input,padding] of [[source,1],[vertical,0]]) {
      try {
        const art=beautifulMermaid.renderMermaidAscii(input,{
          useAscii:true,paddingX:padding?5:3,paddingY:2,boxBorderPadding:padding
        });
        // Keep horizontal padding inside boxes without empty interior rows.
        layouts.push(art.split("\n").filter((line,i,all)=>
          !(padding && /^(?:graph|flowchart|stateDiagram)/i.test(input) && /^\s*\|[ |]*\|\s*$/.test(line) &&
            (/^\s*\+-/.test(all[i-1]||"") || /^\s*\+-/.test(all[i+1]||"")))
        ).join("\n"));
      } catch {}
    }
  } else {
    layouts.push(asciiExtra(source,32),asciiExtra(source,14));
  }
  return [...new Set(layouts.map(normalizeArt).filter(Boolean))];
}
