'use strict';
'require view';
'require poll';
'require passgo as pg';
return view.extend({
    load:function(){return Promise.all([pg.status(),pg.configuration().catch(function(){return {};})]).then(function(v){v[0].saved=v[1];return v[0];});},
    render:function(value){
        var c=value.core || {}, modeRows=[], nodeRows=[], protocolRows=[], networkRows=[], measureRows=[];
        function protocolOption(p){
            var choice=p.selection;
            var status=choice?.selectable?(choice.enabled?'已启用':'可添加并启用'):
                choice?.reason==='PROTOCOL_PORTS_REQUIRED'?'不可选，需先补全节点专用端口':'当前不可选，请检查配置';
            return [p.key,p.label+' · '+status,choice?.selectable?null:status];
        }
        var protocolOptions=(c.protocol_catalog || []).map(protocolOption);
        var catalogueBody=E('dl');
        function updateCatalogue(snapshot){
            var items=snapshot.protocol_catalog || [];
            catalogueBody.replaceChildren(...items.flatMap(p=>[
                E('dt',{},protocolOption(p)[1]),E('dd',{},p.description || '暂无说明')
            ]));
        }
        function selectable(key){
            return c.protocol_catalog?.some(p=>p.key===key && p.selection?.selectable===true);
        }
        var confirmed=E('span',{'class':'pg-count','role':'status'},'核心版本 '+(c.generation || '未知'));
        var strategyOptions=(c.strategy_catalog || []).map(item=>[item.key,item.label,item.unavailable]);
        function strategyLabel(value){
            var key=pg.strategyKey(value);
            var match=strategyOptions.find(function(item){return item[0]===key;});
            return match ? match[1] : (value || '未知');
        }
        var fields=[], busy=false, epoch=0, stale=false;
        var locked=pg.transition(value.gateway);
        var values={routing:s=>[s.routing_profile],mode:s=>[s.outbound_mode],node:s=>[s.nodes?.[0],pg.strategyKey(s.node_strategy)],
            protocol:s=>[s.protocol_order?.[0]?.toLowerCase(),pg.strategyKey(s.protocol_strategy)],
            family:s=>[s.node_family],adaptive:s=>[String(s.adaptive_upload)]};
        function sync(){
            fields.forEach(f=>{f.button.disabled=!f.enabled();});
            if(unit)unit.disabled=busy || limit.value!==selectedRate(c)?.value;
        }
        function publish(next,source,submitted){
            var changed=next.instance!==c.instance || next.generation!==c.generation;
            var resetProbe=changed || next.network_generation!==c.network_generation || next.running!==c.running || !!c.url_test!==!!next.url_test;
            stale=stale || !next.instance || (c.instance && next.instance!==c.instance) ||
                JSON.stringify((next.nodes || []).slice().sort())!==JSON.stringify((c.nodes || []).slice().sort()) ||
                JSON.stringify(next.strategy_catalog)!==JSON.stringify(c.strategy_catalog) ||
                JSON.stringify(groupMembers(next))!==JSON.stringify(groupMembers(c));
            if(!stale && JSON.stringify(c.protocol_catalog)!==JSON.stringify(next.protocol_catalog)){
                var prior=protocolInput.value;
                protocolOptions=(next.protocol_catalog || []).map(protocolOption);
                protocolInput.replaceChildren(...protocolOptions.map(([key,label,reason])=>
                    E('option',{value:key,disabled:reason?'':null,title:reason},label)));
                protocolInput.value=prior;
                updateCatalogue(next);
            }
            if(changed){
                var options=measurementOptions(next), previous=probeProtocol.value;
                probeProtocol.replaceChildren(...options.map(([key,label])=>E('option',{value:key},label)));
                probeProtocol.value=options.some(([key])=>key===previous)?previous:(options[0]?.[0] || '');
            }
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
            drawMeasurements(resetProbe);sync();
        }
        function groupMembers(s){return (s.proxy_groups || []).map(g=>[g.name,g.strategy,g.member_indices.map(i=>s.nodes[i])]);}
        function bind(label,controls,read,args,caption,valid){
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
            f.enabled=()=>!locked && !busy && !stale && !!c.instance && !f.conflict && !!controls[0].value && (!valid || valid());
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
            },'pg-action pg-save',f.enabled);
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
            var valid=kind==='protocol'?()=>selectable(select.value):null;
            var button=bind(label,controls,values[kind],()=>[kind,select.value,policy?.value || ''],null,valid);
            select.setAttribute('aria-label',label);
            target.push(pg.setting(label,controls.concat(button),hint));
            return select;
        }

        add(modeRows,'默认出站','mode',[['rule','按规则'],['global','全局代理'],['direct','直连']],c.outbound_mode,null,'切换模式不会改写规则文件。');
        add(modeRows,'中国大陆流量','routing',[['bypass-cn','绕过中国大陆（大陆直连）'],['proxy-all','全部通过代理'],['balanced','按默认规则处理']],
            c.routing_profile || value.saved?.routing_profile,null,'中国大陆直连使用内置 CN 规则；显式规则优先。切换只影响新连接，启动后由核心确认。');
        add(nodeRows,'默认节点','node',(c.nodes || []).map(function(n){return[n,n];}),(c.nodes || [])[0],c.node_strategy || 'fallback');
        strategyOptions.forEach(function(item){
            if(item[2])nodeRows.push(E('p',{'class':'pg-status-note'},[item[1]+' · '+item[2]+' ',E('a',{href:L.url('admin','services','passgo','profiles')},'打开配置')]));
        });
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

        var protocolInput=add(protocolRows,'默认协议','protocol',protocolOptions,String((c.protocol_order || [])[0] || '').toLowerCase(),c.protocol_strategy || 'auto','推荐自动选择：按真实业务响应、有效速率及失败情况选择新连接，保留冷却和切换容差。按需测速向配置的 URL 发送请求，比较响应延迟；需要 URLTest 设置。两者均先检查业务要求，已有连接保持原路径。');
        add(networkRows,'到节点地址族','family',[['auto','自动'],['ipv4-only','仅 IPv4'],['ipv6-only','仅 IPv6']],c.node_family,null,'改变后仅影响新建连接。');
        var adaptive=E('input',{type:'checkbox',checked:c.adaptive_upload?'':null});
        var adaptiveButton=bind('大流自适应退让',[adaptive],values.adaptive,()=>['adaptive',String(adaptive.checked),'']);
        networkRows.push(pg.setting('大流自适应退让',[adaptive,adaptiveButton],'触发时优先让出共享上行，不改变预算上限。'));

        var measuring=false, samples=E('div'),comparison=E('div',{'class':'pg-protocol-comparison'});
        var probeNode=pg.select((c.nodes || []).map(function(n){return[n,n];}),(c.nodes || [])[0]);
        function measurementOptions(snapshot){
            return (snapshot.protocol_order || []).map(function(key){
                key=key.toLowerCase();
                return [key,snapshot.protocol_catalog?.find(p=>p.key===key)?.label || key];
            });
        }
        var probeProtocol=pg.select(measurementOptions(c),String((c.protocol_order || [])[0] || '').toLowerCase());
        probeNode.className+=' pg-control';probeProtocol.className+=' pg-control';
        probeNode.setAttribute('aria-label','测速节点');probeProtocol.setAttribute('aria-label','测速协议');
        var probeResult=E('p',{'class':'pg-status-note','role':'status','aria-live':'polite'});
        function canMeasure(){return !!(!measuring && !stale && c.instance && c.running && c.url_test && probeNode.value && probeProtocol.value);}
        function controls(){
            measure.disabled=compare.disabled=!canMeasure();
            probeNode.disabled=probeProtocol.disabled=measuring;
        }
        function sameState(a,b){
            return b && a.instance===b.instance && a.generation===b.generation && a.network_generation===b.network_generation;
        }
        async function runMeasurements(all){
            if(!canMeasure())return;
            var observed=c,node=probeNode.value,results=[];
            var protocols=all?(c.protocol_order || []).map(p=>p.toLowerCase()):[probeProtocol.value];
            measuring=true;controls();comparison.replaceChildren();
            try {
                // The router serializes test_node. Stop on denial, a changed state or an uncertain result.
                for(var protocol of protocols){
                    probeResult.textContent='正在测量 '+node+' / '+protocol.toUpperCase()+'…';
                    var r=await pg.mutate('test_node',[node,protocol],['node','protocol'],observed);
                    if(stale || !c.running || !c.url_test || !sameState(observed,c) || !sameState(observed,r.snapshot)){
                        probeResult.textContent='测量结果已过期，请在当前配置与网络下重新测量';return;
                    }
                    var p=r.probe;
                    if(!p || p.node!==node || p.protocol?.toLowerCase()!==protocol || !Number.isSafeInteger(p.delay_ms) || p.delay_ms<0)
                        throw new Error('未收到匹配的测量结果');
                    if(r.snapshot.url_test)publish(r.snapshot);
                    results.push(p);
                }
                var lowest=Math.min(...results.map(p=>p.delay_ms));
                comparison.replaceChildren(...results.map(function(p){
                    var best=results.length>1 && p.delay_ms===lowest;
                    return E('div',{'class':'pg-check-card','data-state':best?'ok':'sample'},[
                        E('div',{'class':'pg-check-name'},[p.protocol+' / '+p.carrier]),
                        E('strong',{},[p.delay_ms+' ms']),
                        E('small',{},[(best?'最低延迟 · ':'')+(p.cached?'缓存 · '+Math.ceil(p.age_ms/1000)+' 秒前':'本次测量')])
                    ]);
                }));
                probeResult.textContent=node+' · 当前协议策略为'+strategyLabel(c.protocol_strategy)+'。结果仅供对比，不修改策略。';
            } catch(error){
                probeResult.textContent='测量中止 · '+error.message;
            } finally {measuring=false;controls();}
        }
        var measure=pg.button('测量节点',()=>runMeasurements(false),'pg-action pg-play',canMeasure);
        var compare=pg.button('对比全部协议',()=>runMeasurements(true),'pg-action pg-primary',canMeasure);
        probeNode.onchange=probeProtocol.onchange=()=>drawMeasurements(true);
        measureRows.push(pg.setting('测量路径',[probeNode,probeProtocol,measure,compare],
            '对比所选节点已配置的协议。每个协议显示首条可用承载的 HTTP 延迟，可能使用缓存。自动选择依据真实业务表现，按需测速按延迟和容差选路。'),
            probeResult,comparison,samples);
        function drawMeasurements(reset){
            controls();
            if(reset)comparison.replaceChildren();
            if(reset)probeResult.textContent=stale?'核心状态已变化':!c.url_test?'测速不可用：未配置 URLTest。':!c.running?'核心未运行。':'';
            var test=c.url_test;
            if(stale){samples.replaceChildren();return;}
            if(test){
            var rows=test.samples || [];
            samples.replaceChildren(E('div',{'class':'pg-list-head'},[E('h3',{},'测量样本'),E('span',{'class':'pg-count'},
                rows.length+'/'+test.total+' · 缓存 '+test.interval_secs+' 秒 · 容差 '+test.tolerance_ms+' ms')]),
                rows.length?pg.grid('测量样本',['节点','协议 / 承载','延迟','样本时长','状态','来源 / 原因'],rows.map(function(p){
                    return [p.node,p.protocol+' / '+p.carrier,p.delay_ms==null?'未测得':p.delay_ms+' ms',p.age_ms==null?'测量中':p.age_ms+' ms',
                        p.fresh?'读取时有效':'过期或未完成',(p.source || '未知')+' / '+(p.reason || '—')];
                })):E('p',{'class':'pg-empty'},'暂无测量样本'));
            } else samples.replaceChildren();
            var observed=c.paths || [];
            if(observed.length){
                samples.appendChild(pg.grid('承载能力',['节点','承载','数据报能力'],observed.map(p=>{
                    var carrier=String(p.carrier || '').toUpperCase();
                    var capability=carrier==='H2'?'H2 流内封装':'原生 UDP 未确认';
                    if(carrier==='H3' && p.native_udp===true)
                        capability=p.folio_repair===true?'已协商 H3 数据报，支持 Folio 修复':'已协商 H3 数据报';
                    return [p.node,carrier,capability];
                })));
            }
            var paths=observed.filter(p=>p.quality);
            if(paths.length) {
                function exact(value){return Number.isSafeInteger(value)?String(value):'未知';}
                samples.appendChild(E('h3',{},'QUIC 路径测量'));
                samples.appendChild(pg.grid('QUIC 路径测量',['节点 / 承载','RTT','累计丢失 / 发送','UDP 载荷 MTU'],paths.map(p=>[p.node+' / '+p.carrier,exact(p.quality.rtt_ms)+' ms',exact(p.quality.lost_packets)+' / '+exact(p.quality.sent_packets),exact(p.quality.datagram_mtu)+' B'])));
                samples.appendChild(E('p',{'class':'pg-status-note'},'从活动连接按需读取；累计 QUIC 丢失计数不等于业务数据报丢包率，不产生空闲探测。'));
            }
        }
        drawMeasurements(true);

        var unit=pg.select((c.upload_rates || []).map(r=>[r.unit,r.unit]),'Mbps');
        unit.setAttribute('aria-label','上行限额单位');
        function selectedRate(s){return s.upload_rates?.find(r=>r.unit===unit.value);}
        var limit=E('input',{type:'text',inputmode:'decimal',maxlength:30,value:selectedRate(c)?.value || '','class':'pg-control'});
        var bytes=()=>pg.rateBytes(limit.value,selectedRate(c)?.scale);
        var applyLimit=bind('上行限额',[limit],s=>[selectedRate(s)?.value],()=>['limit',bytes(),''],null,()=>bytes()!==null);
        var rateField=fields.find(f=>f.button===applyLimit);
        unit.onchange=function(){rateField.reset();sync();};
        networkRows.push(pg.setting('共享上行限额',[limit,unit,applyLimit],'0 不限速，须可换算为整数 B/s；编辑前选择单位。全部协议共享该上限，全网整形由系统 SQM 管理。'));

        var refresh=pg.button('读取当前策略与路径',async function(){
            var start=epoch,next=await pg.status();
            if(start===epoch && !busy && !stale)publish(next.core || {});
        },'pg-action pg-refresh');
        var reset=pg.button('恢复核心值',function(){
            if(stale || busy || !window.confirm('放弃所有策略草稿，恢复已读取的核心值？'))return;
            fields.forEach(f=>f.reset());sync();confirmed.textContent='核心版本 '+c.generation;
        },'pg-action pg-reset');
        var selection=E('p',{'class':'pg-status-note'},[c.selection_policy || '请刷新核心以查看选路说明']);
        updateCatalogue(c);
        var catalogue=E('details',{'class':'pg-fold'},[E('summary',{},'协议能力说明'),catalogueBody]);

        return pg.page('代理管理',null,[
            pg.section('出站与节点','策略更新只影响新连接，规则指定的出口优先。',modeRows.concat(nodeRows)),
            pg.section('协议与网络',null,protocolRows.concat(networkRows,catalogue)),
            pg.section('按需测量',null,measureRows.concat(E('details',{'class':'pg-fold'},[E('summary',{},'选路依据'),selection])))
        ],E('div',{'class':'pg-approval'},[confirmed,refresh,reset]),false,g=>{locked=pg.transition(g);sync();});
    },handleSaveApply:null,handleSave:null,handleReset:null
});
