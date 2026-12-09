'use strict';
'require view';
'require passgo as pg';
return view.extend({
    load:function(){return pg.status();},
    render:function(value){
        var c=value.core || {}, rows=[];
        var confirmed=E('p',{},'当前核心版本：'+(c.generation || '未知'));
        function add(label,kind,choices,current,strategy){
            var observed=c, select=pg.select(choices,current), group=strategy ? pg.select(['manual','fallback','urltest','auto'].map(function(v){return [v,v];}),pg.strategyKey(strategy)) : null;
            rows.push(E('div',{'class':'cbi-value'},[E('label',{'class':'cbi-value-title'},label),E('div',{'class':'cbi-value-field'},[select,' ',group || '', ' ',pg.button('应用',function(){return apply([kind,select.value,group ? group.value : ''],observed).finally(function(){observed=c;});})])]));
        }
        function apply(args,observed) {
            return pg.mutate('set',args,['kind','value','strategy'],observed).then(function(next){
                c=next;confirmed.textContent='已确认版本：'+c.generation+'；当前节点策略 '+c.node_strategy+'，协议策略 '+c.protocol_strategy;pg.confirmed();
            }).catch(function(error){
                return pg.status().then(function(next){
                    c=next.core || {};confirmed.textContent='状态已刷新到版本 '+(c.generation || '未知')+'。草稿已保留，请核对当前策略 '+(c.node_strategy || '未知')+' / '+(c.protocol_strategy || '未知')+' 后重新提交。';
                    throw error;
                });
            });
        }
        add('默认出站' ,'mode',[['rule','规则'],['global','全局代理'],['direct','直连']],c.outbound_mode);
        add('节点组','node',(c.nodes || []).map(function(n){return [n,n];}),(c.nodes || [])[0],c.node_strategy || 'fallback');
        (c.proxy_groups || []).forEach(function(group){
            var members=(group.member_indices || []).map(function(i){return c.nodes[i];});
            if(group.strategy!=='manual'){rows.push(E('p',{},group.name+' · '+group.strategy+' · '+members.join(' → ')));return;}
            var observed=c,select=pg.select(members.map(function(n){return[n,n];}),c.nodes[group.selected_index]);
            rows.push(E('div',{'class':'cbi-value'},[E('label',{'class':'cbi-value-title'},group.name),select,' ',pg.button('应用组选择',function(){return apply(['group',group.name,select.value],observed).finally(function(){observed=c;});})]));
        });
        add('协议组','protocol',['anchor','quota','folio'].map(function(n){return[n,n];}),String((c.protocol_order || [])[0] || '').toLowerCase(),c.protocol_strategy || 'fallback');
        add('到节点地址族','family',[['auto','自动'],['ipv4-only','仅 IPv4'],['ipv6-only','仅 IPv6']],c.node_family);
        add('大流自适应退让','adaptive',[['true','启用'],['false','关闭']],String(!!c.adaptive_upload));
        var probeTicket=0;
        var probeNode=pg.select((c.nodes || []).map(function(n){return[n,n];}),(c.nodes || [])[0]);
        var probeProtocol=pg.select(['anchor','quota','folio'].map(function(n){return[n,n];}),'quota');
        var probeResult=E('p',{},c.url_test ? '仅在手动测量时发出请求；核心运行后可测量。' : '测速不可用：请先在配置编辑器启用 URLTest 并设置测试地址。');
        rows.push(E('div',{},[probeNode,' ',probeProtocol,' ',pg.button('测量节点',function(){
            var observed=c,ticket=++probeTicket;
            return pg.mutate('test_node',[probeNode.value,probeProtocol.value],['node','protocol'],c).then(function(r){
                var snapshot=r.snapshot;
                if(ticket!==probeTicket)return;
                if(!snapshot || snapshot.instance!==observed.instance || snapshot.generation!==observed.generation || snapshot.network_generation!==observed.network_generation || snapshot.instance!==c.instance || snapshot.generation!==c.generation || snapshot.network_generation!==c.network_generation) {
                    probeResult.textContent='测量结果已过期，请在当前配置与网络下重新测量';return;
                }
                var p=r.probe || {};probeResult.textContent=p.delay_ms!=null ? p.node+' / '+p.protocol+' / '+p.carrier+' · '+p.delay_ms+' ms（'+(p.cached?'缓存结果':'本次测量')+'，来源：'+(p.source||'未知')+'，返回时样本年龄 '+(p.age_ms||0)+' ms；HTTP 响应，UDP 质量另计）' : '未返回测量结果';
            });
        },null,function(){return !!(c.running && c.url_test);}),probeResult]));
        rows.push(E('p',{},c.selection_policy || '请刷新核心以查看选路说明'));
        var limitRevision=c, limit=E('input',{type:'number',min:1024,max:1000000000,value:c.upload_bytes_per_second || 2500000});
        rows.push(E('div',{'class':'cbi-value'},[E('label',{'class':'cbi-value-title'},'共享上行限额 B/s'),E('div',{'class':'cbi-value-field'},[limit,' ',pg.button('应用',function(){return apply(['limit',limit.value,''],limitRevision).finally(function(){limitRevision=c;});})])]));
        if(c.url_test) rows.push(E('div',{},[E('h3',{},'按需测量'),E('p',{},'缓存间隔 '+c.url_test.interval_secs+' 秒 · 切换容差 '+c.url_test.tolerance_ms+' ms；仅影响新连接。空闲时不发起测试，既有连接不因排名改变而中断。摘要显示 '+c.url_test.samples.length+'/'+c.url_test.total+'；其余节点可单独测量。'),pg.table(c.url_test.samples.map(function(p){return[p.node+' / '+p.protocol+' / '+p.carrier,(p.delay_ms==null?'未测得延迟':p.delay_ms+' ms')+' · '+(p.age_ms==null?'测量中':p.age_ms+' ms 前')+' · '+(p.fresh?'有效':'过期或未完成')+' · '+p.reason+' · 来源：'+(p.source||'未知')];}))]));
        return E('div',{},[E('h2',{},'代理策略'),E('p',{},'三协议共用身份、连接池和预算。这里的限额约束 PassGo 实例；全网整形由系统 SQM 管理。'),confirmed,E('div',{},rows),E('h3',{},'候选路径能力'),pg.table((c.paths || []).map(function(p){return [p.node+' / '+p.carrier,'原生载荷上限 '+(p.native_payload==null?'未知':p.native_payload)+' B，可靠载包本地上限 '+(p.reliable_payload==null?'未知':p.reliable_payload)+' B（关联以协商值为准） · '+(p.udp_reason||'未测量')+' · '+p.reason+' · 对端协议 ['+(p.protocols||[]).join(' / ')+'] · 原生 UDP '+(p.native_udp==null?'未验证':p.native_udp)+' · Folio 修复 '+(p.folio_repair==null?'未验证':p.folio_repair)+' · Anchor 续接 '+(p.anchor_resume==null?'未验证':p.anchor_resume)+' · '+(p.verified_seconds_ago==null?'未测量':p.verified_seconds_ago+' 秒前')];}))]);
    },handleSaveApply:null,handleSave:null,handleReset:null
});
