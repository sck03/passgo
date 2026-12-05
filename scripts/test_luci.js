// Execute the actual LuCI modules with a bounded DOM/RPC harness.
const fs=require('node:fs');
const assert=require('node:assert/strict');
class Element {
  constructor(tag,attrs={},children=[]) {this.tagName=tag.toUpperCase();this.attrs=attrs;this.children=[];this.textContent='';this.value=attrs.value || '';this.disabled=false;this.checked=attrs.checked!=null;
    (Array.isArray(children)?children:[children]).forEach(child=>{if(child instanceof Element)this.appendChild(child);else if(child!=null)this.textContent+=String(child);});
    if(tag==='select'){const current=this.children.find(c=>c.attrs.selected!=null);this.value=(current||this.children[0]||{}).value;}}
  appendChild(child){child.parent=this;this.children.push(child);return child;}
  removeChild(child){this.children.splice(this.children.indexOf(child),1);}
  remove(){this.parent.removeChild(this);}
  get firstChild(){return this.children[0];}
}
const E=(tag,attrs,children)=>new Element(tag,attrs,children);
const calls=[];
let current={instance:'a'.repeat(32),generation:1,node_strategy:'Fallback',protocol_strategy:'URLTest',nodes:['one'],protocol_order:['Quota'],flows:[],events:[]};
const rpc={declare:({method,params=[]})=>(...args)=>{calls.push({method,params,args});return Promise.resolve(method==='status'?{core:current}:current);}};
const ui={addNotification:()=>{}};
const pg=new Function('rpc','ui','baseclass','E',fs.readFileSync('platforms/openwrt/resources/passgo.js','utf8'))(rpc,ui,{extend:x=>x},E);
for(const key of ['Manual','Fallback','URLTest','Auto','Selector']) {
  const select=pg.select(['manual','fallback','urltest','auto'].map(x=>[x,x]),pg.strategyKey(key));
  assert.equal(select.children.filter(c=>c.attrs.selected!=null).length,1,key);
}
function walk(node,match){if(match(node))return node;for(const c of node.children){const result=walk(c,match);if(result)return result;}}
(async()=>{
  const view={extend:x=>x};const poll={add:fn=>poll.tick=fn};
  const proxies=new Function('view','pg','E',fs.readFileSync('platforms/openwrt/resources/view/passgo/proxies.js','utf8'))(view,pg,E);
  const page=proxies.render({core:current});
  const apply=walk(page,n=>n.tagName==='BUTTON' && n.textContent==='应用');
  current={...current,generation:2};
  await apply.attrs.click({currentTarget:apply});
  const mutation=calls.find(c=>c.method==='set');
  assert.equal(mutation.args.at(-1),'1','must submit displayed generation, not a refreshed revision');
  assert.equal(mutation.args.at(-2),'a'.repeat(32));
  global.document={hidden:false};
  const connections=new Function('view','poll','pg','E',fs.readFileSync('platforms/openwrt/resources/view/passgo/connections.js','utf8'))(view,poll,pg,E);
  const flow={id:1,node:'one',protocol:'quota',carrier:'h2',node_family:'ipv4',target_family:'unverified',application_upload_bytes:1,application_download_bytes:2};
  current={...current,flows:[flow]};const table=connections.render({core:current});
  const button=walk(table,n=>n.tagName==='BUTTON' && n.textContent==='关闭连接 1');
  current={...current,flows:[{...flow,application_upload_bytes:4}]};await poll.tick();
  assert.equal(walk(table,n=>n.tagName==='BUTTON' && n.textContent==='关闭连接 1'),button,'refresh must retain focused controls');
  current={...current,instance:'b'.repeat(32)};await poll.tick();
  assert.notEqual(walk(table,n=>n.tagName==='BUTTON' && n.textContent==='关闭连接 1'),button,'restart must discard old flow identity');
  for(const file of fs.readdirSync('platforms/openwrt/resources/view/passgo'))new Function(fs.readFileSync('platforms/openwrt/resources/view/passgo/'+file,'utf8'));
  console.log('LuCI mappings, observed revisions, stable rows, restart identities and syntax passed');
})().catch(error=>{console.error(error);process.exitCode=1;});
