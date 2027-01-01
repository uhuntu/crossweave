// The snapshot interns identical cited bullets. Index sources once, then expand
// only the visible neighborhood instead of constructing every possible edge.
function createMemoryGraph() {
  const svg = $('mem-svg'), query = $('mem-query'), project = $('mem-project');
  const kindName = { entity: '实体', concept: '概念' };
  const shape = n => n.kind === 'entity' ? '●' : '◆';
  const name = n => n.kind + '/' + n.title;
  const button = (text, cls, click) => {
    const b = el('button', cls, text);
    b.type = 'button';
    b.onclick = click;
    return b;
  };
  const vector = (tag, attrs) => {
    const part = document.createElementNS('http://www.w3.org/2000/svg', tag);
    for (const [key, v] of Object.entries(attrs)) part.setAttribute(key, v);
    return part;
  };
  let snapshot = {nodes: [], facts: []}, nodes = [], sources = new Map();
  let root, selected, kind = '', revision = 0, visible = [], edges = [];
  let rings;
  let layer, zoom = 1, panX = 0, panY = 0, drag;
  function neighbors(node) {
    const counts = new Map();
    for (const source of node.sources) {
      for (const other of sources.get(source)) {
        if (node === other) continue;
        if (!counts.has(other)) counts.set(other, []);
        counts.get(other).push(source);
      }
    }
    return [...counts].map(([to, notes]) => ({
      from: node, to, notes, shared: to.ids.filter(id => node.ids.includes(id)),
    })).sort((a,b) => b.shared.length - a.shared.length || b.notes.length - a.notes.length || a.to.id - b.to.id);
  }

  function rebuild() {
    const prior = root && name(root);
    sources = new Map();
    nodes = [];
    for (const data of snapshot.nodes) {
      const ids = data.facts.filter(id => !project.value ||
        snapshot.facts[id].sources.some(s => s.startsWith(project.value + '/')));
      if (!ids.length) continue;
      const refs = new Set(ids.flatMap(id => snapshot.facts[id].sources)
        .filter(s => !project.value || s.startsWith(project.value + '/')));
      const node = {...data, id: nodes.length, ids, sources: refs};
      nodes.push(node);
      for (const ref of refs) {
        if (!sources.has(ref)) sources.set(ref, []);
        sources.get(ref).push(node);
      }
    }
    for (const node of nodes) {
      node.weight = [...node.sources].reduce((n,s) => n + sources.get(s).length - 1, 0);
      node.search = [node.title, ...node.sources, ...node.ids.map(i => snapshot.facts[i].text)].join(' ').toLowerCase();
    }
    nodes.sort((a,b) => b.weight - a.weight || b.ids.length - a.ids.length || a.title.localeCompare(b.title));
    const entities = nodes.filter(n => n.kind === 'entity').length;
    $('mem-summary').textContent = entities + ' 个实体  ·  ' + (nodes.length - entities) + ' 个概念  ·  ' + sources.size + ' 份来源';
    focus(nodes.find(n => name(n) === prior) || nodes[0]);
  }

  function directory() {
    const q = query.value.trim().toLowerCase();
    const filtered = nodes.filter(n => (!kind || n.kind === kind) && n.search.includes(q));
    if (q) filtered.sort((a,b) => Number(b.title.toLowerCase().includes(q)) - Number(a.title.toLowerCase().includes(q)));
    const list = $('mem-list');
    list.replaceChildren();
    if (!filtered.length) list.append(el('p','list-empty', nodes.length ? '未找到匹配节点' : '暂无节点'));
    for (const node of filtered) {
      const b = button('', 'mem-item', () => focus(node));
      b.setAttribute('aria-pressed', String(root === node));
      b.append(el('span',node.kind,shape(node)),el('span','mem-label',node.title),el('small','',node.ids.length + ' 条'));
      list.append(b);
    }
    return filtered;
  }

  function focus(node) {
    root = selected = node;
    directory();
    const message = $('mem-message');
    message.hidden = !!node;
    svg.replaceChildren();
    $('mem-detail').replaceChildren();
    if (!node) {
      message.replaceChildren(el('h2','','还没有记忆节点'),el('p','','先生成项目概览，再提取实体和概念。'),
        el('code','','cw wiki --project'),el('code','','cw memory ingest'),button('刷新图谱','',load));
      $('mem-visible').textContent = '';
      return;
    }
    const first = neighbors(root);
    const inner = first.slice(0,10).map(h => h.to);
    const seen = new Set([root, ...first.map(h => h.to)]);
    const outer = [];
    if ($('mem-depth').value === '2') {
      const groups = inner.map(n => neighbors(n).map(h => h.to).filter(n => !seen.has(n)));
      // Interleave branches so that a single hub cannot take every second-hop slot.
      for (let i=0; outer.length<14 && groups.some(g => i<g.length); i++) {
        groups.forEach((g,j) => {
          if (g[i] && !seen.has(g[i]) && outer.length<14) {
            seen.add(g[i]);
            outer.push({node:g[i],branch:j});
          }
        });
      }
      outer.sort((a,b) => a.branch-b.branch);
    }
    visible = [root,...inner,...outer.map(o => o.node)];
    const shown = new Set(visible);
    edges = visible.flatMap(n => neighbors(n).filter(h => shown.has(h.to) && h.to.id > n.id));
    $('mem-visible').textContent = visible.length + ' 个节点 · ' + edges.length + ' 条关联' +
      (first.length > inner.length ? ' · 仅显示前 10 个直接关联' : '');
    rings = [inner, outer];
    draw(inner,outer);
    details(node);
  }

  function draw(inner,outer) {
    const width = Math.max(380,svg.clientWidth), height = Math.max(340,svg.clientHeight);
    const ratio = Math.max(0.55,Math.min(1.9,width/height));
    const h = Math.max(560, 690/ratio), w = h*ratio;
    svg.setAttribute('viewBox',[-w/2,-h/2,w,h].join(' '));
    layer = vector('g',{});
    svg.replaceChildren(layer);
    root.x = root.y = 0;
    function ring(items,rx,ry,offset) {
      if (!items.length) return;
      layer.append(vector('ellipse',{cx:0,cy:0,rx,ry,class:'mem-orbit'}));
      items.forEach((n,i) => {
        const angle = offset + Math.PI*2*i/items.length;
        n.x = rx*Math.cos(angle);
        n.y = ry*Math.sin(angle);
      });
    }
    const angle = inner.length === 1 ? 0 : -Math.PI/2 + Math.PI/inner.length;
    ring(inner,w*(outer.length ? .235 : .305),h*(outer.length ? .22 : .305),angle);
    ring(outer.map(o => o.node),w*.395,h*.39,angle);
    for (const edge of edges) {
      const {from:a,to:b,shared,notes} = edge;
      const line = vector('line',{x1:a.x,y1:a.y,x2:b.x,y2:b.y,
        class:'mem-edge' + (shared.length ? ' same' : ''),'stroke-width':Math.min(4,1.3+notes.length*.45)});
      const hint = vector('title',{});
      hint.textContent = a.title + ' ↔ ' + b.title + ' · ' + notes.join('、');
      line.append(hint);
      line.onclick = () => inspectEdge(edge);
      edge.line = line;
      layer.append(line);
    }
    for (const n of visible) {
      const r = n === root ? 31 : inner.includes(n) ? 18 : 12;
      const g = vector('g',{class:'mem-node '+n.kind,transform:'translate('+n.x+' '+n.y+')',role:'button',tabindex:0,'aria-label':kindName[n.kind]+' '+n.title});
      const hint = vector('title',{});
      hint.textContent = n.title+' · '+n.ids.length+' 条事实';
      const icon = n.kind === 'entity' ? vector('circle',{r}) :
        vector('path',{d:'M0 '+(-r*1.17)+' L'+(r*1.17)+' 0 L0 '+(r*1.17)+' L'+(-r*1.17)+' 0Z'});
      const title = vector('text',{y:r+23,'text-anchor':'middle','font-size':n===root?18:14});
      title.textContent = [...n.title].length>13 ? [...n.title].slice(0,12).join('')+'…' : n.title;
      const count = vector('text',{'text-anchor':'middle',y:5,class:'mem-number','font-size':n===root?20:12});
      count.textContent = n.ids.length;
      g.append(hint,vector('circle',{class:'mem-halo',r:r+7}),icon,count,title);
      g.onclick = () => details(n);
      g.ondblclick = () => focus(n);
      g.onkeydown = e => {
        if (e.key === 'Enter' || e.key === ' ') {e.preventDefault();details(n);}
      };
      layer.append(g);
      n.group = g;
    }
    reset();
    highlight();
  }

  function highlight() {
    for (const edge of edges) edge.line.classList.toggle('hot',edge.from===selected || edge.to===selected);
    for (const n of visible) n.group.setAttribute('aria-pressed',String(n===selected));
  }

  function inspectEdge(edge) {
    const {from, to, shared, notes} = edge;
    const panel = $('mem-detail');
    selected = null;
    highlight();
    edge.line.classList.add('hot');
    panel.replaceChildren(el('div','eyebrow','SHARED EVIDENCE'),
      el('h2','',from.title + ' ↔ ' + to.title),
      el('p','mem-meta',shared.length + ' 条共同事实 · ' + notes.length + ' 份共同来源'));
    for (const node of [from,to]) {
      panel.append(button(shape(node)+'  '+node.title, 'mem-neighbor',()=>details(node)));
    }
    if (shared.length) {
      panel.append(el('h3','','共同事实'));
      for (const id of shared) panel.append(el('p','mem-fact',snapshot.facts[id].text));
    }
    panel.append(el('h3','','共同来源'));
    for (const ref of notes) panel.append(el('code','mem-source',ref+'.md'));
    panel.scrollTop = 0;
  }

  function details(n) {
    selected = n;
    highlight();
    const panel = $('mem-detail');
    const links = neighbors(n);
    panel.replaceChildren(el('div',n.kind,shape(n)+'  '+kindName[n.kind]),el('h2','',n.title),
      el('p','mem-meta',n.ids.length+' 条事实 · '+n.sources.size+' 份来源 · '+links.length+' 个关联'));
    if (n!==root) panel.append(button('以此节点为中心','mem-primary',()=>focus(n)));
    if (links.length) {
      panel.append(el('h3','','相邻节点'));
      const box = el('div','mem-neighbors');
      for (const link of links) {
        const b = button('', 'mem-neighbor', () => focus(link.to));
        b.append(el('span',link.to.kind,shape(link.to)),el('span','mem-label',link.to.title),
          el('small','',link.shared.length ? link.shared.length+' 条共同事实' : link.notes.length+' 份共同来源'));
        b.title = link.notes.join('、');
        box.append(b);
      }
      panel.append(box);
    }
    panel.append(el('h3','','事实与来源'));
    const common = n===root ? new Set() : root.sources;
    const facts = n.ids.map(i => snapshot.facts[i]);
    facts.sort((a,b)=>Number(b.sources.some(s=>common.has(s))) - Number(a.sources.some(s=>common.has(s))));
    for (const fact of facts) {
      const item=el('article','mem-fact');
      item.append(el('small','',fact.section),el('p','',fact.text));
      for (const ref of fact.sources) {
        if (project.value && !ref.startsWith(project.value+'/')) continue;
        const code=el('code',common.has(ref)?'mem-shared':'',(common.has(ref)?'共同来源 · ':'')+ref+'.md');
        item.append(code);
      }
      panel.append(item);
    }
    panel.scrollTop=0;
  }

  function transform() {
    if (layer) layer.setAttribute('transform','translate('+panX+' '+panY+') scale('+zoom+')');
  }
  function reset() {panX=panY=0;zoom=1;transform();}
  function scale(factor,x=0,y=0) {
    const next=Math.max(.45,Math.min(4,zoom*factor));
    panX=x-(x-panX)*next/zoom; panY=y-(y-panY)*next/zoom;
    zoom=next;transform();
  }
  function point(e) {return new DOMPoint(e.clientX,e.clientY).matrixTransform(svg.getScreenCTM().inverse());}
  svg.onwheel=e=>{e.preventDefault();const p=point(e);scale(e.deltaY<0?1.15:1/1.15,p.x,p.y);};
  svg.onpointerdown=e=>{
    if (e.target.closest('.mem-node,.mem-edge')) return;
    svg.setPointerCapture(e.pointerId);
    drag=point(e);
  };
  svg.onpointermove=e=>{
    if (!drag) return;
    const p=point(e);panX+=p.x-drag.x;panY+=p.y-drag.y;drag=p;transform();
  };
  svg.onlostpointercapture=()=>{drag=null;};
  new ResizeObserver(() => {
    if (root && rings && svg.clientWidth && selected) draw(...rings);
  }).observe(svg);
  $('mem-minus').onclick=()=>scale(.8);
  $('mem-plus').onclick=()=>scale(1.25);
  $('mem-fit').onclick=reset;
  $('mem-depth').onchange=()=>focus(root);
  project.onchange=rebuild;
  $('mem-refresh').onclick=load;
  query.oninput=()=>{directory();$('mem-list').scrollTop=0;};
  query.onkeydown=e=>{if(e.key==='Enter'){const first=directory()[0];if(first)focus(first);}};
  for (const b of $('mem-filters').children) b.onclick=()=>{
    kind=b.dataset.kind;
    for(const chip of $('mem-filters').children) chip.setAttribute('aria-pressed',String(b===chip));
    directory();
  };
  async function load() {
    const version=++revision;
    $('mem-summary').textContent='正在读取本地记忆…';
    $('mem-refresh').disabled=true;
    try {
      const data=await api('/api/memory/graph');
      if(version!==revision)return;
      snapshot=data;
      const old=project.value;
      const names=new Set(data.facts.flatMap(f=>f.sources.map(s=>s.split('/')[0])));
      project.replaceChildren(new Option('全部项目',''),...[...names].sort().map(s=>new Option(s,s)));
      if(names.has(old))project.value=old;
      rebuild();
    } catch(e) {
      if(version!==revision)return;
      $('mem-summary').textContent='刷新失败';
      const message=$('mem-message');
      message.hidden=false;
      message.replaceChildren(el('p','',e.message),button('重试','',load));
    } finally {
      if (version===revision) $('mem-refresh').disabled=false;
    }
  }
  return {load};
}
