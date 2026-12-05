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
        add('协议组','protocol',['anchor','quota','folio'].map(function(n){return[n,n];}),String((c.protocol_order || [])[0] || '').toLowerCase(),c.protocol_strategy || 'fallback');
        add('到节点地址族','family',[['auto','自动'],['ipv4-only','仅 IPv4'],['ipv6-only','仅 IPv6']],c.node_family);
        var limitRevision=c, limit=E('input',{type:'number',min:1024,max:1000000000,value:c.upload_bytes_per_second || 2500000});
        rows.push(E('div',{'class':'cbi-value'},[E('label',{'class':'cbi-value-title'},'共享上行限额 B/s'),E('div',{'class':'cbi-value-field'},[limit,' ',pg.button('应用',function(){return apply(['limit',limit.value,''],limitRevision).finally(function(){limitRevision=c;});})])]));
        return E('div',{},[E('h2',{},'代理策略'),E('p',{},'三协议共用身份、连接池和预算。这里的限额约束 PassGo 实例；全网整形由系统 SQM 管理。'),confirmed,E('div',{},rows),E('h3',{},'候选路径能力'),pg.table((c.paths || []).map(function(p){return [p.node+' / '+p.carrier,p.reason+' · 原生 UDP '+(p.native_udp==null?'未验证':p.native_udp)+' · Folio 修复 '+(p.folio_repair==null?'未验证':p.folio_repair)+' · '+(p.verified_seconds_ago==null?'未测量':p.verified_seconds_ago+' 秒前')];}))]);
    },handleSaveApply:null,handleSave:null,handleReset:null
});
