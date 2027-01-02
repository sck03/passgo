// Execute the actual LuCI modules with a bounded DOM/RPC harness.
const fs=require('node:fs');
const assert=require('node:assert/strict');
class Element {
  constructor(tag,attrs={},children=[]) {this.tagName=tag.toUpperCase();this.attrs=attrs;this.children=[];this.textContent='';this.value=attrs.value || '';this.disabled=false;this.checked=attrs.checked!=null;
    (Array.isArray(children)?children:[children]).forEach(child=>{if(child instanceof Element)this.appendChild(child);else if(child!=null)this.textContent+=String(child);});
    if(tag==='select'){const current=this.children.find(c=>c.attrs.selected!=null);this.value=(current||this.children[0]||{}).value;}if(tag==='textarea')this.value=this.textContent;}
  appendChild(child){child.parent=this;this.children.push(child);return child;}
  setAttribute(name,value){this.attrs[name]=String(value);this[name]=String(value);}
  removeChild(child){this.children.splice(this.children.indexOf(child),1);child.parent=null;}
  replaceChildren(...nodes){this.children=[];nodes.forEach(n=>this.appendChild(n));}
  remove(){this.parent.removeChild(this);}
  contains(node){return node===this || this.children.some(child=>child.contains(node));}
  insertBefore(node,at){if(node.parent)node.remove();node.parent=this;this.children.splice(at?this.children.indexOf(at):this.children.length,0,node);}
  get firstChild(){return this.children[0];}
  get parentNode(){return this.parent;}
}
const E=(tag,attrs,children)=>new Element(tag,attrs,children);
const calls=[];
function schema(profile) {
  profile.fields=profile.fields.map(field=>({...field,section:field.key.split('.')[0],sensitive:field.input==='password',removable:field.boolean===true && field.key.endsWith('.enabled')}));
  return profile;
}
let current={instance:'a'.repeat(32),generation:1,network_generation:1,sequence:1,running:false,node_strategy:'fallback',protocol_strategy:'urltest',nodes:['one'],protocol_order:['quota'],protocol_catalog:['anchor','quota','folio','weave','mosaic'].map(key=>({key,label:key.toUpperCase(),selection:{enabled:key==='quota',selectable:key!=='weave',reason:key==='weave'?'PROTOCOL_PORTS_REQUIRED':null}})),flows:[],events:[]};
current.strategy_catalog=[['manual','手动选择'],['fallback','按顺序回退'],['urltest','延迟优选','请先配置 URLTest'],['auto','自动选择']].map(([key,label,unavailable])=>({key,label,unavailable}));
current.upload_rates=[{unit:'Mbps',value:'20',scale:125000},{unit:'KiB/s',value:'2441.40625',scale:1024}];
let failStatus=false;
function flowPageReply(core,args=[]) {return {health:{instance:core.instance,generation:core.generation,
    network_generation:core.network_generation,sequence:core.sequence,running:core.running,
    application_upload_bytes:core.application_upload_bytes ?? 0,application_download_bytes:core.application_download_bytes ?? 0,
    application_upload_rate:core.application_upload_rate ?? null,application_download_rate:core.application_download_rate ?? null,
    active_flows:core.flows_total ?? core.flows?.length ?? 0},
  flows:core.flows || [],after:args[0]==null || args[0]===''?null:Number(args[0]),next:core.flows_next ?? null};}
const rpc={declare:({method,params=[]})=>(...args)=>{calls.push({method,params,args});const read=['summary','status','dashboard'].includes(method);if(read&&failStatus)return Promise.reject(new Error('offline'));return Promise.resolve(method==='flow_page'?flowPageReply(current,args):read?{core:current}:current);}};
const ui={addNotification:()=>{}};
global.poll={add() {}};
const pg=new Function('rpc','ui','baseclass','E',fs.readFileSync('platforms/openwrt/resources/passgo.js','utf8'))(rpc,ui,{extend:x=>x},E);
const styleLinks=[];
global.L={resource:path=>'/luci-static/resources/'+path,url:(...paths)=>'/cgi-bin/luci/'+paths.join('/')};
global.document={hidden:false,head:{appendChild:link=>styleLinks.push(link)},createElement:tag=>new Element(tag),getElementById:id=>styleLinks.find(link=>link.id===id)};
for(const key of ['manual','fallback','urltest','auto']) {
  const select=pg.select(['manual','fallback','urltest','auto'].map(x=>[x,x]),pg.strategyKey(key));
  assert.equal(select.children.filter(c=>c.attrs.selected!=null).length,1,key);
}
function walk(node,match){if(match(node))return node;for(const c of node.children){const result=walk(c,match);if(result)return result;}}
(async()=>{
  const view={extend:x=>x};const poll={add:fn=>poll.tick=fn};
  const logs=new Function('view','poll','pg','E',fs.readFileSync('platforms/openwrt/resources/view/passgo/logs.js','utf8'))(view,poll,pg,E);
  const startupLogs=logs.render({core_log_available:false,management_text:
    '2026-12-29T02:01:40Z user.error passgo-supervisor: CORE_READY_TIMEOUT stage=core-ready supervisor_exit_status=1',
    startup_report:JSON.stringify({ok:false,code:'INTERFACE_NOT_FOUND',message:'LAN 接口不可用'})});
  const startupRows=walk(startupLogs,n=>n.tagName==='TBODY').children;
  assert.equal(startupRows.length,2,'management and preflight errors remain available without the core');
  assert.equal(startupRows[0].children[3].textContent,'LAN 接口不可用');
  assert.match(startupRows[1].children[3].textContent,/60 秒内就绪.*等待核心与 TUN 就绪.*退出码：1/);
  assert.match(walk(startupLogs,n=>n.attrs.class==='pg-log-status').textContent,/核心日志暂不可读取/);
  const logPage=logs.render({text:[
    'Sun Dec 21 02:01:39 2026 daemon.err passgo[123]: PASSGO_EVENT warning OPEN_LIMIT kind=TCP route=PROXY rule=1 protocol=Anchor carrier=H3 stage=capacity last_event=7 last_flow=none occurrences=3',
    'Sun Dec 21 02:01:40 2026 daemon.info passgo[123]: PASSGO_EVENT error OPEN_TLS event=8 flow=none count=1',
    'Sun Dec 21 02:01:42 2026 user.notice passgo-supervisor: 核心与隧道已就绪，正在设置设备接管',
    'Sun Dec 21 02:01:43 2026 daemon.err passgo-core[123]: DNS_UNAVAILABLE',
    'Sun Dec 21 02:01:44 2026 daemon.crit passgo[456]: <script>alert(1)</script>',
    'Sun Dec 21 02:01:45 2026 daemon.err tailscaled[789]: LinkChange: major, passgo0',
    'Sun Dec 21 02:01:46 2026 user.notice luci: login on /services/passgo',
    'Sun Dec 21 02:01:47 2026 user.info passgo-helper: unrelated service',
    'malformed passgo[123]: not a syslog entry'
  ].join('\n')});
  const logRows=walk(logPage,n=>n.tagName==='TBODY').children;
  assert.equal(logRows.length,5,'only exact PassGo syslog tags reach the log table');
  assert.equal(logRows[0].children[1].children[0].attrs['data-level'],'error','critical syslog priorities remain errors');
  assert.equal(logRows[0].children[2].textContent,'程序');
  assert.equal(logRows[0].children[3].textContent,'<script>alert(1)</script>','log content remains literal text');
  assert.equal(logRows[1].children[2].textContent,'核心');
  assert.equal(logRows[1].children[3].textContent,'DNS 查询失败，请检查解析设置。');
  assert.equal(logRows[2].children[2].textContent,'管理');
  assert.equal(logRows[2].children[1].children[0].attrs['data-level'],'info');
  assert.equal(logRows[3].children[1].children[0].attrs['data-level'],'error','event severity survives procd stream priority');
  assert.equal(logRows[4].children[1].children[0].attrs['data-level'],'warning');
  assert.match(logRows[4].children[3].textContent,/可用连接资源不足/);
  assert.doesNotMatch(logRows[4].children[3].textContent,/最近事件|配置代数|配置版本/);
  for(const detail of ['[TCP]','代理','规则 #1','协议：Anchor','承载：H3','阶段：本机资源检查','发生次数：3'])
    assert.ok(logRows[4].children[3].textContent.includes(detail),detail);
  const logLevel=walk(logPage,n=>n.tagName==='SELECT');
  logLevel.value='warning';logLevel.onchange();
  assert.equal(walk(logPage,n=>n.tagName==='TBODY').children.length,1);
  logLevel.value='error';logLevel.onchange();
  assert.equal(walk(logPage,n=>n.tagName==='TBODY').children.length,3);
  const faultPage=logs.render({text:[
    'OPEN_GLOBAL_LIMIT cause=GLOBAL_LIMIT stage=capacity',
    'OPEN_DIAL cause=DIAL stage=target-open target_port=443 trace='+'a'.repeat(32),
    'OPEN_QUEUE_TIMEOUT cause=QUEUE_TIMEOUT stage=target-open'
  ].map(v=>'Sun Dec 21 02:01:40 2026 daemon.info passgo[123]: PASSGO_EVENT warning '+v).join('\n')});
  const faults=walk(faultPage,n=>n.tagName==='TBODY').children.map(row=>row.children[3].textContent).join(' ');
  assert.match(faults,/本机缓冲预算不足/);
  assert.match(faults,/服务端连接目标失败/);
  assert.match(faults,/目标端口：443/);
  assert.match(faults,/等待连接资源超时/);
  assert.doesNotMatch(faults,/OPEN_DIAL|原因：DIAL|业务连接总数已达到上限/);
  const forwardPage=logs.render({text:[
    'DIAL stage=forward route=PROXY trace='+'b'.repeat(32),
    'DIAL cause=connection-reset os_error=104 stage=forward route=DIRECT'
  ].map(v=>'Sun Dec 21 02:01:40 2026 daemon.err passgo-core[123]: '+v).join('\n')});
  const [direct,proxy]=walk(forwardPage,n=>n.tagName==='TBODY').children.map(row=>row.children[3].textContent);
  assert.match(direct,/原因：连接被重置/);
  assert.doesNotMatch(direct,/VPS/);
  assert.match(proxy,/请求编号核对 VPS 日志/);
  assert.doesNotMatch(proxy,/重置/);
  const transferIssues=logs.render({text:[
    'DIAL cause=broken-pipe os_error=unknown side=client kind=TCP stage=forward route=PROXY',
    'DIAL cause=connection-reset os_error=104 side=client kind=TCP stage=forward route=DIRECT'
  ].map(v=>'Sun Dec 21 02:01:40 2026 daemon.err passgo-core[123]: '+v).join('\n')});
  const [resetRow,pipeRow]=walk(transferIssues,n=>n.tagName==='TBODY').children;
  assert.match(resetRow.children[3].textContent,/传输中被重置.*系统错误码：104/);
  assert.match(pipeRow.children[3].textContent,/写入 TCP 数据时连接已关闭/);
  assert.doesNotMatch(pipeRow.children[3].textContent,/unknown|系统错误码|正常结束/);
  assert.equal(pipeRow.children[1].children[0].attrs['data-level'],'error');
  const setupEvents=[];
  {
    function failure(message){
      const line='2026-12-30T02:01:40Z user.err passgo-core[123]: '+message;
      setupEvents.push(line);
      const row=walk(logs.render({text:line}),n=>n.tagName==='TBODY').children[0];
      const details=walk(row,n=>n.tagName==='DETAILS');
      details.open=true;details.ontoggle();
      assert.equal(details.children[1].textContent,message);
      assert.equal(row.children[1].children[0].attrs['data-level'],'error');
      return row.children[3].textContent;
    }
    for(const [stage,label] of [['pool-wait','等待连接池'],['reuse','复用连接'],['capabilities','首次协商节点能力'],['capabilities-refresh','刷新节点能力']]){
      const reason='SETUP_TIMEOUT side=client trace='+'a'.repeat(32)+
        ' kind=TCP route=PROXY carrier=H2 stage='+stage+' setup_trace='+'b'.repeat(32)+
        ' setup_origin=download-bind setup_budget_ms=6000 setup_trial=false setup_elapsed_ms=6001 elapsed_ms=8180 outcome=unknown';
      const row=failure(reason);
      assert.match(row,/超时/);
      assert.ok(row.includes(label),row);
      assert.match(row,/下行通道绑定/);
      assert.match(row,/本次准备耗时：6001 ms.*请求总耗时：8180 ms.*结果未知/);
      assert.match(row,/请求编号：a{32}.*准备请求编号：b{32}/);
      assert.equal(row.match(/承载：H2/g)?.length,1);
      assert.equal(row.match(/阶段：/g)?.length,1);
      assert.doesNotMatch(row,/SETUP_|stage=|setup_origin|capabilities-refresh/);
    }
    const unavailable=failure('SETUP_UNAVAILABLE carrier=H3 stage=http-setup');
    assert.match(unavailable,/不可用.*HTTP/);
    assert.doesNotMatch(unavailable,/超时/);
    const bind=failure('OPEN_DIAL cause=DIAL stage=download-bind');
    assert.match(bind,/下行通道绑定失败/);
    assert.doesNotMatch(bind,/服务端连接目标失败/);
    failure('SETUP_TIMEOUT stage=private-stage setup_origin=private-origin token=private-token');
  }
  const missingPage=logs.render({text:[
    'OPEN_DNS cause=DNS stage=restore-target kind=UDP route=UNKNOWN',
    'OPEN_FAKE_IP_MISSING cause=DNS stage=restore-target kind=TCP route=UNKNOWN',
    'OPEN_DNS cause=DNS stage=target-open kind=TCP route=PROXY'
  ].map(v=>'Sun Dec 21 02:01:40 2026 daemon.err passgo-core[123]: '+v).join('\n')});
  const missingRows=walk(missingPage,n=>n.tagName==='TBODY').children.map(row=>row.children[3].textContent);
  assert.match(missingRows[0],/^域名解析失败/);
  for(const row of missingRows.slice(1)){
    assert.match(row,/Fake-IP 映射缺失/);
    assert.match(row,/保存 Fake-IP 缓存/);
    assert.doesNotMatch(row,/域名解析失败|OPEN_|cause=DNS/);
  }
  {
    const logSource=fs.readFileSync('platforms/openwrt/resources/view/passgo/logs.js','utf8');
    const refreshPoll={add:fn=>refreshPoll.tick=fn};
    const secret='private-token-fixture';
    const coreLine='2026-12-29T02:01:40Z daemon.err passgo-core: STARTUP_FAILED stage=listener-bind reason=io kind=AddrInUse os_code=10048 token='+secret;
    const managerLine='2026-12-29T02:01:41Z user.error passgo-supervisor: GATEWAY_RECOVERY_FAILED stage=network-cleanup supervisor_exit_status=1 core_exit_status=7 component=nft private='+secret;
    let reply={text:[coreLine,coreLine].join('\n'),management_text:managerLine};
    const diagnosticLogs=new Function('view','poll','pg','E',logSource)(view,refreshPoll,{...pg,call:async()=>reply},E);
    const diagnostics=diagnosticLogs.render(reply);
    const container=walk(diagnostics,n=>n.attrs.class==='pg-log-view');
    const body=walk(diagnostics,n=>n.tagName==='TBODY');
    const initialRows=[...body.children];
    assert.equal(initialRows.length,3,'identical events in one second retain separate rows');
    assert.match(initialRows[1].children[3].textContent,/端口已被占用.*绑定监听端口/);
    assert.doesNotMatch(initialRows[1].children[3].textContent,/reason=|kind=|os_code=|private-token/);
    assert.match(initialRows[0].children[3].textContent,/恢复未完成.*清理自有网络规则.*组件：nft.*核心退出码：7.*监督器退出码：1/);
    const technical=walk(initialRows[1],n=>n.tagName==='DETAILS');
    assert.equal(technical.children.length,1,'raw details are allocated only on demand');
    technical.open=true;technical.ontoggle();technical.ontoggle();
    assert.equal(technical.children.length,2);
    assert.match(technical.children[1].textContent,/kind=AddrInUse.*private-token-fixture/);
    let mutations=0;const insert=body.insertBefore.bind(body);
    body.insertBefore=(...args)=>{mutations++;return insert(...args);};
    await refreshPoll.tick();
    assert.equal(mutations,0,'identical refresh does not mutate log rows');
    assert.equal(body.children[1],initialRows[1]);
    container.getBoundingClientRect=()=>({top:0});
    for(const row of initialRows)row.getBoundingClientRect=()=>({top:body.children.indexOf(row)*20-container.scrollTop,bottom:(body.children.indexOf(row)+1)*20-container.scrollTop});
    container.scrollTop=10;
    reply={...reply,text:reply.text+'\n2026-12-29T02:01:42Z daemon.info passgo-core: DAEMON_READY stage=listener-bind'};
    await refreshPoll.tick();
    assert.equal(container.scrollTop,30,'adding a newer row preserves the visible scroll anchor');
    assert.equal(body.children[2],initialRows[1]);
    assert.equal(walk(body.children[2],n=>n.tagName==='DETAILS'),technical);
    assert.equal(technical.open,true,'expanded technical details survive refresh');
    container.scrollTop=0;
    const sourceFilter=walk(diagnostics,n=>n.tagName==='SELECT' && n.attrs['aria-label']==='日志来源');
    sourceFilter.value='管理';sourceFilter.onchange();
    assert.equal(body.children.length,1);
    assert.equal(body.children[0],initialRows[0]);
    const previousDocument=global.document,previousURL=global.URL;
    let exported,downloads=0,revoked=0;
    global.document={...previousDocument,body:new Element('body'),createElement:tag=>{const node=new Element(tag);node.click=()=>downloads++;return node;}};
    global.URL={createObjectURL:blob=>{exported=blob;return 'blob:fixture';},revokeObjectURL:url=>{assert.equal(url,'blob:fixture');revoked++;}};
    try{
      const button=walk(diagnostics,n=>n.tagName==='BUTTON' && n.textContent==='导出脱敏摘要');
      await button.attrs.click({currentTarget:button});
      const text=await exported.text();
      assert.match(text,/GATEWAY_RECOVERY_FAILED.*stage=network-cleanup.*component=nft/);
      assert.doesNotMatch(text,/private-token-fixture|private=|STARTUP_FAILED|token=/);
      assert.equal(downloads,1);assert.equal(revoked,1);assert.equal(document.body.children.length,0);
      const setup=logs.render({text:setupEvents.join('\n')});
      const save=walk(setup,n=>n.tagName==='BUTTON' && n.textContent==='导出脱敏摘要');
      await save.attrs.click({currentTarget:save});
      const summary=await exported.text();
      assert.match(summary,/event=SETUP_TIMEOUT stage=capabilities-refresh/);
      assert.match(summary,/event=SETUP_UNAVAILABLE stage=http-setup/);
      assert.doesNotMatch(summary,/private|token=|trace=|a{32}|b{32}/);
    }finally{global.document=previousDocument;global.URL=previousURL;}
    const unusual=diagnosticLogs.render({text:['__proto__','constructor','toString'].map(value=>'2026-12-29T02:01:40Z daemon.info passgo-core: '+value).join('\n')});
    assert.equal(walk(unusual,n=>n.tagName==='TBODY').children.length,3,'unexpected event names remain literal data');
    assert.ok(walk(unusual,n=>n.tagName==='TBODY').children.every(row=>row.children[2].textContent==='核心'));
    const commonCodes=['OPEN_AUTH','OPEN_TLS','OPEN_DNS','OPEN_TRANSPORT_CLOSED','DNS_UNAVAILABLE','UDP_SEND_FAILED','UDP_PATH','UDP_TOO_LARGE'];
    const common=diagnosticLogs.render({text:commonCodes.map(code=>'2026-12-29T02:01:40Z daemon.info passgo-core: '+code).join('\n')});
    assert.ok(walk(common,n=>n.tagName==='TBODY').children.every(row=>/[\u4e00-\u9fff]/.test(row.children[3].textContent)),'common core failures have readable summaries');
    const trace='c'.repeat(32);
    const trial='d'.repeat(32);
    const prepared=diagnosticLogs.render({text:[
      'SETUP_TIMEOUT trace='+trial+' outcome=unknown',
      'DAEMON_STARTED',
      'SETUP_TIMEOUT trace='+trial+' outcome=unknown',
      'SETUP_TIMEOUT trace='+trace+' setup_trace='+trial+' outcome=unknown',
      'FLOW_AFTER_SETUP trace='+trace+' setup_trace='+trial+' outcome=opened',
      'FLOW_AFTER_SETUP trace='+trace+' setup_trace='+trial+' outcome=completed'
    ].map((m,i)=>'2026-12-29T02:01:4'+i+'Z daemon.'+(m.startsWith('SETUP_')?'err':'info')+' passgo-core: '+m).join('\n')});
    const errors=walk(prepared,n=>n.attrs['aria-label']==='日志级别');
    errors.value='error';errors.onchange();
    const attempts=walk(prepared,n=>n.tagName==='TBODY').children;
    assert.equal(attempts.length,3);
    [/已正常结束/,/已正常结束/,/结果未知/].forEach((re,i)=>assert.match(attempts[i].children[3].textContent,re));
    const paired=diagnosticLogs.render({text:[
      'ANCHOR_RECOVERY_TIMEOUT trace='+trace, 'EXPIRED stage=probe flow_id=2', 'EXPIRED stage=recovery trace='+trace,
      'OPEN_EXPIRED stage=target-open','EXPIRED stage=cancelled','EXPIRED'
    ].map((m,i)=>'2026-12-29T02:01:4'+i+'Z daemon.err passgo-core: '+m).join('\n')});
    const combined=walk(paired,n=>n.tagName==='TBODY').children;
    assert.equal(combined.length,5);
    [/请求期限/,/已取消/,/建立连接/,/连接恢复.*含恢复告警/,/探测期限/].forEach((label,i)=>assert.match(combined[i].children[3].textContent,label));
    const raw=walk(combined[3],n=>n.tagName==='DETAILS');raw.open=true;raw.ontoggle();
    assert.match(raw.children[1].textContent,/EXPIRED.*\nANCHOR_RECOVERY_TIMEOUT/);
    const warnings=walk(paired,n=>n.attrs['aria-label']==='日志级别');
    warnings.value='warning';warnings.onchange();
    assert.equal(walk(paired,n=>n.tagName==='TBODY').children.length,1);
    const taskFailure=diagnosticLogs.render({text:'2026-12-29T02:01:40Z daemon.err passgo-core: STARTUP_FAILED stage=runtime task=control-listener reason=io kind=AddrInUse'});
    assert.match(walk(taskFailure,n=>n.tagName==='TBODY').children[0].children[3].textContent,/端口已被占用.*运行本机控制服务/);
  }
  const gateway=new Function('view','poll','pg','E',fs.readFileSync('platforms/openwrt/resources/view/passgo/gateway.js','utf8'))(view,poll,pg,E);
  const gatewayPage=gateway.render({values:{main:{bypass_destination:['203.0.113.0/24']}},revision:'r'});
  assert.equal(gatewayPage.attrs.class,'pg-page');
  assert.ok(walk(gatewayPage,n=>n.textContent==='局域网接管'),'gateway fields are grouped into a clear section');
  walk(gatewayPage,n=>n.attrs.role==='tab' && n.textContent==='绕过设置').attrs.click();
  assert.ok(walk(gatewayPage,n=>n.textContent.includes('不计核心上行预算或流量统计')),'kernel bypass must explain its accounting boundary');
  assert.equal(styleLinks.length,1);assert.equal(styleLinks[0].href,'/luci-static/resources/passgo.css');
  global.window={confirm:()=>true};
  const base='a'.repeat(64),receipt='b'.repeat(64),foreign='c'.repeat(64);
  let stored=base,saves=0,hold,postPreview;
  const gatewayRpc={...pg,call:async(name,args)=>{
    assert.notEqual(name,'gateway','never rebase existing controls on an independently fetched revision');
    if(args.at(-1)!==stored)throw Error('GATEWAY_CONFLICT');
    if(name==='preview_gateway'){if(hold)await hold;return {revision:stored,preview:'candidate from planner',candidate:'d'.repeat(64)};}
    assert.equal(args[2],'d'.repeat(64),'bind the actual preview, including the resolved entrance');
    assert.equal(name,'save_gateway');saves++;stored=foreign;return {revision:receipt,code:'SAVED'};
  }};
  const gatewayEditor=new Function('view','poll','pg','E',fs.readFileSync('platforms/openwrt/resources/view/passgo/gateway.js','utf8'))(view,poll,gatewayRpc,E);
  gatewayEditor.render({values:{main:{}},revision:base});
  hold=new Promise(r=>postPreview=r);const outstanding=gatewayEditor.save(false);
  gatewayEditor.fields.dns.value='original';postPreview();await assert.rejects(outstanding,/草稿已改变/);hold=null;
  assert.equal(saves,0);await gatewayEditor.save(false);assert.equal(gatewayEditor.revision,receipt);
  await assert.rejects(gatewayEditor.save(false),/其他编辑者/);assert.equal(saves,1);assert.equal(gatewayEditor.fields.dns.value,'original');
  const pageStyles=fs.readFileSync('platforms/openwrt/resources/passgo.css','utf8');
  assert.ok(pageStyles.includes('max-width: 48rem') && pageStyles.includes('.pg-addresses'),'compact table layout and narrow screens');
  const first=walk(gatewayPage,n=>n.attrs.role==='tab'), recovery=walk(gatewayPage,n=>n.attrs.role==='tab' && n.textContent==='绕过设置');
  first.attrs.click();
  assert.equal(first['aria-selected'],'true');recovery.attrs.click();assert.equal(first.tabIndex,-1);
  assert.equal(recovery['aria-selected'],'true');assert.equal(walk(gatewayPage,n=>n.tagName==='TEXTAREA'),undefined);
  assert.deepEqual(JSON.parse(gateway.draft()).values.main.bypass_destination,['203.0.113.0/24']);
  const proxies=new Function('view','poll','pg','E',fs.readFileSync('platforms/openwrt/resources/view/passgo/proxies.js','utf8'))(view,poll,pg,E);
  const page=proxies.render({core:current});
  assert.equal(pg.rateBytes('0.000008',125000),'1');
  assert.equal(pg.rateBytes('0.000001',125000),null);
  assert.equal(pg.rateBytes('1.5',1024),'1536');
  assert.equal(pg.rateBytes('9223372036854775807',1),'9223372036854775807');
  assert.equal(pg.rateBytes('9223372036854775808',1),null);
  const lockedPage=proxies.render({core:current,gateway:{phase:'active',confirmation:'pending'}});
  assert.equal(walk(lockedPage,n=>n.tagName==='BUTTON' && n.textContent==='应用').disabled,true);
  walk(page,n=>n.attrs.role==='tab' && n.textContent==='协议与网络').attrs.click();
  const liveProtocol=walk(page,n=>n.attrs['aria-label']==='默认协议');
  const unavailableProtocol=liveProtocol.children.find(n=>n.value==='weave');
  assert.equal(unavailableProtocol.attrs.disabled,'');
  assert.match(unavailableProtocol.textContent,/专用端口/);
  const protocolApply=walk(walk(page,n=>n.tagName==='LABEL' && n.textContent==='默认协议').parent,n=>n.tagName==='BUTTON');
  liveProtocol.value='weave';liveProtocol.oninput();assert.ok(protocolApply.disabled);
  const beforeDisabled=calls.length;
  await protocolApply.attrs.click();
  assert.equal(calls.length,beforeDisabled);
  liveProtocol.value='quota';liveProtocol.oninput();assert.ok(!protocolApply.disabled);
  const unit=walk(page,n=>n.attrs['aria-label']==='上行限额单位');
  unit.value='KiB/s';unit.onchange();
  assert.equal(walk(page,n=>n.attrs.inputmode==='decimal').value,'2441.40625');
  assert.ok(walk(page,n=>n.textContent==='协议与网络'),'proxy controls are grouped by purpose');
  assert.ok(walk(page,n=>n.textContent==='按顺序回退'),'strategy options use plain-language labels');
  const nodeStrategy=walk(page,n=>n.tagName==='SELECT' && n.attrs['aria-label']==='节点选择策略');
  assert.ok(nodeStrategy,'secondary strategy controls have accessible names');
assert.equal(nodeStrategy.children.find(item=>item.value==='urltest').attrs.disabled,'','the core can disable an unavailable strategy');
  const nodeLabel=walk(page,n=>n.tagName==='LABEL' && n.textContent==='默认节点');
  assert.equal(nodeLabel.attrs.for,walk(page,n=>n.tagName==='SELECT' && n.id===nodeLabel.attrs.for).id,'setting labels are associated with their primary control');
  const apply=walk(page,n=>n.tagName==='BUTTON' && n.textContent==='应用');
  current={...current,generation:2};
  await apply.attrs.click({currentTarget:apply});
  const mutation=calls.find(c=>c.method==='set');
  assert.equal(mutation.args.at(-1),'1','must submit displayed generation, not a refreshed revision');
  assert.equal(mutation.args.at(-2),'a'.repeat(32));
  const applyNode=walk(nodeLabel.parent,n=>n.tagName==='BUTTON');
  await applyNode.attrs.click({currentTarget:applyNode});
  assert.equal(calls.at(-1).args.at(-1),'2','untouched controls follow the last confirmed generation');
  nodeStrategy.value='manual';current={...current,generation:3};await apply.attrs.click({currentTarget:apply});
  assert.equal(nodeStrategy.value,'manual');assert.equal(applyNode.disabled,true,'dirty controls cannot silently rebase');
  let submittedId;
  const gate=pg.confirmation.call({...pg,call:async(_,args)=>{submittedId=args[0];return {ok:true};}});
  const gateButton=walk(gate.element,n=>n.tagName==='BUTTON');
  const pendingGate={phase:'active',confirmation:'pending',pending:10,activation:'f'.repeat(32)};
  for(const patch of [{pending:0},{phase:'starting'},{activation:null},...['none','expired','pending_unknown','confirmed'].map(confirmation=>({confirmation}))]){
    gate.update({...pendingGate,...patch});assert.equal(gateButton.disabled,true);
  }
  gate.update(pendingGate);assert.equal(gateButton.disabled,false);
  await gateButton.attrs.click({currentTarget:gateButton});assert.equal(submittedId,pendingGate.activation);assert.equal(gateButton.disabled,true);
  global.document=Object.assign(new EventTarget(),{hidden:false});
  const checkModule=new Function('baseclass','pg','E','fetch','Image','setTimeout','clearTimeout',fs.readFileSync('platforms/openwrt/resources/passgo_checks.js','utf8'));
  const external=[];
  const checks=checkModule(view,pg,E,(url)=>{external.push(url);throw Error('blocked');},class {},setTimeout,clearTimeout);
  const loadOverview=new Function('view','poll','pg','E','checks',fs.readFileSync('platforms/openwrt/resources/view/passgo/overview.js','utf8'));
  const overview=loadOverview(view,poll,pg,E,checks);
  {
    let reply=9,requests=[];
    const invalidPg=new Function('rpc','ui','baseclass','E',fs.readFileSync('platforms/openwrt/resources/passgo.js','utf8'))({declare:({method})=>async()=>{
      requests.push(method);return method==='summary'?{core:{running:false}}:reply;
    }},ui,view,E);
    const invalid=error=>error.code==='INVALID_RPC_REPLY' && error.outcome==='unknown' && /请刷新核对，勿重复提交/.test(error.message);
    for(reply of [9,0,null,undefined,false,'',[],[{}]]) {
      await assert.rejects(invalidPg.dashboard(),invalid);
      await assert.rejects(invalidPg.status(),invalid);
      const before=requests.length;
      await assert.rejects(invalidPg.call('start'),invalid);
      assert.equal(requests.length,before+1,'invalid mutation receipts must not replay the operation');
      await assert.rejects(invalidPg.profile({type:'save'}),invalid);
    }
    const unavailable=loadOverview(view,{add(){}},invalidPg,E,checks);
    assert.deepEqual(await unavailable.load(),{strategy:null},'scalar ubus errors must render unknown status without a TypeError');
    reply={core:current};
    assert.deepEqual(await invalidPg.dashboard(),reply,'failed shared reads must be evicted so a restored RPC can recover');
  }
  current={...current,running:true};const overviewPage=overview.render({core:current});
  const running=walk(overviewPage,n=>n.tagName==='DD' && n.textContent==='运行中');
  assert.ok(running);
  failStatus=true;await poll.tick();assert.equal(running.textContent,'状态未知');
  assert.equal(walk(overviewPage,n=>n.tagName==='DD' && n.textContent==='运行中'),undefined);
  const cell=(page,label)=>walk(page,n=>['TH','DT'].includes(n.tagName) && n.textContent===label).parent.children[1].textContent;
  for(const label of ['待确认时间','活动连接','累计上传','累计下载','上传速度','下载速度','核心内存','核心 CPU'])assert.equal(cell(overviewPage,label),'状态未知',label);
  assert.equal(cell(overviewPage,'节点凭据文件'),'状态未知');
  assert.equal(cell(overviewPage,'设备配置文件'),'状态未知');
  failStatus=false;await poll.tick();assert.equal(running.textContent,'运行中','retain cell identity after recovery');
  assert.equal(cell(overviewPage,'下载速度'),'待采样');
  current={...current,application_upload_rate:921,application_download_rate:0};
  await poll.tick();
  assert.equal(cell(overviewPage,'上传速度'),'921 B/s');
  assert.equal(cell(overviewPage,'下载速度'),'0 B/s');
  document.hidden=true;await poll.tick();document.hidden=false;await poll.tick();
  assert.equal(cell(overviewPage,'上传速度'),'待采样');
  current={...current,application_upload_rate:null,application_download_rate:null};
  assert.deepEqual(external,[],'page load and polling must never issue public requests');
  {
    const replies=['192.0.2.1','当前 IP：192.0.2.1 来自于：测试地区',
      '{"ip":"2001:db8::7","country":"示例"}','{"ip":"999.1.1.1"}'];
    class Icon {
      set src(url){queueMicrotask(()=>url.includes('github.com')?this.onerror():this.onload());}
    }
    const valid=checkModule(view,pg,E,async()=>new Response(replies.shift()),Icon,setTimeout,clearTimeout).create();
    const has=text=>walk(valid.element,n=>n.textContent===text);
    await click(valid.element,'开始检查');
    assert.ok(has('192.0.2.1') && has('测试地区') && has('2001:db8::7'));
    assert.ok(has('地址格式无效') && has('图标加载失败'));
    assert.ok(walk(valid.element,n=>n.textContent.includes('国内 2/2 · 国外 1/2')));
    await click(valid.element,'隐藏 IP');
    assert.ok(!has('192.0.2.1') && !has('测试地区') && !has('2001:db8::7'));
    await click(valid.element,'显示 IP');
    assert.ok(has('2001:db8::7'));
    valid.invalidate();
    assert.ok(!has('2001:db8::7'));
  }
  {
    const timers=new Set(),requests=[],aborted=[];
    class SlowImage {
      set src(value){assert.equal(this.referrerPolicy,'no-referrer');requests.push(value);}
      removeAttribute(key){aborted.push(key);}
    }
    const slow=checkModule(view,pg,E,(url,opts)=>new Promise((resolve,reject)=>{
      assert.equal(opts.credentials,'omit');assert.equal(opts.referrerPolicy,'no-referrer');assert.equal(opts.redirect,'error');
      requests.push(url);opts.signal.addEventListener('abort',()=>{aborted.push(url);reject(Error('abort'));});
    }),SlowImage,(fn,ms)=>{assert.equal(ms,8000);timers.add(fn);return fn;},fn=>timers.delete(fn));
    let generation=1;
    const status=()=>({core:{...current,generation,network_generation:1}});
    const pane=loadOverview(view,poll,{...pg,dashboard:async()=>status()},E,slow).render(status());
    const inFlight=click(pane,'开始检查');await Promise.resolve();
    assert.equal(requests.length,4);await click(pane,'开始检查');assert.equal(requests.length,4);
    await poll.tick();assert.equal(aborted.length,0);
    generation++;await poll.tick();await inFlight;
    assert.equal(aborted.length,4);assert.equal(requests.length,4);assert.equal(timers.size,0);
    assert.ok(walk(pane,n=>n.textContent.includes('运行状态已变化')));
    const again=click(pane,'开始检查');await Promise.resolve();
    for(let wave=0;wave<2;wave++){
      assert.equal(timers.size,4);
      Array.from(timers).forEach(fn=>fn());
      await new Promise(resolve=>setImmediate(resolve));
    }
    await again;
    assert.equal(timers.size,0);assert.equal(requests.length,12);
    assert.ok(walk(pane,n=>n.textContent==='8 秒超时'));
    assert.ok(walk(pane,n=>n.textContent.includes('国内 0/2 · 国外 0/2')));
  }
  const firstBoot=overview.render({core:null,gateway:{phase:'uninitialized',confirmation:'none'}});
  assert.equal(walk(firstBoot,n=>n.tagName==='BUTTON' && n.textContent==='启动').disabled,false);
  assert.equal(cell(firstBoot,'核心状态'),'尚未初始化');
  for (const blocked of [true,false]) {
    const waiting=overview.render({core:null,gateway:{phase:'preparing',confirmation:'none',interface_waiting:true,failure_blocked:blocked}});
    assert.equal(cell(waiting,'网络接管'),blocked?'阻断中，等待入口':'等待入口就绪');
    assert.equal(walk(waiting,n=>n.tagName==='BUTTON' && n.textContent==='启动').disabled,true);
    assert.equal(walk(waiting,n=>n.tagName==='BUTTON' && n.textContent==='停止并恢复网络').disabled,false);
  }
  const blocked=overview.render({core:{...current,running:false},gateway:{phase:'blocked',confirmation:'none',configured:true}});
  assert.equal(walk(blocked,n=>n.attrs.class==='pg-service-card').attrs['data-state'],'fault');
  const blockedGuidance=walk(blocked,n=>n.attrs.class==='pg-service-guidance');
  assert.equal(blockedGuidance.attrs['data-tone'],'error');
  assert.match(blockedGuidance.textContent,/故障阻断.*停止服务/);
  const uncertain=overview.render({core:null,gateway:{phase:'active',configured:true}});
  assert.match(walk(uncertain,n=>n.attrs.class==='pg-service-guidance').textContent,/核心状态尚未确认/);
  const known=overview.render({core:{running:false,flows:[],application_upload_bytes:0,application_download_bytes:0},gateway:{confirmation:'expired',pending:0,credentials:false,configured:false}});
  assert.equal(cell(known,'待确认时间'),'确认已到期，等待恢复');assert.equal(cell(known,'累计上传'),'0 B');assert.equal(cell(known,'累计下载'),'0 B');assert.equal(cell(known,'活动连接'),'0');
  assert.equal(pg.bytes(1572864),'1.5 MiB');assert.equal(pg.bytes(null),'状态未知');
  assert.equal(pg.bytes(87.439345304),'87 B','sub-KiB rates must not expose floating-point tails');
  assert.equal(pg.bytes(1539.182),'1.5 KiB');assert.equal(pg.bytes(2047),'2 KiB');
  let lifecycle={core:{...current,running:true,network_generation:1},gateway:{phase:'active'}};
  const lifecyclePg={...pg,dashboard:async()=>lifecycle,status:async()=>lifecycle,call:async name=>{
    assert.ok(['start','stop'].includes(name));lifecycle={core:{...lifecycle.core,running:name==='start'},gateway:{phase:name==='start'?'active':'stopped'}};return {};
  }};
  const lifecyclePage=loadOverview(view,{add(){}},lifecyclePg,E,checks).render({...lifecycle,strategy:lifecycle.core});
  const startService=walk(lifecyclePage,n=>n.tagName==='BUTTON' && n.textContent==='启动');
  assert.equal(startService.disabled,true);
  await click(lifecyclePage,'停止并恢复网络');assert.equal(startService.disabled,false,'confirmed stop must re-enable start');
  await click(lifecyclePage,'启动');assert.equal(startService.disabled,true,'confirmed start must disable repeated start');
  {
    const stopped={core:{...current,running:false},gateway:{phase:'stopped'}};
    for(const [code,label,suffix] of [
      ['GATEWAY_CLIENTS_REQUIRED','网关设置','/gateway'],
      ['GATEWAY_CONFIGURATION_INVALID','网关设置','/gateway'],
      ['INTERFACE_NOT_FOUND','网关设置','/gateway'],
      ['TUN_IPV6_REQUIRED','入站与 TUN','/profiles#tun'],
      ['GATEWAY_DNS_REQUIRED','DNS 设置','/profiles#dns'],
      ['FAKE_IP_STORE_INVALID','DNS 设置','/profiles#dns'],
      ['FAKE_IP_STORE_BUSY','DNS 设置','/profiles#dns'],
      ['MISSING_DEPENDENCY','更新与依赖','/maintenance/status'],
      ['MISSING_CREDENTIAL','配置节点','/profiles#nodes']
    ]){
      const api={...pg,dashboard:async()=>stopped,status:async()=>stopped,call:async name=>{
        assert.equal(name,'start');throw Object.assign(new Error('启动检查未通过'),{details:{ready:false,code,message:'请核对设置。'}});
      }};
      const pane=loadOverview(view,{add(){}},api,E,checks).render(stopped);
      await click(pane,'启动');
      assert.ok(walk(pane,n=>n.tagName==='A' && n.textContent===label && n.attrs.href.endsWith(suffix)),code);
      assert.equal(walk(pane,n=>n.tagName==='BUTTON' && n.textContent==='启动').disabled,false);
    }
  }
  {
    let state={...current,running:true,network_generation:1},lost=false,release,starts=0;
    const api={...pg,status:async()=>({core:state}),dashboard:async()=>{
      if(lost)throw Error('offline');return {core:state};
    },call:async name=>{assert.equal(name,'start');starts++;await new Promise(r=>release=r);}};
    const pane=loadOverview(view,poll,api,E,checks).render({core:state,strategy:state});
    const btn=label=>walk(pane,n=>n.textContent===label && n.tagName==='BUTTON');
    lost=true;await poll.tick();assert.ok(btn('规则分流').disabled);
    assert.ok(btn('启动').disabled && btn('停止并恢复网络').disabled && !btn('刷新状态').disabled);
    lost=false;await poll.tick();assert.ok(!btn('规则分流').disabled);
    state={...state,generation:state.generation+1};await poll.tick();assert.ok(!btn('规则分流').disabled);
    state={...state,running:false};await poll.tick();
    const pending=click(pane,'启动');await Promise.resolve();await poll.tick();
    assert.ok(btn('启动').disabled && btn('停止并恢复网络').disabled);
    await click(pane,'启动');assert.equal(starts,1);release();await pending;
  }
  {
    let ip=0,web=0;
    class ProbeImage {set src(url){web++;queueMicrotask(()=>this.onload());}}
    const clock=global.performance;
    let now=1;
    global.performance={now:()=>now};
    try {
      const pane=checkModule(view,pg,E,async()=>{ip++;throw Error('fixture');},ProbeImage,setTimeout,clearTimeout).create();
      const toggle=open=>pane.toggle({currentTarget:{open}});
      await pane.tick();assert.equal(ip+web,0);
      document.hidden=true;await toggle(true);assert.equal(ip+web,0);
      document.hidden=false;await pane.tick();assert.deepEqual([ip,web],[0,0]);
      await click(pane.element,'开启自动刷新');assert.deepEqual([ip,web],[4,4]);
      await pane.tick();assert.equal(ip+web,8);
      await click(pane.element,'隐藏 IP');await click(pane.element,'重新检查');
      assert.deepEqual([ip,web],[4,8]);
      await click(pane.element,'暂停自动刷新');
      now+=120000;await pane.tick();
      assert.ok(walk(pane.element,n=>n.textContent.includes('已过期')));
      pane.invalidate();await toggle(true);assert.equal(ip+web,12);
      await toggle(false);await click(pane.element,'开启自动刷新');await pane.tick();assert.equal(ip+web,12);
      pane.element.isConnected=false;await toggle(true);
      document.dispatchEvent(new Event('visibilitychange'));
      assert.equal(ip+web,12,'detached panels must never send requests');
    } finally {global.performance=clock;}
  }
  let releaseProof,live={core:{...current,network_generation:1},gateway:{phase:'active',configured:true}},mismatch=false;
  let verification='verified',kernelDirect;
  const diagPg={...pg,dashboard:async()=>live,call:async()=>{const r={phase:'active',file_check:{...live.core,saved_file_matches:!mismatch},network_verification:verification,kernel_direct:kernelDirect};await new Promise(ok=>releaseProof=ok);return r;}};
  const overview2=loadOverview(view,poll,diagPg,E,checks);
  const statusPage=overview2.render(live),diag=walk(statusPage,n=>n.tagName==='BUTTON' && n.textContent==='依赖与恢复诊断');
  assert.match(cell(statusPage,'系统接管核验'),/尚无/);assert.match(cell(statusPage,'核心实际配置'),/未核对/);
  const resources={flows_used:43,flows_limit:0,flow_buffer_used:1048576,flow_buffer_limit:33554432,
    remote:{carrier:'H3',node:'fixture',age_ms:20,capacity:{global_used:45,global_limit:0,device_used:43,device_limit:null,buffer_used:2097152,buffer_limit:67108864}}};
  const capacityCore={...live.core,flows_total:43,resources};
  let releaseResources;
  const capacityPoll={add:fn=>capacityPoll.tick=fn};
  const capacityPg={...pg,dashboard:async()=>({...live,core:capacityCore}),status:async()=>({core:capacityCore}),mutate:()=>new Promise(resolve=>releaseResources=resolve)};
  const capacityView=loadOverview(view,capacityPoll,capacityPg,E,checks);
  const capacityPage=capacityView.render({...live,core:capacityCore});
  const pendingResources=click(capacityPage,'读取资源详情');
  await Promise.resolve();await Promise.resolve();
  await capacityPoll.tick();
  releaseResources(capacityCore);await pendingResources;
  assert.equal(cell(capacityPage,'活动连接'),'43');
  assert.match(cell(capacityPage,'业务 / 测量 / 控制名额'),/43 条（配额 未设置）/);
  assert.match(cell(capacityPage,'本机缓冲预留'),/32.*MiB/);
  assert.match(cell(capacityPage,'远端容量采样'),/45 条（配额 未设置）.*64.*MiB/);
  async function checkDiag(change){const wait=diag.attrs.click({currentTarget:diag});await Promise.resolve();if(change)await change();releaseProof();await wait;}
  await checkDiag();assert.match(cell(statusPage,'核心实际配置'),/与保存文件一致/);assert.match(cell(statusPage,'系统接管核验'),/本次核验通过/);
  const hits=()=>cell(statusPage,'内核直连例外命中');
  assert.equal(hits(),'尚无有效核验');
  kernelDirect={IPv4:{packets:'0',bytes:'0'},IPv6:{packets:'9007199254740993',bytes:'18446744073709551615'}};
  await checkDiag();assert.ok(hits().includes('IPv4 0 包 / 0 B；IPv6 9007199254740993 包 / 18446744073709551615 B'));
  verification='unverified';await checkDiag();assert.equal(hits(),'尚无有效核验');
  verification='verified';delete kernelDirect.IPv6;
  mismatch=true;await checkDiag();assert.match(cell(statusPage,'核心实际配置'),/不一致/);
  assert.match(hits(),/IPv6 未配置/);
  await checkDiag(async()=>{live={...live,core:{...live.core,generation:live.core.generation+1}};await poll.tick();});
  assert.equal(hits(),'尚无有效核验');
  assert.match(cell(statusPage,'系统接管核验'),/尚无/);assert.match(cell(statusPage,'核心实际配置'),/未核对/);
  walk(page,n=>n.attrs.role==='tab' && n.textContent==='按需测量').attrs.click();
  assert.ok(walk(page,n=>n.tagName==='BUTTON' && n.textContent==='测量节点'));
  const unavailable=walk(page,n=>n.tagName==='BUTTON' && n.textContent==='测量节点');
  assert.equal(unavailable.disabled,true,'unconfigured measurement must stay disabled');
  const beforeMeasurement=calls.length;
  await unavailable.attrs.click({currentTarget:unavailable});
  assert.equal(calls.length,beforeMeasurement,'unavailable measurement must not send RPC');
  assert.equal(unavailable.disabled,true,'completion must preserve capability gating');
  const savedCore=current;
  current={...current,running:true,paths:[{node:'one',carrier:'h3',quality:{rtt_ms:47}}]};
  await click(page,'读取当前策略与路径');
  assert.ok(walk(page,n=>n.textContent==='47 ms'),'passive QUIC readings survive without URLTest');
  current={...current,running:true,url_test:{samples:[{node:'one',protocol:'anchor',carrier:'h2',delay_ms:17}],total:1}};
  await click(page,'读取当前策略与路径');
  assert.equal(unavailable.disabled,false);
  assert.ok(walk(page,n=>n.textContent.includes('17 ms')),'refresh must replace measurement rows');
  current={...current,network_generation:2,url_test:null};
  await click(page,'读取当前策略与路径');
  assert.equal(unavailable.disabled,true);
  assert.equal(walk(page,n=>n.textContent.includes('17 ms')),undefined);
  current=savedCore;
  const profileText='listen:\n  - 127.0.0.1:1080\n';
  let exports=0,finishRead,delayRead=false,editorLoads=0;
  const loadedProfile={revision:base,fields:[
    {key:'profile_source.url',value:'https://source.invalid/saved',group:'在线配置来源',label:'来源'},
    {key:'subscription.url',value:'https://source.invalid/nodes',group:'节点订阅',label:'节点订阅'}
  ]};
  const profilesPg={...pg,configuration:async()=>({nodes:[]}),summary:async()=>({core:current}),
    profile:async(action)=>{assert.equal(action.type,'backup');exports++;if(delayRead)await new Promise(r=>finishRead=r);return {explanation:{text:profileText,revision:base}};},
    call:async()=>({core:current})};
  const profiles=new Function('view','ui','pg','editor','E',fs.readFileSync('platforms/openwrt/resources/view/passgo/profiles.js','utf8'))
    (view,ui,profilesPg,{load:async()=>{editorLoads++;return {profile:loadedProfile};},render:(data,groups,options)=>{
      const form=E('div',{},[...(options?.actions || []),...Object.values(options?.cacheRows || {}).flatMap(rows=>rows())]);
      form.pgRevision=()=>data.profile.revision;return form;
    }},E);
  const loaded=await profiles.load();
  assert.equal(exports,0,'raw export is deferred until its section is opened');
  assert.equal(editorLoads,1,'settings are loaded on page entry');
  const profilePage=profiles.render(loaded);
  walk(profilePage,n=>n.attrs.role==='tab' && n.textContent==='DNS 设置').attrs.click();
  assert.equal(walk(profilePage,n=>n.tagName==='BUTTON' && n.textContent==='清理已保存的 Fake-IP 缓存'),undefined);
  const cacheRuntime={...current,instance:base,generation:8,running:true};let cacheCalls=0,resets=0;
  const savedSummary=profilesPg.summary,savedProfile=profilesPg.profile,savedMutate=profilesPg.mutate;
  profilesPg.summary=async()=>({core:cacheRuntime});
  profilesPg.mutate=async(name,args,params,core)=>{assert.equal(name,'clear_dns_cache');assert.equal(core,cacheRuntime);cacheCalls++;return core;};
  profilesPg.profile=async action=>{assert.equal(action.type,'clear_fake_ip_cache');assert.equal(action.revision,base);resets++;return {notice:'已重置'};};
  const clearButton=walk(profilePage,n=>n.tagName==='BUTTON' && n.textContent==='清理');
  assert.equal(clearButton.parent.parent.attrs.class,'pg-setting-body');
  assert.equal(clearButton.parent.parent.parent.children[0].textContent,'清理 DNS 缓存');
  await click(profilePage,'清理');assert.equal(cacheCalls,1);
  await click(profilePage,'重置');assert.equal(resets,0,'live core must retain stable Fake-IP mappings');
  profilesPg.summary=async()=>({});
  await click(profilePage,'清理');await click(profilePage,'重置');
  assert.equal(cacheCalls,1);assert.equal(resets,0,'unknown core state must fail closed');
  profilesPg.summary=async()=>({gateway:{phase:'stopped'}});
  await click(profilePage,'重置');assert.equal(resets,1);
  profilesPg.summary=savedSummary;profilesPg.profile=savedProfile;profilesPg.mutate=savedMutate;
  walk(profilePage,n=>n.attrs.role==='tab' && n.textContent==='配置文件').attrs.click();
  await Promise.resolve();await Promise.resolve();
  const codeEditor=walk(profilePage,n=>n.tagName==='TEXTAREA' && n.attrs['aria-label']==='配置文件内容');
  function click(page,label){const btn=walk(page,n=>n.tagName==='BUTTON' && n.textContent===label);assert.ok(btn,label);return btn.attrs.click({currentTarget:btn});}
  assert.equal(codeEditor.value,profileText,'opening raw content reads it once');
  walk(profilePage,n=>n.attrs.role==='tab' && n.textContent==='订阅管理').attrs.click();
  assert.equal(walk(profilePage,n=>n.tagName==='BUTTON' && n.textContent==='读取已保存来源'),undefined);
  let observed;profilesPg.status=async()=>({core:{instance:base,generation:8,running:true,subscription_configured:true}});
  profilesPg.mutate=async(name,args,params,core)=>{assert.equal(name,'update_subscription');observed=core;};
  await click(profilePage,'更新节点');assert.equal(observed.generation,8,'node updates use the observed core generation');
  const online=walk(profilePage,n=>n.attrs['aria-label']==='配置订阅地址');
  assert.equal(online.attrs.type,'password','saved subscription links are private');
  assert.equal(online.value,'https://source.invalid/saved','the saved subscription URL is prefilled');
  assert.equal(walk(profilePage,n=>n.tagName==='BUTTON' && n.textContent==='确认保存').disabled,true);
  let imports=0,aborts=0,finishDownload,profileReloads=0;
  const previousLocation=window.location;
  window.location={reload:()=>{profileReloads++;}};
  profilesPg.call=async(name)=>name==='fetch_profile'?new Promise(resolve=>{finishDownload=()=>resolve({version:1,explanation:{upload:'d'.repeat(32),preview:{valid:true,nodes:['one'],revision:base,candidate_sha256:receipt,impact:{note:'candidate'}}}});}):{core:current};
  profilesPg.profile=async(action)=>{if(action.type==='commit_import'){imports++;return {notice:'saved'};}if(action.type==='abort_import'){aborts++;return {};}throw Error('unexpected online action');};
  online.value='https://source.invalid/old';const oldDownload=click(profilePage,'下载并预览');await Promise.resolve();await Promise.resolve();await Promise.resolve();
  online.value='https://source.invalid/new';online.attrs.input();finishDownload();await oldDownload;
  assert.equal(imports,0,'a stale download never replaces the configuration');assert.equal(aborts,1);
  assert.equal(profileReloads,0,'a stale download never refreshes away newer edits');
  const previousConfirm=window.confirm;window.confirm=()=>true;
  let stops=0;
  current={...current,running:true};
  window.confirm=()=>false;
  profilesPg.call=async(name)=>{
    assert.equal(name,'fetch_profile','downloads must not stop a live core');
    return {explanation:{upload:'d'.repeat(32),preview:{valid:true,nodes:['one'],revision:base,candidate_sha256:receipt,impact:{note:'candidate'}}}};
  };
  await click(profilePage,'下载并预览');
  assert.equal(imports,0,'downloading only prepares a visible preview');
  assert.equal(walk(profilePage,n=>n.tagName==='BUTTON' && n.textContent==='确认保存').disabled,false);
  await click(profilePage,'确认保存');
  assert.equal(imports,0,'cancelled preview never commits');
  assert.equal(current.running,true,'cancelled preview keeps the active core');
  await click(profilePage,'取消预览');assert.equal(aborts,2);
  assert.equal(walk(profilePage,n=>n.tagName==='BUTTON' && n.textContent==='确认保存').disabled,true);
  window.confirm=()=>true;
  profilesPg.call=async(name)=>name==='fetch_profile'?new Promise(resolve=>{finishDownload=()=>resolve({explanation:{upload:'d'.repeat(32),preview:{valid:true,nodes:['one'],revision:base,candidate_sha256:receipt,impact:{note:'candidate'}}}});}):{core:current};
  const newDownload=click(profilePage,'下载并预览');await Promise.resolve();await Promise.resolve();await Promise.resolve();finishDownload();await newDownload;
  assert.equal(imports,0,'preview waits for the separate save button');
  await click(profilePage,'确认保存');
  assert.equal(imports,1);assert.equal(aborts,3);
  await new Promise(resolve=>setTimeout(resolve,0));
  assert.equal(profileReloads,1,'a confirmed full subscription update automatically shows the new configuration');
  window.location=previousLocation;
  const liveRpc={declare:({method})=>async()=>{
    if(method==='summary')return {core:{running:stops===0}};
    assert.equal(method,'stop');stops++;return {ok:true};
  }};
  const livePg=new Function('rpc','ui','baseclass','E',fs.readFileSync('platforms/openwrt/resources/passgo.js','utf8'))(liveRpc,ui,{extend:x=>x},E);
  window.confirm=()=>false;
  await assert.rejects(livePg.prepareProfileWrite(),/已取消保存/);
  assert.equal(stops,0,'cancelled save never stops a core');
  window.confirm=()=>true;
  await assert.rejects(livePg.profile({type:'clear_fake_ip_cache',revision:base}),/已取消重置/);
  assert.equal(stops,0,'a restart during reset confirmation must never stop the new core');
  await livePg.prepareProfileWrite();assert.equal(stops,1);
  await livePg.prepareProfileWrite();assert.equal(stops,1,'a stopped core does not need another stop');
  for(const [phase,confirmation] of [['uninitialized','none'],['uninitialized','pending'],['unknown','none'],
    ['active','pending'],['preparing','unknown'],['recovering','unknown']]){
    const stateRpc={declare:({method})=>async()=>{
      assert.equal(method,'summary');
      return {core:phase==='active'?{running:true}:null,gateway:{phase,confirmation}};
    }};
    const statePg=new Function('rpc','ui','baseclass','E',fs.readFileSync('platforms/openwrt/resources/passgo.js','utf8'))(stateRpc,ui,view,E);
    if(phase==='uninitialized' && confirmation==='none')await statePg.prepareProfileWrite();
    else {
      assert.equal(statePg.transition({phase,confirmation}),true);
      await assert.rejects(statePg.prepareProfileWrite(),/尚未确认|未能确认/);
    }
  }
  let starts=0,polls=0;
  const downloadRpc={declare:({method})=>async()=>{
    if(method==='fetch_profile'){starts++;return {ok:true,running:true,job:'e'.repeat(32)};}
    assert.equal(method,'fetch_profile_status');polls++;
    return polls===1?{ok:true,running:true,job:'e'.repeat(32)}:{version:1,explanation:{preview:{valid:true}}};
  }};
  const downloadPg=new Function('rpc','ui','baseclass','E',fs.readFileSync('platforms/openwrt/resources/passgo.js','utf8'))(downloadRpc,ui,{extend:x=>x},E);
  assert.equal((await downloadPg.call('fetch_profile',['https://source.invalid/profile'],['url'])).version,1);
  assert.equal(starts,1,'polling does not restart a download');assert.equal(polls,2);
  function downloadRows(events){
    const page=logs.render({text:events.map(event=>'Sun Dec 21 02:01:40 2026 user.info passgo-core[123]: DOWNLOAD_'+event).join('\n')});
    return walk(page,n=>n.tagName==='TBODY').children.map(row=>row.children[3].textContent);
  }
  assert.deepEqual(downloadRows([
    'STARTED resource=subscription attempt=1 attempts=3 received=0 total=unknown cause=NONE',
    'PROGRESS resource=subscription attempt=1 attempts=3 received=0 total=170 cause=NONE',
    'COMPLETE resource=subscription attempt=1 attempts=3 received=170 total=170 cause=NONE'
  ]),['订阅配置：下载完成，共 170 B（未重试）','订阅配置：开始下载']);
  const firstPass=[
    'STARTED resource=subscription attempt=1 attempts=3 received=0 total=unknown cause=NONE',
    'COMPLETE resource=subscription attempt=1 attempts=3 received=170 total=170 cause=NONE'
  ];
  assert.deepEqual(downloadRows([...firstPass,...firstPass]),[
    '订阅配置：下载完成，共 170 B（未重试）','订阅配置：开始下载',
    '订阅配置：下载完成，共 170 B（未重试）','订阅配置：开始下载'
  ],'two independent downloads in the same second are not retries');
  assert.deepEqual(downloadRows(firstPass.map(event=>event+' occurrences=2')),[
    '订阅配置：下载完成，共 170 B（未重试）（已合并 2 条同类记录）','订阅配置：开始下载（已合并 2 条同类记录）'
  ],'legacy merged event counts are separate from attempts');
  assert.deepEqual(downloadRows([
    'RETRY resource=sites attempt=1 attempts=3 received=0 total=unknown cause=TIMEOUT',
    'STARTED resource=sites attempt=2 attempts=3 received=0 total=unknown cause=NONE',
    'PROGRESS resource=sites attempt=2 attempts=3 received=2048 total=4096 cause=NONE',
    'COMPLETE resource=sites attempt=2 attempts=3 received=4096 total=4096 cause=NONE'
  ]),['域名规则：下载完成，共 4 KiB（第 2 次尝试）','域名规则：正在下载（第 2 次尝试），已下载 2 KiB / 4 KiB',
    '域名规则：开始重试（第 2 次尝试）','域名规则：第 1 次尝试失败，准备重试（最多尝试 3 次），下载超时']);
  assert.deepEqual(downloadRows([
    'FAILED resource=subscription attempt=3 attempts=3 received=12 total=unknown cause=INTERRUPTED'
  ]),['订阅配置：下载失败（第 3 次尝试），正文中断，已下载 12 B（总大小未知）']);
  profilesPg.profile=async(action)=>{assert.equal(action.type,'backup');exports++;if(delayRead)await new Promise(r=>finishRead=r);return {explanation:{text:profileText,revision:base}};};
  delayRead=true;const lateRead=click(profilePage,'重新加载');await Promise.resolve();
  codeEditor.value='edited while reading';codeEditor.attrs.input();finishRead();await lateRead;
  assert.equal(codeEditor.value,'edited while reading','late reads preserve newer edits');
  delayRead=false;
  const profileUpload=walk(profilePage,n=>n.tagName==='INPUT' && n.attrs.type==='file');
  await profileUpload.attrs.change({target:{files:[{size:12,name:'example.toml',text:async()=> 'listen=["127.0.0.1:1080"]'}]}});
  assert.equal(codeEditor.value,'listen=["127.0.0.1:1080"]');
  window.confirm=previousConfirm;
  assert.equal(pg.selection('node:PINNED;path:UDP_SEQUENCE_COVERAGE'),'节点 手动固定；协议 UDP 序列覆盖率');
  assert.ok(fs.readFileSync('platforms/openwrt/passgo.rpc','utf8').includes('"test_node":{"node":"","protocol":"","instance":"","generation":""}'));
  assert.ok(JSON.parse(fs.readFileSync('platforms/openwrt/acl.json','utf8'))['luci-app-passgo'].write.ubus.passgo.includes('test_node'));
  assert.ok(JSON.parse(fs.readFileSync('platforms/openwrt/acl.json','utf8'))['luci-app-passgo'].write.ubus.passgo.includes('fetch_profile'));
  assert.ok(JSON.parse(fs.readFileSync('platforms/openwrt/acl.json','utf8'))['luci-app-passgo'].write.ubus.passgo.includes('release_memory'));
  assert.ok(JSON.parse(fs.readFileSync('platforms/openwrt/acl.json','utf8'))['luci-app-passgo'].read.ubus.passgo.includes('core_diagnostics'));
  assert.ok(fs.readFileSync('platforms/openwrt/passgo.rpc','utf8').includes('"release_memory":{"instance":"","generation":""}'));
  const maintenance=new Function('view','pg','editor','E',fs.readFileSync('platforms/openwrt/resources/view/passgo/maintenance.js','utf8'))(view,pg,{load:async()=>({}),render:()=>E('div')},E);
  current={...current,rule_set_count:2,cn_rules_ready:true,rule_update_status:'规则已更新'};
  const beforeRulesLoad=calls.length,loadedRules=await maintenance.load();
  assert.deepEqual(calls.slice(beforeRulesLoad).map(c=>c.method),['status'],'dataset page loads the full rule status');
  const loadedRulesPage=maintenance.render(loadedRules);
  assert.equal(walk(loadedRulesPage,n=>n.textContent==='背压采样时间'),undefined,'internal diagnostics are not rendered on the update page');
  assert.equal(walk(loadedRulesPage,n=>n.tagName==='DETAILS'),undefined,'resource diagnostics are mounted with the help tab');
  walk(loadedRulesPage,n=>n.attrs.role==='tab' && n.textContent==='规则数据集').attrs.click();
  assert.equal(cell(loadedRulesPage,'已加载规则类别'),'2');
  assert.equal(cell(loadedRulesPage,'CN 类别'),'可用');
  assert.equal(cell(loadedRulesPage,'更新状态'),'规则已更新');
  const memoryCore={...current,running:true,generation:7,resources:{memory:{cached_bytes:16384,cache_limit_bytes:131072,in_use_bytes:16384}}};
  let memoryObserved;
  const memoryPg={...pg,mutate:async(name,args,params,observed)=>{assert.equal(name,'release_memory');memoryObserved=observed;return {...memoryCore,resources:{memory:{cached_bytes:0,cache_limit_bytes:131072,in_use_bytes:16384}}};}};
  const memoryView=new Function('view','pg','editor','E',fs.readFileSync('platforms/openwrt/resources/view/passgo/maintenance.js','utf8'))(view,memoryPg,{render:()=>E('div')},E);
  function openResourceDiagnostics(page){
    walk(page,n=>n.attrs.role==='tab' && n.textContent==='使用帮助').attrs.click();
    const panel=walk(page,n=>n.tagName==='DETAILS');assert.ok(!panel.open,'resource diagnostics start collapsed');panel.open=true;panel.ontoggle();return panel;
  }
  const memoryPage=memoryView.render({core:memoryCore});openResourceDiagnostics(memoryPage);await click(memoryPage,'释放空闲内存');
  assert.equal(memoryObserved.generation,7);assert.equal(cell(memoryPage,'缓冲缓存'),'0 B / 128 KiB（独立于 RSS）');
  assert.equal(cell(memoryPage,'缓冲使用中'),'16 KiB');
  const diagnosticsPg={...pg,call:async(name,args)=>{assert.equal(name,'core_diagnostics');assert.deepEqual(args,[memoryCore.instance,'7']);return {...memoryCore,backpressure:{budget_wait_micros:21,transport_send_wait_micros:42,tcp_window_blocked_micros:0,tcp_write_pending_micros:0}};}};
  const diagnosticsView=new Function('view','pg','editor','E',fs.readFileSync('platforms/openwrt/resources/view/passgo/maintenance.js','utf8'))(view,diagnosticsPg,{render:()=>E('div')},E);
  const diagnosticsPage=diagnosticsView.render({core:memoryCore});openResourceDiagnostics(diagnosticsPage);await click(diagnosticsPage,'读取预算与背压');
  assert.equal(cell(diagnosticsPage,'上次读取的预算 / 承载等待 μs'),'21 / 42');
  const paused=maintenance.render({gateway:{version:'0.2.0-test'}});
  walk(paused,n=>n.attrs.role==='tab' && n.textContent==='规则数据集').attrs.click();
  assert.equal(walk(paused,n=>n.tagName==='BUTTON'&&n.textContent==='更新 PGR 数据集').disabled,true);
  assert.ok(walk(paused,n=>n.textContent.includes('不提供自动核心安装')));
  for(const change of ['generation','instance','network_generation']) {
    let finish;
    const old={instance:'a'.repeat(32),generation:1,network_generation:1,running:true,nodes:['one'],protocol_order:['quota'],protocol_catalog:current.protocol_catalog,url_test:{samples:[],total:0},proxy_groups:[]};
    let latest={...old};
    const localPg={...pg,mutate:(method)=>method==='test_node'?new Promise(resolve=>{finish=resolve;}):Promise.resolve(latest)};
    const viewProbe=new Function('view','poll','pg','E',fs.readFileSync('platforms/openwrt/resources/view/passgo/proxies.js','utf8'))(view,poll,localPg,E);
    const probePage=viewProbe.render({core:old});
    walk(probePage,n=>n.attrs.role==='tab' && n.textContent==='按需测量').attrs.click();
    const measure=walk(probePage,n=>n.tagName==='BUTTON' && n.textContent==='测量节点');
    const pending=measure.attrs.click({currentTarget:measure});await Promise.resolve();
    latest={...old,[change]:change==='instance'?'b'.repeat(32):2};
    const applyNew=walk(probePage,n=>n.tagName==='BUTTON' && n.textContent==='应用');
    await applyNew.attrs.click({currentTarget:applyNew});
    finish({snapshot:old,probe:{node:'one',protocol:'quota',carrier:'h2',delay_ms:42}});await pending;
    assert.ok(walk(probePage,n=>n.textContent==='测量结果已过期，请在当前配置与网络下重新测量'),change);
    assert.equal(walk(probePage,n=>n.textContent.includes('42 ms')),undefined,change);
  }
  for(const scenario of ['success','denied','changed']){
    const core={...current,running:true,network_generation:2,protocol_order:['anchor','quota','folio'],protocol_strategy:'auto',url_test:{samples:[],total:0}};
    const seen=[];
    const mock={...pg,mutate:async(method,[node,protocol])=>{
      assert.equal(method,'test_node');seen.push(protocol);
      if(scenario==='denied' && protocol==='quota')throw new Error('PROBE_DENIED');
      return {snapshot:scenario==='changed'?{...core,network_generation:3}:core,
        probe:{node,protocol,carrier:'H3',delay_ms:protocol==='quota'?25:70,cached:protocol==='quota',age_ms:2800}};
    }};
    const probePage=new Function('view','poll','pg','E',fs.readFileSync('platforms/openwrt/resources/view/passgo/proxies.js','utf8'))(view,poll,mock,E).render({core});
    walk(probePage,n=>n.attrs.role==='tab' && n.textContent==='按需测量').attrs.click();
    await click(probePage,'对比全部协议');
    assert.deepEqual(seen,core.protocol_order.slice(0,scenario==='success'?3:scenario==='denied'?2:1));
    assert.ok(walk(probePage,n=>n.textContent.includes(({success:'最低延迟 · 缓存 · 3 秒前',denied:'PROBE_DENIED',changed:'测量结果已过期'})[scenario])));
    assert.equal(!!walk(probePage,n=>n.textContent==='25 ms'),scenario==='success');
  }
  const connections=new Function('view','poll','pg','E',fs.readFileSync('platforms/openwrt/resources/view/passgo/connections.js','utf8'))(view,poll,pg,E);
  {
    const vectors=JSON.parse(fs.readFileSync('crates/control/tests/fixtures/flow-pages.json','utf8'));
    const original=pg.call;
    try {
      for(const item of vectors.cases) {
        const flows=item.ids.map(id=>item.redacted?{id}:{id,endpoints:{}});
        pg.call=async()=>({...item,health:{...vectors.base,...item.health},flows});
        const result=await connections.readPage({core:vectors.base},vectors.requested).then(()=>true,()=>false);
        assert.equal(result,item.valid,item.name);
      }
    } finally {pg.call=original;}
  }
  const flow={id:1,node:'one',protocol:'quota',carrier:'h2',node_family:'ipv4',target_family:'unverified',endpoints:{network:'tcp',ingress:'tun',target:{host:'example.test',port:443},source:{host:'192.0.2.10',port:51234}},application_upload_bytes:1,application_download_bytes:2};
  current={...current,flows:[flow]};
  const beforeConnectionLoad=calls.length,loadedConnections=await connections.load();
  assert.deepEqual(calls.slice(beforeConnectionLoad).map(c=>c.method),['status','flow_page'],'endpoint metadata is explicitly requested on the first page');
  for(const carrier of ['h2','h3','local']){
    const log={...flow,carrier,mode:'stream-dgram',udp:{sent:100,received:93,dropped:7,fair_share_dropped:3,stale_dropped:1},
      datagrams:{sent:888,detail:{needs:3,byte_dropped:11,need_bytes:123}}};
    const pane=connections.render({core:{...current,flows:[log]}});
    const info=walk(pane,n=>n.tagName==='DETAILS');info.open=true;info.ontoggle();
    assert.ok(walk(info,n=>n.textContent==='UDP 业务包 · 回包入队'));
    assert.equal(!!walk(info,n=>n.textContent==='H2 流内封装'),carrier==='h2');
    assert.equal(!!walk(info,n=>n.textContent==='缺口修复 · NEED 字节'),carrier==='h3');
  }
  const table=connections.render(loadedConnections);
  assert.ok(walk(table,n=>n.textContent==='example.test:443'));
  assert.ok(walk(table,n=>n.textContent==='192.0.2.10:51234'));
  assert.ok(walk(table,n=>n.textContent==='TCP · QUOTA · H2'));
  assert.equal(walk(table,n=>/配置版本|无观测|不适用\/未知/.test(n.textContent)),undefined,'ordinary rows omit internal and empty diagnostics');
  const technical=walk(table,n=>n.tagName==='DETAILS');
  assert.equal(technical.children[1].children.length,0,'technical facts are rendered on demand');
  technical.open=true;technical.ontoggle();assert.ok(walk(technical,n=>n.textContent==='到节点'));
  const button=walk(table,n=>n.tagName==='BUTTON' && n.textContent==='关闭连接 1');
  current={...current,flows:[{...flow,application_upload_bytes:4}]};await poll.tick();
  assert.equal(walk(table,n=>n.tagName==='BUTTON' && n.textContent==='关闭连接 1'),button,'refresh must retain focused controls');
  current={...current,instance:'b'.repeat(32)};await poll.tick();
  assert.notEqual(walk(table,n=>n.tagName==='BUTTON' && n.textContent==='关闭连接 1'),button,'restart must discard old flow identity');
  const normalStatus=pg.status;
  for(const failure of [false,true]){
    let release;
    const previous=current;
    pg.status=()=>new Promise((ok,no)=>{release=()=>failure?no(new Error('late')):ok({core:previous});});
    const oldRead=poll.tick();
    current={...current,generation:current.generation+1};
    await click(table,'关闭连接 1');release();await oldRead;
    assert.ok(walk(table,n=>n.textContent==='已读取活动连接'));
    assert.equal(calls.filter(c=>c.method==='flow_page').at(-1).args[2],String(current.generation),'post-close detail read uses the confirmed generation');
  }
  let finishClose;const beforeClose=current;
  pg.status=()=>new Promise(ok=>finishClose=()=>ok({core:beforeClose}));
  const staleFlows=poll.tick();current={...current,flows:[]};
  await click(table,'关闭连接 1');finishClose();await staleFlows;
  assert.equal(walk(table,n=>n.textContent==='关闭连接 1'),undefined,'same-generation close must survive a stale poll');
  pg.status=normalStatus;current=beforeClose;await poll.tick();
  const pathFilter=walk(table,n=>n.tagName==='SELECT');pathFilter.value='direct';pathFilter.onchange();
  assert.equal(walk(table,n=>n.textContent==='关闭连接 1'),undefined);
  pathFilter.value='proxy';pathFilter.onchange();assert.ok(walk(table,n=>n.textContent==='关闭连接 1'));
  current={...current,flows:[flow,{...flow,id:2,node:'second',application_download_bytes:101}]};await poll.tick();
  const order=walk(table,n=>n.tagName==='SELECT' && n.children.some(o=>o.value==='application_download_bytes'));
  order.value='application_download_bytes';order.onchange();
  assert.equal(walk(table,n=>n.tagName==='TABLE').children[1].firstChild.textContent,'2');
  assert.equal(walk(table,n=>n.attrs.type==='search'),undefined,'unnecessary connection search is removed');
  {
    let finish, reads=0;
    const active={...current,flows_next:2};
    const pages=connections.render.call({}, {core:active});
    const before=pg.call;
    pg.call=()=>new Promise(ok=>{reads++;finish=ok;});
    const moving=click(pages,'下一页');
    await Promise.resolve();await poll.tick();
    assert.equal(reads,1);
    finish(flowPageReply({...active,flows_after:2,flows_next:null,flows:[{...flow,id:3,configuration_generation:17}]},[2]));
    await moving;
    assert.ok(walk(pages,n=>n.textContent==='关闭连接 3'));
    assert.equal(walk(pages,n=>n.textContent.includes('配置版本')),undefined,'configuration generations do not clutter connection rows');
    pg.call=before;
  }
  {
    const before=pg.call;
    let finish,detailReads=0;
    current={...current,flows:[flow],flows_after:null,flows_next:null};
    const active=connections.render({core:current}),old=current;
    pg.call=(method,...args)=>method==='flow_page' && ++detailReads===1?new Promise(ok=>{finish=()=>ok(flowPageReply(old,args[0]));}):before(method,...args);
    const pending=poll.tick();await new Promise(setImmediate);
    assert.equal(typeof finish,'function');
    current={...current,flows:[]};await click(active,'关闭连接 1');
    finish();await pending;
    assert.equal(walk(active,n=>n.textContent==='关闭连接 1'),undefined,'late explicit flow metadata cannot resurrect a closed connection');
    pg.call=before;
  }
  const missingReceipt=new Function('rpc','ui','baseclass','E',fs.readFileSync('platforms/openwrt/resources/passgo.js','utf8'))({declare:({method})=>async()=>method==='summary'?{core:{running:false}}:{version:1}},ui,view,E);
  await assert.rejects(missingReceipt.profile({type:'save'}),/结果未知/);
  await assert.rejects(missingReceipt.call('credentials'),/未取得操作回执/);
  await assert.rejects(missingReceipt.mutate('set',[],[],current),/回执缺失/);
  const transferCalls=[];
  let wrong=false;
  const transport={declare:({method})=>async(input)=>{
    if(method==='summary')return {core:{running:false}};
    const a=JSON.parse(input).action;transferCalls.push(a.type);
    if(a.type==='export_chunk')return {version:1,explanation:{revision:base,sha256:require('node:crypto').createHash('sha256').update('abcd').digest('hex'),offset:a.offset,next:a.offset+2,total:4,text:a.offset===0?'ab':'cd'}};
    return {version:1,outcome:a.type==='save'?'saved':'read_only',profile:{revision:wrong && a.type==='inspect_page'?'changed':'same',offset:a.offset||0,total:2,fields:[{key:a.offset?'b':'a'}],nodes:[]}};
  }};
  const transfer=new Function('rpc','ui','baseclass','E',fs.readFileSync('platforms/openwrt/resources/passgo.js','utf8'))(transport,ui,{extend:x=>x},E);
  assert.equal((await transfer.profile({type:'inspect'})).profile.fields.length,2);
  assert.equal((await transfer.profile({type:'backup'})).explanation.text,'abcd');
  const abort=new AbortController(),beforeChunks=transferCalls.length;
  await assert.rejects(transfer.profile({type:'backup'},{signal:abort.signal,progress(){abort.abort();}}),/取消/);
  assert.equal(transferCalls.length-beforeChunks,1,'no more chunk RPCs after cancellation');
  wrong=true;await assert.rejects(transfer.profile({type:'save'}),/保存已确认/);
  assert.equal(transferCalls.filter(t=>t==='save').length,1);
  let received='',uploadCalls=0;
  const uploader={declare:()=>async(input)=>{
    assert.ok(new TextEncoder().encode(JSON.stringify({text:input})).length<=65536);
    const a=JSON.parse(input).action;assert.equal(a.type,'import_chunk');
    assert.equal(a.offset,new TextEncoder().encode(received).length);received+=a.text;uploadCalls++;
    const next=new TextEncoder().encode(received).length;
    return {version:1,explanation:{upload:'c'.repeat(32),next,total:a.total,preview:next===a.total?{revision:'old',candidate_sha256:'d'.repeat(64)}:null}};
  }};
  const uploadApi=new Function('rpc','ui','baseclass','E',fs.readFileSync('platforms/openwrt/resources/passgo.js','utf8'))(uploader,ui,{extend:x=>x},E);
  const large='界🧭'.repeat(20000);
  const staged=await uploadApi.stageImport(large);
  assert.equal(received,large);assert.ok(uploadCalls>1);assert.equal(staged.preview.revision,'old');
  await assert.rejects(uploadApi.stageImport('a'.repeat(1048577)),/1 MiB/);
  const edits=[];
  const profile={revision:'original',fields:[{key:'dns.cache_capacity',label:'缓存',group:'DNS',value:'0',boolean:false}],nodes:[]};
  const editorPg={...pg,profile:async(action)=>{
    edits.push(action);
    return action.type==='preview'?{explanation:{impact:'下次启动生效',changes:[{label:'缓存',before:'0',after:'42'}]}}:{profile};
  }};
  const loadEditor=new Function('baseclass','pg','E',fs.readFileSync('platforms/openwrt/resources/passgo_editor.js','utf8'));
  const editor=loadEditor(view,editorPg,E),cache=n=>n.id?.endsWith('-dns.cache_capacity');
  const form=editor.render({profile},null,{cacheRows:{'DNS':()=>[pg.setting('清理 DNS 缓存',E('button',{},'清理'))]}});
  const cacheSetting=walk(form,n=>n.attrs.class==='pg-setting-row' && n.children[0]?.textContent==='清理 DNS 缓存');
  assert.equal(cacheSetting.parent.tagName,'DETAILS','cache action belongs inside the DNS settings group');
  walk(form,cache).value='42';
  const save=walk(form,n=>n.tagName==='BUTTON' && n.textContent==='保存配置');
  global.window={confirm:()=>false};await save.attrs.click({currentTarget:save});
  assert.deepEqual(edits.map(e=>e.type),['preview'],'cancelled preview must not save');
  global.window.confirm=()=>true;await save.attrs.click({currentTarget:save});
  assert.deepEqual(edits.map(e=>e.type),['preview','preview','save']);
  assert.equal(Object.keys(edits[2].values).length,1);assert.equal(edits[2].revision,'original');assert.equal(edits[2].values['dns.cache_capacity'],'42');
{
const draftActions=[];
let draftData,certificateNote;
const privateEditor=loadEditor(view,{...pg,profile:async action=>{
 draftActions.push(action);
 switch(action.type){
 case 'read_draft':return {explanation:draftData};
 case 'save_draft':draftData={...action,state:'available'};return {outcome:'draft_saved'};
 case 'clear_draft':draftData=null;return {outcome:'draft_cleared'};
 case 'preview_ca':return {explanation:{sha256:receipt}};
 default:return {profile:nodeProfile};
 }
}},E);
const draftProfile=schema({revision:'original',fields:[...profile.fields,{key:'dns.secret',label:'密钥',value:'',input:'password',group:'DNS'}]});
const diskForm=privateEditor.render({profile:draftProfile});
walk(diskForm,cache).value='256';
walk(diskForm,n=>n.id?.endsWith('-dns.secret')).value='private';
await click(diskForm,'暂存本组');assert.deepEqual(draftData.values,{'dns.cache_capacity':'256'});
const recovered=privateEditor.render({profile:draftProfile});
draftData.stale=true;await click(recovered,'恢复本组');assert.equal(walk(recovered,cache).value,'0');
draftData.stale=false;await click(recovered,'恢复本组');assert.equal(walk(recovered,cache).value,'256');
walk(recovered,cache).value='42';await click(recovered,'恢复本组');assert.equal(walk(recovered,cache).value,'42');
await click(recovered,'清除配置草稿');assert.equal(draftData,null);assert.equal(walk(recovered,cache).value,'42');
const nodeProfile=schema({revision:base,fields:[{key:'nodes.0.name',label:'名称',group:'节点',value:'node-A'}]});
const nodeForm=privateEditor.render({profile:nodeProfile},s=>s==='nodes',{nodes:true});
await click(nodeForm,'编辑');
const nodeFile=walk(nodeForm,n=>n.attrs['aria-label']==='节点公开证书');
nodeFile.files=[{size:16385}];await click(nodeForm,'导入证书');
assert.equal(draftActions.at(-1).type,'clear_draft');
nodeFile.files=[{size:2,arrayBuffer:async()=>new Uint8Array([1,255]).buffer}];
window.confirm=note=>{certificateNote=note;return true;};
await click(nodeForm,'导入证书');
assert.ok(certificateNote.includes(receipt) && certificateNote.includes('node-A'));
assert.deepEqual(draftActions.at(-1),{type:'import_ca',revision:base,node:'node-A',certificate:'01ff'});
await click(nodeForm,'清除证书');
assert.deepEqual(draftActions.at(-1),{type:'clear_ca',revision:base,node:'node-A'});
window.confirm=()=>true;
}
  const ownForm=loadEditor(view,{...pg,profile:async action=>action.type==='preview'?{explanation:{valid:true,impact:'preview',changes:[]}}:{profile:{...profile,revision:'saved'}}},E).render({profile:schema({...profile})});
  walk(ownForm,cache).value='42';await click(ownForm,'保存配置');
  assert.equal(ownForm.pgRevision(),'saved','cache clearing uses the editor-confirmed revision after its own save');
  let completeSave;
  const lateEditor=loadEditor(view,{...editorPg,profile:async(a)=>{
    if(a.type==='save')return new Promise(resolve=>{completeSave=()=>resolve({profile});});
    return editorPg.profile(a);
  }},E);
  const lateForm=lateEditor.render({profile});const editing=walk(lateForm,cache);editing.value='42';
  const lateSave=walk(lateForm,n=>n.tagName==='BUTTON' && n.textContent==='保存配置');
  const inFlight=lateSave.attrs.click({currentTarget:lateSave});
  for(let i=0;i<10 && !completeSave;i++)await Promise.resolve();
  assert.ok(completeSave);editing.value='99';completeSave();await inFlight;
  assert.equal(walk(lateForm,cache),editing,'late confirmation must preserve the focused control');
  assert.equal(editing.value,'99','late confirmation must preserve the newer draft');
  let commitRestore;
  const history=loadEditor(view,{...pg,profile:async a=>{
    if(a.type==='history')return {explanation:[{revision:'older'}]};
    if(a.type==='restore' && !a.expected_revision)return {explanation:{revision:profile.revision,impact:{note:'preview'}}};
    if(a.type==='restore')return new Promise(resolve=>commitRestore=resolve);
    return {profile};
  }},E).render({profile});
  await click(history,'配置备份');const restoring=click(history,'预览历史 older');
  for(let i=0;i<10 && !commitRestore;i++)await Promise.resolve();
  walk(history,cache).value='99';commitRestore();await restoring;
  assert.equal(walk(history,cache).value,'99','restore must preserve newer drafts');
  for(const file of fs.readdirSync('platforms/openwrt/resources/view/passgo'))new Function(fs.readFileSync('platforms/openwrt/resources/view/passgo/'+file,'utf8'));
  const splitProfile={revision:'split',fields:[
    {key:'dns.real_ip_suffixes',label:'真实 IP 后缀 · 1',group:'DNS 例外',value:'lan\nlocal',input:'lines',boolean:false},
    {key:'dns.real_ip_suffixes.1',label:'真实 IP 后缀 · 2',group:'DNS 例外',value:'',input:'lines',boolean:false}
  ]};
  const splitEdits=[];
  const splitEditor=loadEditor(view,{...pg,profile:async action=>{
    splitEdits.push(action);return action.type==='preview'?{explanation:{valid:true,impact:'preview',changes:[]}}:{profile:splitProfile};
  }},E);
  const splitForm=splitEditor.render({profile:splitProfile});
  const merged=walk(splitForm,n=>n.tagName==='TEXTAREA');
  assert.equal(merged.value,'lan\nlocal');
  let textareas=0;(function count(node){if(node.tagName==='TEXTAREA')textareas++;node.children.forEach(count);})(splitForm);
  assert.equal(textareas,1,'DNS storage segments are shown as one logical list');
  merged.value='lan\nlocal\nexample.test';window.confirm=()=>true;
  await click(splitForm,'保存配置');
  assert.equal(splitEdits.at(-1).values['dns.real_ip_suffixes'],'lan\nlocal\nexample.test');
  assert.equal(splitEdits.at(-1).values['dns.real_ip_suffixes.1'],undefined,'unchanged empty storage segment is not submitted');
  const nodeProfile={revision:'nodes',fields:[
    {key:'nodes.0.name',label:'节点名称',group:'节点 1',value:'primary',boolean:false},
    {key:'nodes.0.host',label:'服务器地址',group:'节点 1',value:'example.test',boolean:false},
    {key:'nodes.0.port',label:'端口',group:'节点 1',value:'443',boolean:false},
    {key:'nodes.0.protocol_ports.'+current.protocol_catalog[0].key,label:'协议专用端口',group:'节点 1',value:'8443,10000-10002',boolean:false},
    {key:'nodes.1.name',label:'节点名称',group:'节点 2',value:'',boolean:false}
  ]};
  const nodeForm=loadEditor(view,pg,E).render({profile:schema(nodeProfile)},s=>s==='nodes',{nodes:true});
  assert.equal(walk(nodeForm,n=>n.textContent==='节点 2'),undefined,'unused node slots are not visible');
  assert.ok(walk(nodeForm,n=>n.textContent==='primary'),'the actual node appears in the table');
  await click(nodeForm,'编辑');
  assert.ok(walk(nodeForm,n=>n.tagName==='INPUT' && n.value==='primary'),'edit opens one real node');
  const advancedNode=walk(nodeForm,n=>n.tagName==='DETAILS' && n.children[0].textContent==='高级设置');
  assert.equal(advancedNode.open,false,'protocol-specific ports start in the advanced section');
  assert.ok(walk(advancedNode,n=>n.tagName==='INPUT' && n.value==='8443,10000-10002'),'protocol ports stay available without protocol-name assumptions');
  const groupProfile=schema({revision:'groups',fields:[{key:'proxy_groups.0.name',label:'组名',group:'Translated group',value:'primary-group',boolean:false,input:'text'}],nodes:[]});
  const groupForm=loadEditor(view,pg,E).render({profile:groupProfile},s=>s==='proxy_groups');
  assert.ok(walk(groupForm,n=>n.tagName==='INPUT' && n.value==='primary-group'),'group fields stay reachable independently of localized labels');
  for(const section of ['subscription','profile_source']) {
    const removalProfile=schema({revision:'removal',fields:[{key:section+'.enabled',label:'启用',group:'Translated section',value:'true',boolean:true,input:'boolean'}],nodes:[]});
    let saved;
    const removalForm=loadEditor(view,{...pg,profile:async action=>{if(action.type==='preview')return {explanation:{valid:true,impact:'preview',changes:[]}};saved=action;return {profile:removalProfile};}},E).render({profile:removalProfile},s=>s===section);
    walk(removalForm,n=>n.tagName==='INPUT').checked=false;
    await click(removalForm,'保存配置');
    assert.deepEqual(saved.confirm_remove,[section]);
  }
  console.log('LuCI mappings, observed revisions, stable rows, restart identities and syntax passed');
})().catch(error=>{console.error(error);process.exitCode=1;});
