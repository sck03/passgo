'use strict';
'require view';
'require poll';
'require passgo as pg';
return view.extend({
    load:function(){return Promise.all([pg.status(),pg.preflight().catch(function(){return {};})]).then(function(v){v[0].saved=v[1];return v[0];});},
    render:function(value){
        var c=value.core || {}, modeRows=[], nodeRows=[], protocolRows=[], networkRows=[], measureRows=[];
        var confirmed=E('span',{'class':'pg-count','role':'status'},'核心版本 '+(c.generation || '未知'));
        var strategyOptions=[['manual','手动选择'],['fallback','按顺序回退'],['urltest','按需测速'],['auto','自动选择']];
        function strategyLabel(value){
            var key=pg.strategyKey(value);
            var match=strategyOptions.find(function(item){return item[0]===key;});
            return match ? match[1] : (value || '未知');
        }
        var fields=[], busy=false, epoch=0, stale=false;
        var values={routing:s=>[s.routing_profile],mode:s=>[s.outbound_mode],node:s=>[s.nodes?.[0],pg.strategyKey(s.node_strategy)],
            protocol:s=>[s.protocol_order?.[0]?.toLowerCase(),pg.strategyKey(s.protocol_strategy)],
            family:s=>[s.node_family],adaptive:s=>[String(s.adaptive_upload)],limit:s=>[s.upload_bytes_per_second]};
        function sync(){
            fields.forEach(function(f){f.button.disabled=busy || stale || !c.instance || f.conflict || !f.controls[0].value;});
        }
        function publish(next,source,submitted){
            var changed=next.instance!==c.instance || next.generation!==c.generation;
            var resetProbe=changed || next.network_generation!==c.network_generation || next.running!==c.running || !!c.url_test!==!!next.url_test;
            stale=stale || !next.instance || (c.instance && next.instance!==c.instance) ||
                JSON.stringify((next.nodes || []).slice().sort())!==JSON.stringify((c.nodes || []).slice().sort()) ||
                JSON.stringify(groupMembers(next))!==JSON.stringify(groupMembers(c));
            c=next;
            fields.forEach(function(f){
                if(f.capture()!==f.base && (f!==source || f.capture()!==submitted)){
                    if(changed || f===source)f.conflict=true;
                    return;
                }
                if(!stale)f.reset();
            });
            var conflicts=fields.filter(f=>f.conflict).map(f=>f.label);
            confirmed.textContent=stale?'实例或节点集合已改变，草稿已保留，请重新载入页面。':'核心已确认 · 版本 '+c.generation+(conflicts.length?' · 草稿基准已变化：'+conflicts.join('、')+'。请核对或恢复核心值。':'');
            selection.textContent=c.selection_policy || '未取得选路说明';
            drawMeasurements(resetProbe);drawPaths();sync();
        }
        function groupMembers(s){return (s.proxy_groups || []).map(g=>[g.name,g.strategy,g.member_indices.map(i=>s.nodes[i])]);}
        function bind(label,controls,read,args,caption){
            var f={label:label,controls:controls,capture:()=>JSON.stringify(controls.map(x=>x.type==='checkbox'?x.checked:x.value)),conflict:false};
            f.reset=function(){
                read(c).forEach(function(value,i){
                    if(value==null || value==='')return;
                    if(controls[i].type==='checkbox')controls[i].checked=value==='true';
                    else controls[i].value=String(value);
                });
                f.base=f.capture();f.observed=c;f.conflict=false;
            };
            f.base=f.capture();f.observed=c;
            f.button=pg.button(caption || '应用',async function(){
                var submitted=f.capture();busy=true;epoch++;sync();
                try {
                    var result=await pg.mutate('set',args(),['kind','value','strategy'],f.observed);
                    publish(result,f,submitted);pg.confirmed();
                } catch(error){
                    f.conflict=true;
                    try {publish((await pg.status()).core || {});}catch(_){stale=true;drawMeasurements(true);confirmed.textContent='核心状态未知，草稿已保留，请重新载入页面。';}
                    throw error;
                } finally {busy=false;sync();}
            },'pg-action pg-save',()=>!busy && !stale && !!c.instance && !f.conflict && !!controls[0].value);
            f.button.title=label+'：应用到运行中的核心';
            controls.forEach(control=>control.oninput=sync);
            fields.push(f);return f.button;
        }
        function add(target,label,kind,choices,current,strategy,hint){
            var select=pg.select(choices,current), controls=[select];
            select.className+=' pg-control';
            if(strategy) {
                var policy=pg.select(strategyOptions,pg.strategyKey(strategy));
                policy.className+=' pg-control';
                policy.setAttribute('aria-label',kind==='node'?'节点选择策略':'协议选择策略');
                controls.push(policy);
            }
            var button=bind(label,controls,values[kind],()=>[kind,select.value,policy?.value || '']);
            target.push(pg.setting(label,controls.concat(button),hint));
        }

        add(modeRows,'默认出站','mode',[['rule','按规则'],['global','全局代理'],['direct','直连']],c.outbound_mode,null,'切换模式不会改写规则文件。');
        add(modeRows,'中国大陆流量','routing',[['bypass-cn','绕过中国大陆（大陆直连）'],['proxy-all','全部通过代理'],['balanced','按默认规则处理']],
            c.routing_profile || value.saved?.routing_profile,null,'中国大陆直连使用内置 CN 规则；显式规则优先。切换只影响新连接，启动后由核心确认。');
        add(nodeRows,'默认节点','node',(c.nodes || []).map(function(n){return[n,n];}),(c.nodes || [])[0],c.node_strategy || 'fallback');
        if(c.proxy_groups?.length)nodeRows.push(E('h3',{'class':'pg-group-title'},'命名组'));
        (c.proxy_groups || []).forEach(function(group){
            var members=(group.member_indices || []).map(function(i){return c.nodes[i];});
            if(group.strategy!=='manual') {
                nodeRows.push(pg.setting(group.name,E('span',{'class':'pg-tag'},[strategyLabel(group.strategy)]),
                    '成员顺序：'+(members.join(' → ') || '无')));
                return;
            }
            var select=pg.select(members.map(function(n){return[n,n];}),c.nodes[group.selected_index]);
            select.className+=' pg-control';
            var read=s=>[s.nodes[s.proxy_groups.find(g=>g.name===group.name).selected_index]];
            nodeRows.push(pg.setting(group.name,[select,bind(group.name,[select],read,()=>['group',group.name,select.value],'应用组选择')]));
        });

        add(protocolRows,'默认协议','protocol',['anchor','quota','folio'].map(function(n){return[n,n.toUpperCase()];}),String((c.protocol_order || [])[0] || '').toLowerCase(),c.protocol_strategy || 'fallback','协议与节点是两层选择；不满足业务硬性要求的路径会先被排除。');
        add(networkRows,'到节点地址族','family',[['auto','自动'],['ipv4-only','仅 IPv4'],['ipv6-only','仅 IPv6']],c.node_family,null,'改变后仅影响新建连接。');
        var adaptive=E('input',{type:'checkbox',checked:c.adaptive_upload?'':null});
        var adaptiveButton=bind('大流自适应退让',[adaptive],values.adaptive,()=>['adaptive',String(adaptive.checked),'']);
        networkRows.push(pg.setting('大流自适应退让',[adaptive,adaptiveButton],'触发时优先让出共享上行，不改变预算上限。'));

        var measuring=false, samples=E('div');
        var probeNode=pg.select((c.nodes || []).map(function(n){return[n,n];}),(c.nodes || [])[0]);
        var probeProtocol=pg.select(['anchor','quota','folio'].map(function(n){return[n,n.toUpperCase()];}),'quota');
        probeNode.className+=' pg-control';probeProtocol.className+=' pg-control';
        probeNode.setAttribute('aria-label','测速节点');probeProtocol.setAttribute('aria-label','测速协议');
        var probeResult=E('p',{'class':'pg-status-note','role':'status','aria-live':'polite'});
        function canMeasure(){return !!(!measuring && !stale && c.instance && c.running && c.url_test && probeNode.value);}
        var measure=pg.button('测量节点',async function(){
            var observed=c;measuring=true;
            try {
                var r=await pg.mutate('test_node',[probeNode.value,probeProtocol.value],['node','protocol'],c);
                var snapshot=r.snapshot;
                if(stale || !c.running || !c.url_test || !snapshot || snapshot.instance!==observed.instance || snapshot.generation!==observed.generation || snapshot.network_generation!==observed.network_generation || snapshot.instance!==c.instance || snapshot.generation!==c.generation || snapshot.network_generation!==c.network_generation) {
                    probeResult.textContent='测量结果已过期，请在当前配置与网络下重新测量';return;
                }
                if(observed===c && snapshot.url_test)publish(snapshot);
                var p=r.probe || {};probeResult.textContent=p.delay_ms!=null ? p.node+' / '+p.protocol+' / '+p.carrier+' · '+p.delay_ms+' ms（'+(p.cached?'缓存结果':'本次测量')+'，来源：'+(p.source||'未知')+'，返回时样本年龄 '+(p.age_ms||0)+' ms；HTTP 响应不代表原生 UDP 质量）' : '未返回测量结果';
            } finally {measuring=false;}
        },'pg-action pg-play pg-primary',canMeasure);
        measureRows.push(pg.setting('测量路径',[probeNode,probeProtocol,measure],'仅请求已配置的测试地址，不进行空闲探测。'),probeResult,samples);
        function drawMeasurements(reset){
            measure.disabled=!canMeasure();
            if(reset)probeResult.textContent=stale?'核心状态已变化':!c.url_test?'测速不可用：未配置 URLTest。':!c.running?'核心未运行。':'';
            var test=c.url_test;
            if(stale || !test){samples.replaceChildren();return;}
            var rows=test.samples || [];
            samples.replaceChildren(E('div',{'class':'pg-list-head'},[E('h3',{},'测量样本'),E('span',{'class':'pg-count'},
                rows.length+'/'+test.total+' · 缓存 '+test.interval_secs+' 秒 · 容差 '+test.tolerance_ms+' ms')]),
                rows.length?pg.grid('测量样本',['节点','协议 / 承载','延迟','样本时长','状态','来源 / 原因'],rows.map(function(p){
                    return [p.node,p.protocol+' / '+p.carrier,p.delay_ms==null?'未测得':p.delay_ms+' ms',p.age_ms==null?'测量中':p.age_ms+' ms',
                        p.fresh?'读取时有效':'过期或未完成',(p.source || '未知')+' / '+(p.reason || '—')];
                })):E('p',{'class':'pg-empty'},'暂无测量样本'));
        }
        drawMeasurements(true);

        var limit=E('input',{type:'number',min:1024,max:1000000000,value:c.upload_bytes_per_second || 2500000,'class':'pg-control'});
        networkRows.push(pg.setting('共享上行限额 B/s',[limit,bind('上行限额',[limit],values.limit,()=>['limit',limit.value,''])],'三种协议共享总上限；全网整形由系统 SQM 管理。'));

        var capability=E('div'), expires=0;
        function drawPaths(){
            expires=0;
            var paths=(c.paths || []).map(function(p){
                if(p.verified_seconds_ago!=null && p.verified_seconds_ago<5)expires=Math.min(expires || Infinity,performance.now()+1000*(5-p.verified_seconds_ago));
                var support=v=>v==null?'未验证':v?'支持':'不支持';
                var details=E('details',{},[E('summary',{},'能力详情'),pg.table([
                    ['Folio 修复',support(p.folio_repair)],['Anchor 续接',support(p.anchor_resume)],
                    ['UDP 原因',p.udp_reason || '未测量'],['路径原因',p.reason]
                ])]);
                return [p.node,p.carrier+' / '+p.node_family,(p.protocols || []).join(' / ') || '未知',support(p.native_udp),
                    [p.native_payload,p.reliable_payload].map(n=>n==null?'未知':n+' B').join(' / '),
                    p.verified_seconds_ago==null?'未测量':p.verified_seconds_ago+' 秒前',details];
            });
            capability.replaceChildren(paths.length?pg.grid('候选路径能力',['节点','承载 / 地址族','对端协议','原生 UDP','原生 / 可靠载荷','最近验证','详情'],paths):E('p',{'class':'pg-empty'},'暂无路径观测'));
        }
        drawPaths();
        poll.add(function(){if(expires && performance.now()>=expires){expires=0;capability.replaceChildren(E('p',{},'路径观测已过期，请重新读取。'));}return Promise.resolve();},1);
        var refresh=pg.button('读取当前策略与路径',async function(){
            var start=epoch,next=await pg.status();
            if(start===epoch && !busy && !stale)publish(next.core || {});
        },'pg-action pg-refresh');
        var reset=pg.button('恢复核心值',function(){
            if(stale || busy || !window.confirm('放弃所有策略草稿，恢复已读取的核心值？'))return;
            fields.forEach(f=>f.reset());sync();confirmed.textContent='核心版本 '+c.generation;
        },'pg-action pg-reset');
        var selection=E('p',{'class':'pg-status-note'},[c.selection_policy || '请刷新核心以查看选路说明']);

        return pg.page('代理设置',null,[
            pg.section('出站与节点','策略更新只影响新连接，规则指定的出口优先。',modeRows.concat(nodeRows)),
            pg.section('协议与网络',null,protocolRows.concat(networkRows)),
            pg.section('按需测量',null,measureRows.concat(E('details',{'class':'pg-fold'},[E('summary',{},'选路依据'),selection]))),
            pg.section('候选路径能力','“未知”表示尚未验证，不代表该节点故障；原生数据报和可靠载荷是不同能力。',capability)
        ],E('div',{'class':'pg-approval'},[confirmed,refresh,reset]));
    },handleSaveApply:null,handleSave:null,handleReset:null
});
