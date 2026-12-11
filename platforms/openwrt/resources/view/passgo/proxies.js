'use strict';
'require view';
'require passgo as pg';
return view.extend({
    load:function(){return pg.status();},
    render:function(value){
        var c=value.core || {}, modeRows=[], nodeRows=[], protocolRows=[], networkRows=[], measureRows=[];
        var confirmed=E('p',{'class':'pg-status-note','role':'status','aria-live':'polite'},'当前核心版本：'+(c.generation || '未知'));
        var strategyOptions=[['manual','手动选择'],['fallback','按顺序回退'],['urltest','按需测速'],['auto','自动选择']];
        function strategyLabel(value){
            var key=pg.strategyKey(value);
            var match=strategyOptions.find(function(item){return item[0]===key;});
            return match ? match[1] : (value || '未知');
        }
        function apply(args,observed) {
            return pg.mutate('set',args,['kind','value','strategy'],observed).then(function(next){
                c=next;confirmed.textContent='核心已确认 · 版本 '+c.generation+' · 节点策略 '+c.node_strategy+' · 协议策略 '+c.protocol_strategy;pg.confirmed();
            }).catch(function(error){
                return pg.status().then(function(next){
                    c=next.core || {};confirmed.textContent='状态已刷新到版本 '+(c.generation || '未知')+'。草稿已保留，请核对当前策略 '+(c.node_strategy || '未知')+' / '+(c.protocol_strategy || '未知')+' 后重新提交。';
                    throw error;
                });
            });
        }
        function add(target,label,kind,choices,current,strategy,hint){
            var observed=c, select=pg.select(choices,current), controls=[select];
            select.className+=' pg-control';
            if(strategy) {
                var policy=pg.select(strategyOptions,pg.strategyKey(strategy));
                policy.className+=' pg-control';
                policy.setAttribute('aria-label',kind==='node'?'节点选择策略':'协议选择策略');
                controls.push(policy);
            }
            controls.push(pg.button('应用',function(){return apply([kind,select.value,controls.length===3?controls[1].value:''],observed).finally(function(){observed=c;});},null,function(){return kind!=='node' || choices.length>0;}));
            target.push(pg.setting(label,controls,hint));
        }

        add(modeRows,'默认出站','mode',[['rule','按规则'],['global','全局代理'],['direct','直连']],c.outbound_mode,null,'“按规则”使用核心配置中的有序路由规则；全局模式不会改写规则文件。');
        add(nodeRows,'默认节点','node',(c.nodes || []).map(function(n){return[n,n];}),(c.nodes || [])[0],c.node_strategy || 'fallback','只影响未被规则指定节点或命名组覆盖的新连接。');
        (c.proxy_groups || []).forEach(function(group){
            var members=(group.member_indices || []).map(function(i){return c.nodes[i];});
            if(group.strategy!=='manual') {
                nodeRows.push(E('div',{'class':'pg-group-summary'},[
                    E('strong',{},group.name+' '),E('span',{'class':'pg-tag'},strategyLabel(group.strategy)),
                    E('div',{'class':'pg-help'},'成员顺序：'+(members.join(' → ') || '无'))
                ]));
                return;
            }
            var observed=c,select=pg.select(members.map(function(n){return[n,n];}),c.nodes[group.selected_index]);
            select.className+=' pg-control';
            nodeRows.push(pg.setting(group.name,[select,pg.button('应用组选择',function(){return apply(['group',group.name,select.value],observed).finally(function(){observed=c;});})],'手动组切换只影响之后建立的新连接。'));
        });

        add(protocolRows,'默认协议','protocol',['anchor','quota','folio'].map(function(n){return[n,n.toUpperCase()];}),String((c.protocol_order || [])[0] || '').toLowerCase(),c.protocol_strategy || 'fallback','协议与节点是两层选择；不满足业务硬性要求的路径会先被排除。');
        add(networkRows,'到节点地址族','family',[['auto','自动'],['ipv4-only','仅 IPv4'],['ipv6-only','仅 IPv6']],c.node_family,null,'改变后仅影响新建连接。');
        add(networkRows,'大流自适应退让','adaptive',[['true','启用'],['false','关闭']],String(!!c.adaptive_upload),null,'触发时优先让出共享上行；不改变已配置的硬性预算上限。');

        var probeTicket=0;
        var probeNode=pg.select((c.nodes || []).map(function(n){return[n,n];}),(c.nodes || [])[0]);
        var probeProtocol=pg.select(['anchor','quota','folio'].map(function(n){return[n,n.toUpperCase()];}),'quota');
        probeNode.className+=' pg-control';probeProtocol.className+=' pg-control';
        probeNode.setAttribute('aria-label','测速节点');probeProtocol.setAttribute('aria-label','测速协议');
        var probeResult=E('p',{'class':'pg-status-note','role':'status','aria-live':'polite'},c.url_test ? '只在手动测量时发出请求；核心运行后可测量。' : '测速不可用：请在配置中启用 URLTest 并设置测试地址。');
        var measure=pg.setting('按需测量',[probeNode,probeProtocol,pg.button('测量节点',function(){
            var observed=c,ticket=++probeTicket;
            return pg.mutate('test_node',[probeNode.value,probeProtocol.value],['node','protocol'],c).then(function(r){
                var snapshot=r.snapshot;
                if(ticket!==probeTicket)return;
                if(!snapshot || snapshot.instance!==observed.instance || snapshot.generation!==observed.generation || snapshot.network_generation!==observed.network_generation || snapshot.instance!==c.instance || snapshot.generation!==c.generation || snapshot.network_generation!==c.network_generation) {
                    probeResult.textContent='测量结果已过期，请在当前配置与网络下重新测量';return;
                }
                var p=r.probe || {};probeResult.textContent=p.delay_ms!=null ? p.node+' / '+p.protocol+' / '+p.carrier+' · '+p.delay_ms+' ms（'+(p.cached?'缓存结果':'本次测量')+'，来源：'+(p.source||'未知')+'，返回时样本年龄 '+(p.age_ms||0)+' ms；HTTP 响应不代表原生 UDP 质量）' : '未返回测量结果';
            });
        },null,function(){return !!(c.running && c.url_test);})], '只请求已配置的自有测试地址；空闲时不探测，也不影响现有连接。');
        measureRows.push(measure,probeResult);
        if(c.url_test) {
            measureRows.push(E('p',{'class':'pg-help'},'缓存间隔 '+c.url_test.interval_secs+' 秒 · 切换容差 '+c.url_test.tolerance_ms+' ms · 仅影响新连接 · 样本 '+c.url_test.samples.length+'/'+c.url_test.total));
            measureRows.push(E('div',{'class':'pg-table-wrap'},pg.table(c.url_test.samples.map(function(p){return[p.node+' / '+p.protocol+' / '+p.carrier,(p.delay_ms==null?'未测得延迟':p.delay_ms+' ms')+' · '+(p.age_ms==null?'测量中':p.age_ms+' ms 前')+' · '+(p.fresh?'有效':'过期或未完成')+' · '+p.reason+' · 来源：'+(p.source||'未知')];}))));
        }

        var limitRevision=c, limit=E('input',{type:'number',min:1024,max:1000000000,value:c.upload_bytes_per_second || 2500000,'class':'pg-control'});
        networkRows.push(pg.setting('共享上行限额 B/s',[limit,pg.button('应用',function(){return apply(['limit',limit.value,''],limitRevision).finally(function(){limitRevision=c;});})],'这是 PassGo 实例总上限，三种协议共享；全网整形仍由系统 SQM 管理。'));

        var paths=(c.paths || []).map(function(p){return [p.node+' / '+p.carrier,'原生载荷 '+(p.native_payload==null?'未知':p.native_payload+' B')+' · 可靠载包 '+(p.reliable_payload==null?'未知':p.reliable_payload+' B')+' · UDP '+(p.udp_reason||'未测量')+' · '+p.reason+' · 对端协议 ['+(p.protocols||[]).join(' / ')+'] · 原生 UDP '+(p.native_udp==null?'未验证':p.native_udp)+' · Folio 修复 '+(p.folio_repair==null?'未验证':p.folio_repair)+' · Anchor 续接 '+(p.anchor_resume==null?'未验证':p.anchor_resume)+' · '+(p.verified_seconds_ago==null?'未测量':p.verified_seconds_ago+' 秒前')];});
        var capability=E('div',{'class':'pg-table-wrap'},pg.table(paths));
        var selection=E('p',{'class':'pg-status-note'},c.selection_policy || '请刷新核心以查看选路说明');

        return pg.page('代理策略','配置默认出站、节点组和协议组。规则指定与手动选择优先于默认值；策略更新只影响新流，不迁移已有连接。',[
            pg.section('出站与节点','选择服务出口；节点组仅在配置中定义后显示。',E('div',{'class':'pg-setting-list'},[confirmed].concat(modeRows,nodeRows))),
            pg.section('协议与网络','协议按业务能力筛选后再回退；地址族和共享预算由同一个核心运行时管理。',E('div',{'class':'pg-setting-list'},protocolRows.concat(networkRows))),
            pg.section('测量与选路说明','测量是显式动作，不会在空闲时生成探测流量。',E('div',{},[selection].concat(measureRows))),
            pg.section('候选路径能力','“未知”表示尚未验证，不代表该节点故障；原生数据报和可靠载荷是不同能力。',capability)
        ]);
    },handleSaveApply:null,handleSave:null,handleReset:null
});
