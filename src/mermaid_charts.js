// Local chart layouts used by both the browser worker and the terminal.
const chartColors = ["#80baff","#58d6b2","#f8bd68","#c0a1ff","#fa8e9f","#61d1e8","#b1cf7e"];
function chartLabel(x,y,label,size=15,color="#edf3ff",anchor="start") {
  const safe = String(label).replaceAll("&","&amp;").replaceAll("<","&lt;").replaceAll(">","&gt;");
  return '<text x="'+x+'" y="'+y+'" font-size="'+size+'" fill="'+color+'" text-anchor="'+anchor+'">'+safe+'</text>';
}
function chartSvg(width,height,body) {
  return '<svg xmlns="http://www.w3.org/2000/svg" width="'+width+'" height="'+height+'" viewBox="0 0 '+width+' '+height+'" font-family="sans-serif"><rect width="100%" height="100%" fill="#111827"/>'+body+'</svg>';
}

function pieChart(lines, compact=false) {
  let title = "", total = 0;
  const slices = [];
  for (const line of lines) {
    if (!line || /^showData$/i.test(line)) continue;
    if (/^title\s/i.test(line)) {
      title = line.slice(6).trim();
      continue;
    }
    const match = line.match(/^"([^"]+)"\s*:\s*(\d+(?:\.\d+)?)\s*;?$/);
    if (!match) return {};
    const value = Number(match[2]);
    slices.push({label:match[1],value});
    total += value;
  }
  if (!total || !Number.isFinite(total)) return {};
  const nameWidth = Math.max(...slices.map(s=>s.label.length));
  const width = Math.max(640, 500 + nameWidth*10, 52+title.length*14);
  const height = Math.max(328,90+34*slices.length);
  const cy = height/2+17;
  const text = title ? [title] : [];
  let body = chartLabel(24,34,title,21);
  let angle = -Math.PI/2;
  for (const [i,{label,value}] of slices.entries()) {
    const ratio = value/total, next = angle + ratio*2*Math.PI;
    const percent = Number((ratio*100).toFixed(1))+"%";
    const color = chartColors[i%chartColors.length];
    const y = cy - 17*(slices.length-1) + i*34;
    const point = a => (158+118*Math.cos(a))+" "+(cy+118*Math.sin(a));
    if (ratio===1) body+='<circle cx="158" cy="'+cy+'" r="118" fill="'+color+'"/>';
    else if (ratio>0) body+='<path d="M158 '+cy+' L'+point(angle)+' A118 118 0 '+(ratio>.5?1:0)+' 1 '+point(next)+' Z" fill="'+color+'" stroke="#111827" stroke-width="2"/>';
    if (ratio>=.075) {
      const mid = (angle+next)/2;
      body+=chartLabel(158+80*Math.cos(mid),cy+80*Math.sin(mid)+5,percent,14,"#10192b","middle");
    }
    angle=next;
    body+='<circle cx="316" cy="'+y+'" r="6" fill="'+color+'"/>';
    body+=chartLabel(333,y+5,label,16)+chartLabel(width-105,y+5,value,15,"#b5c5df","end")+chartLabel(width-24,y+5,percent,16,color,"end");
    const scale=compact?14:24;
    const count=Math.round(scale*ratio);
    text.push((compact?label+"\n  ":label.padEnd(nameWidth)+"  ")+"█".repeat(count)+"░".repeat(scale-count)+"  "+percent.padStart(6)+"  "+value);
  }
  return {svg:chartSvg(width,height,body),text:text.join("\n")};
}

// Schedule in UTC days. A task may depend on the latest finish of several IDs.
function ganttChart(lines, compact=false) {
  const day=86400000;
  const date = value => {
    if (!/^\d{4}-\d{2}-\d{2}$/.test(value)) return NaN;
    const stamp=Date.parse(value+"T00:00:00Z");
    return Number.isFinite(stamp) && new Date(stamp).toISOString().startsWith(value) ? stamp/day : NaN;
  };
  const iso = n => new Date(n*day).toISOString().slice(0,10);
  let title="", section=0, previous, weekends=false, axis="%Y-%m-%d";
  const weekday = n => ((n+4)%7+7)%7;
  const workingDay = n => !weekends ? n : n+(weekday(n)===6?2:weekday(n)===0?1:0);
  // Finish dates are exclusive. Advance whole work weeks arithmetically.
  const advance = (start,count) => start+count+(weekends?2*Math.floor((weekday(start)-1+count)/5):0);
  const tick = n => {
    const d=new Date(n*day);
    const month="Jan Feb Mar Apr May Jun Jul Aug Sep Oct Nov Dec".split(" ")[d.getUTCMonth()];
    const values={Y:iso(n).slice(0,4),m:iso(n).slice(5,7),d:iso(n).slice(8),b:month};
    return axis.replace(/%([Ymdb])/g,(_,key)=>values[key]);
  };
  const rows=[], tasks=[], ids=new Map();
  for (const line of lines) {
    if (/^excludes\s+weekends$/i.test(line)) { weekends=true; continue; }
    if (/^axisFormat\s+/i.test(line)) {
      const format=line.slice(10).trim();
      if (/^(?:%[Ymdb]|[ .,/-])+$/.test(format) && format.length<=16) axis=format;
      continue;
    }
    if (!line || /^(?:dateFormat\s+YYYY-MM-DD|tickInterval\s+.*|todayMarker\s+.*)$/i.test(line)) continue;
    if (/^title\s/i.test(line)) { title=line.slice(6).trim(); continue; }
    if (/^section\s/i.test(line)) {
      rows.push({heading:line.slice(8).trim()});
      section++;
      continue;
    }
    if (/^(dateFormat|excludes|includes|weekend|weekday)\s/i.test(line)) return {};
    const colon=line.lastIndexOf(":");
    const label=(colon<0?line:line.slice(0,colon)).trim();
    const parts=colon<0?[]:line.slice(colon+1).split(",").map(s=>s.trim());
    const flags=[];
    while (/^(?:crit|done|active|milestone)$/i.test(parts[0])) flags.push(parts.shift().toLowerCase());
    const task={label,flags,section};
    rows.push(task);
    if (!parts.length || !parts.at(-1)) continue;
    const end=parts.pop();
    const id=parts.length && !/^(?:after\s|\d{4}-)/i.test(parts[0]) ? parts.shift() : undefined;
    if (parts.length>1 || (id && ids.has(id))) return {};
    const start=parts.shift();
    const duration=end.match(/^(\d+)(d|w)$/i);
    task.duration=duration ? Number(duration[1])*(duration[2].toLowerCase()==="w"?7:1) : undefined;
    task.stop=duration ? undefined : date(end);
    if (!start) task.dependencies=previous?[previous]:[];
    else if (/^after\s/i.test(start)) task.dependencies=start.split(/\s+/).slice(1);
    else task.start=date(start);
    if (id) ids.set(id,task);
    tasks.push(task);
    previous=task;
  }
  for (let pass=0;pass<tasks.length;pass++) {
    let progress=false;
    for (const task of tasks) {
      if (task.finish!==undefined) continue;
      if (task.dependencies) {
        const deps=task.dependencies.map(ref=>typeof ref==="string"?ids.get(ref):ref);
        if (!deps.length || deps.some(dep=>dep?.finish===undefined)) continue;
        task.start=Math.max(...deps.map(dep=>dep.finish));
      }
      task.start=workingDay(task.start);
      task.finish=task.stop ?? advance(task.start,task.duration);
      if (!Number.isFinite(task.start) || !Number.isFinite(task.finish) || task.finish<task.start || task.finish>2932896) return {};
      progress=true;
    }
    if (!progress) break;
  }
  if (!tasks.length || tasks.some(task=>task.finish===undefined)) return {};
  const first=Math.min(...tasks.map(t=>t.start)), last=Math.max(...tasks.map(t=>t.finish));
  const span=Math.max(last-first,1);
  const nameWidth=Math.max(...rows.map(t=>t.label?.length||0));
  const left=Math.max(150,44+nameWidth*10), plot=540, height=94+rows.length*32;
  const width=Math.max(left+plot+32,title.length*14+52);
  const x = t=>left+plot*(t-first)/span;
  const text=title?[title]:[];
  text.push((compact?"":" ".repeat(nameWidth+2))+tick(first)+(compact?" --> ":" ────────► ")+tick(last));
  if (weekends) text.push("Mon–Fri · weekends excluded");
  let body=chartLabel(22,31,title,21);
  if (weekends) {
    body+=chartLabel(width-24,31,"Mon–Fri",13,"#afc0da","end");
    if (span<=365) {
      for (let d=first;d<last;d++) {
        if ([0,6].includes(weekday(d))) body+='<rect x="'+x(d)+'" y="68" width="'+(plot/span)+'" height="'+(height-84)+'" fill="#222e43"/>';
      }
    }
  }
  const ticks=Math.min(5,span);
  for (let i=0;i<=ticks;i++) {
    const t=first+Math.round(i*span/ticks);
    const pos=x(t);
    body+='<path d="M'+pos+' 68 V'+(height-16)+'" stroke="#304058"/>';
    body+=chartLabel(pos,59,tick(t),13,"#afc0da",i===0?"start":i===ticks?"end":"middle");
  }
  for (const [i,row] of rows.entries()) {
    const y=88+32*i;
    if (row.heading) {
      text.push(row.heading);
      body+=chartLabel(22,y+5,row.heading,16,"#9cc5ff");
      continue;
    }
    const label=row.label.padEnd(nameWidth)+"  ";
    body+=chartLabel(30,y+5,row.label,15);
    if (row.finish===undefined) {
      text.push(label+"Unscheduled");
      body+=chartLabel(left+6,y+5,"Unscheduled",14,"#acbad0");
      continue;
    }
    const status=row.flags.includes("crit")?"crit":row.flags.includes("done")?"done":row.flags.includes("active")?"active":"";
    const color=({crit:"#fa8e9f",done:"#58d6b2",active:"#f8bd68"})[status] || "#80baff";
    if (status) body+=chartLabel(12,y+5,({crit:"!",done:"✓",active:"▶"})[status],14,color);
    const milestone=row.flags.includes("milestone") || row.start===row.finish;
    const a=milestone?x((row.start+row.finish)/2):x(row.start), b=x(row.finish);
    const duration=(row.duration ?? row.finish-row.start)+"d";
    if (milestone) {
      body+='<path d="M'+a+' '+(y-9)+' l9 9 -9 9 -9 -9 Z" fill="'+color+'"/>';
      body+=chartLabel(a+(a>left+plot/2?-14:14),y+5,tick(row.start),13,color,a>left+plot/2?"end":"start");
    }
    else {
      body+='<rect x="'+a+'" y="'+(y-10)+'" width="'+Math.max(b-a,2)+'" height="20" rx="5" fill="'+color+'"/>';
      if (b-a>42) body+=chartLabel((a+b)/2,y+5,duration,13,"#111827","middle");
    }
    const scale=compact?18:30;
    const startCol=Math.round(scale*(a-left)/plot);
    const length=Math.max(1,Math.round(scale*(b-left)/plot)-startCol);
    const bar=" ".repeat(startCol)+(milestone?"◆":"█".repeat(length));
    text.push((compact?row.label+"\n  ":label)+bar.padEnd(scale+1)+" "+(milestone?iso(row.start):duration+(status?" "+status:"")));
  }
  return {svg:chartSvg(width,height,body),text:text.join("\n")};
}
