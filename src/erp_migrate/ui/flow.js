// Only aggregate receipts enter the scene. Geometry stays local to the open page.
const canvas = (() => {
 const view=$('viewport'), scene=$('scene'), nodes=$('nodes'), wires=$('wires');
 const families=[
   ['Finance','chart',/account|journal|invoice|payment|opening_entr|opening_line|allocation/],
   ['Sales & CRM','users',/crm|sale|customer|partner|supplier|^contacts$/],
   ['People','users',/^hr\.|payroll|employee|department|jobs/],
   ['Communications','mail',/mailing|mail\.|inbox|outbox/],
   ['Supply chain','branch',/stock|trade|purchase|physical|catalog|unit|variant|transfer/],
   ['Documents','file',/attachment|document|file|evidence/],
   ['Other entities','grid',/.*/]
 ];
 const colors={source:'#70bcff',group:'#b5aaff',ok:'#59e3c2',arc:'#94abff',hold:'#ffbe6a'};
 let groups=[], selected=[], totals={}, geometry=[], edges=[], gesture=null;
 let vertical=false, scale=1,base=1,x=0,y=0,ignoreClick=false, lastCompany;
 const hint=$('hint').textContent;
 function highlight(n){
   const parts=[];
   for(const e of edges){
     const active=!n||e.a===n||e.b===n;
     for(const line of [e.wire,e.dot])line.classList.toggle('muted',!active);
     if(e.a===n&&n.kind==='group')parts.push(fmt(e.count)+' '+labels[e.b.kind].toLowerCase());
   }
   $('hint').textContent=parts.length?parts.join('  ·  '):hint;
 }
 const isExpanded=()=>$('studio').classList.contains('expanded');
 function inspect(group){
   const panel=dialog('Flow details');
   panel.append(tag('h2',group.label),tag('p',fmt(group.count)+' records · '+fmt(group.rows.length)+' entities'));
   const sorted=[...group.rows].sort((a,b)=>b.values.hold-a.values.hold||b.count-a.count);
   for(const r of sorted){
     const item=tag('button',null,'edge flow-item'), text=tag('span',title(r.entity));
     text.append(tag('small',companyName(r.company)+' · '+fmt(r.count)+' records'));
     item.append(text,tag('b',r.values.hold?fmt(r.values.hold)+' to review':labels[r.phase],'chip '+r.phase));
     item.onclick=()=>details(r);
     panel.append(item);
   }
 }
 function place(n){
   n.el.style.left=n.x+'px';n.el.style.top=n.y+'px';
 }
 function node(kind,label,amount,glyph,rect,run){
   const [left,top,width,height]=rect;
   const el=tag('button',null,'node '+(kind==='group'||kind==='source'?kind:'endnode'));
   el.style.setProperty('--tint',colors[kind]);
   el.style.width=width+'px';el.style.height=height+'px';
   const tile=tag('span',null,'tile'),meta=tag('span',null,'meta');
   tile.append(icon(glyph));
   if(kind==='group')meta.append(tag('b',label),tag('span',fmt(amount)+' records'));
   else meta.append(tag('span',label),tag('b',fmt(amount)));
   el.append(tile,meta);
   if(kind!=='source')el.append(tag('i',null,'port in'));
   if(kind==='group'||kind==='source')el.append(tag('i',null,'port out'));
   el.disabled=!amount;
   el.onclick=event=>{if(!event.detail||!ignoreClick)run()};
   const n={el,kind,x:left,y:top,w:width,h:height};
   el.onpointerenter=el.onfocus=()=>highlight(n);
   el.onpointerleave=el.onblur=()=>highlight(null);
   place(n);nodes.append(el);geometry.push(n);
   return n;
 }
 function draw(edge){
   const {a,b,wire,dot}=edge;
   let d;
   if(!vertical){
     const ax=a.x+a.w,ay=a.y+a.h/2,bx=b.x,by=b.y+b.h/2,mx=(ax+bx)/2;
     d='M'+ax+' '+ay+' C'+[mx,ay,mx,by,bx,by].join(' ');
   }else if(a.kind==='source'){
     const ax=a.x+a.w/2,ay=a.y+a.h,bx=b.x+(b.left?b.w:0),by=b.y+b.h/2;
     const lane=ax+(b.left?-2:2);
     d='M'+ax+' '+ay+' Q'+[lane,ay+5,lane,ay+15].join(' ')+' V'+(by-9)+' Q'+[lane,by,bx,by].join(' ');
   }else{
     const ax=a.x+(a.left?0:a.w),ay=a.y+a.h/2,bx=b.x+b.w/2,by=b.y;
     const lane=ax+(a.left?-1:1)*(6+Object.keys(labels).indexOf(b.kind)*3);
     d='M'+ax+' '+ay+' Q'+[lane,ay,lane,ay+10].join(' ')+' V'+(by-55)+' C'+[lane,by-20,bx,by-44,bx,by].join(' ');
   }
   wire.setAttribute('d',d);dot.setAttribute('d',d);
 }
 function connect(a,b,count){
   if(!count)return;
   const color=colors[b.kind==='group'?'source':b.kind];
   const path=cls=>svg('path',{class:cls,stroke:color,pathLength:100});
   const wire=path('wire'),dot=path('spark');
   dot.style.animationDelay=-edges.length*.71+'s';
   const desc=svg('title');desc.textContent=fmt(count)+' records';wire.append(desc);
   const edge={a,b,wire,dot};edge.count=count;edges.push(edge);wires.append(wire,dot);draw(edge);
 }
 function transform(){
   scene.style.transform='translate('+x+'px,'+y+'px) scale('+scale+')';
   view.style.backgroundPosition=x+'px '+y+'px';
   view.style.backgroundSize=18*scale+'px '+18*scale+'px';
   $('zoom').textContent=Math.round(scale/base*100)+'%';
 }
 function zoom(factor,cx=view.clientWidth/2,cy=view.clientHeight/2){
   const next=Math.min(base*3,Math.max(base*.5,scale*factor));
   x=cx-(cx-x)*next/scale;y=cy-(cy-y)*next/scale;
   scale=next;transform();
 }
 function fit(){
   const left=Math.min(...geometry.map(n=>n.x)),top=Math.min(...geometry.map(n=>n.y))-(vertical?0:30);
   const w=Math.max(...geometry.map(n=>n.x+n.w))-left,h=Math.max(...geometry.map(n=>n.y+n.h))-top;
   const margin=vertical?18:52;
   base=scale=Math.min((view.clientWidth-margin)/w,(view.clientHeight-28)/h,isExpanded()?1.6:1.14);
   x=(view.clientWidth-w*scale)/2-left*scale;y=(view.clientHeight-h*scale)/2-top*scale;
   transform();
 }
 function layout(){
   if(!view.clientWidth||!selected.length)return;
   highlight(null);nodes.replaceChildren();wires.replaceChildren();geometry=[];edges=[];gesture=null;
   vertical=view.clientWidth<680;
   scene.classList.toggle('vertical',vertical);
   const n=groups.length;
   const maxY=vertical?238+Math.ceil(n/2)*79:Math.max(289,n*79);
   view.style.height=(vertical?Math.round(maxY*Math.min(1.12,(view.clientWidth-18)/350))+36:maxY+66)+'px';
   if(!vertical){
     for(const [label,center] of [['Source',100],['Modules',455],['Outcomes',812]]){
       const heading=tag('span',label,'overline');
       heading.style.cssText='left:'+(center-100)+'px;top:-25px;width:200px';nodes.append(heading);
     }
   }
   const total=sum(totals);
   const origin=node('source',data.source,total,'database',
     vertical?[83,0,184,70]:[0,(maxY-84)/2,200,84],
     ()=>inspect({label:data.source,count:total,rows:selected}));
   const middle=groups.map((g,i)=>{
     const mobileX=i%2?187:13;
     const module=node('group',g.label,g.count,g.icon,
       vertical?[mobileX,124+Math.floor(i/2)*79,150,63]:[338,(maxY-79*n)/2+79*i+7,234,65],
       ()=>inspect(g));
     module.left=i%2===0;
     module.el.classList.add(module.left?'left':'right');
     return module;
   });
   const ends=Object.keys(labels).map((k,i)=>node(k,labels[k],totals[k],['check','archive','alert'][i],
     vertical?[i*119,maxY-70,112,70]:[708,(maxY-282)/2+94*i+10,208,74],
     ()=>{if(isExpanded())expand();filter(k);$('ledger').scrollIntoView({block:'nearest'})}));
   middle.forEach((m,i)=>{
     connect(origin,m,groups[i].count);
     Object.keys(labels).forEach((k,j)=>connect(m,ends[j],groups[i].values[k]));
   });
   fit();
 }
 function update(subset,t){
   if(lastCompany===$('company').value)return;
   lastCompany=$('company').value;
   totals=t;selected=subset;
   const map=new Map();
   for(const r of selected){
     const [label,glyph]=families.find(([, ,re])=>re.test(r.entity));
     const g=map.get(label)||{label,icon:glyph,count:0,rows:[],values:{ok:0,arc:0,hold:0}};
     g.count+=r.count;g.rows.push(r);
     for(const k of Object.keys(t))g.values[k]+=r.values[k];
     map.set(label,g);
   }
   groups=[...map.values()].sort((a,b)=>b.values.ok-a.values.ok||b.values.arc-a.values.arc);
   $('mapView').disabled=!subset.length;
   if(!subset.length)switchView(false);
   else layout();
 }
 function switchView(map){
   $('summary').hidden=map;$('studio').hidden=!map;
   $('mapView').setAttribute('aria-pressed',String(map));
   $('summaryView').setAttribute('aria-pressed',String(!map));
   if(map)layout();
 }
 function expand(){
   const open=$('studio').classList.toggle('expanded');
   $('expand').setAttribute('aria-pressed',String(open));
   $('expand').title=open?'Exit canvas':'Expand canvas';
   $('expand').setAttribute('aria-label',$('expand').title);
   for(const part of document.querySelectorAll('aside, .top, .heading, #pipeline .above, .note, .stack > section:last-child'))part.inert=open;
   layout();$('expand').focus({preventScroll:true});
 }
 view.onpointerdown=e=>{
   if(e.button!==0||!e.isPrimary)return;
   const el=e.target.closest('.node')||view;
   const n=geometry.find(item=>item.el===el);
   gesture={id:e.pointerId,n,el,sx:e.clientX,sy:e.clientY,ox:n?n.x:x,oy:n?n.y:y};
   ignoreClick=false;el.setPointerCapture(e.pointerId);
 };
 view.onpointermove=e=>{
   const g=gesture;if(!g||g.id!==e.pointerId)return;
   const dx=e.clientX-g.sx,dy=e.clientY-g.sy;
   if(!ignoreClick&&Math.hypot(dx,dy)<4)return;
   ignoreClick=true;view.classList.add('dragging');
   if(g.n){
     g.el.classList.add('moving');g.n.x=g.ox+dx/scale;g.n.y=g.oy+dy/scale;
     place(g.n);for(const edge of edges)if(edge.a===g.n||edge.b===g.n)draw(edge);
   }else{x=g.ox+dx;y=g.oy+dy;transform()}
 };
 view.onlostpointercapture=e=>{
   if(gesture?.id!==e.pointerId)return;
   const {n,ox,oy}=gesture;
   if(n){
     const overlap=geometry.filter(b=>b!==n&&n.x<b.x+b.w&&n.y<b.y+b.h&&n.x+n.w>b.x&&n.y+n.h>b.y);
     // Swap peers of the same size, otherwise keep both controls accessible.
     if(overlap.length){
       const peer=overlap[0];
       if(!vertical&&overlap.length===1&&peer.kind===n.kind){
         n.x=peer.x;n.y=peer.y;peer.x=ox;peer.y=oy;place(peer);
       }else{n.x=ox;n.y=oy}
       place(n);edges.forEach(draw);
     }
   }
   gesture.el.classList.remove('moving');gesture=null;view.classList.remove('dragging');
 };
 view.addEventListener('wheel',e=>{
   if(!e.ctrlKey&&!e.metaKey)return;
   e.preventDefault();
   const rect=view.getBoundingClientRect();
   zoom(Math.exp(-e.deltaY*.003),e.clientX-rect.left,e.clientY-rect.top);
 },{passive:false});
 view.onkeydown=e=>{
   const move={ArrowLeft:[32,0],ArrowRight:[-32,0],ArrowUp:[0,32],ArrowDown:[0,-32]}[e.key];
   if(move){x+=move[0];y+=move[1];transform()}
   else if(e.key==='+'||e.key==='=')zoom(1.2);
   else if(e.key==='-')zoom(1/1.2);
   else if(e.key==='0')fit();
   else return;
   e.preventDefault();
 };
 document.addEventListener('keydown',e=>{if(e.key==='Escape'&&isExpanded()&&!$('reader').open)expand()});
 $('zoomIn').onclick=()=>zoom(1.2);$('zoomOut').onclick=()=>zoom(1/1.2);
 $('fit').onclick=fit;$('zoom').onclick=layout;$('expand').onclick=expand;
 $('mapView').onclick=()=>switchView(true);$('summaryView').onclick=()=>switchView(false);
 let width;
 new ResizeObserver(()=>{if(view.clientWidth!==width){width=view.clientWidth;layout()}}).observe(view);
 return {update};
})();
