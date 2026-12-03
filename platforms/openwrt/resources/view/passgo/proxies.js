'use strict';
'require view';
'require passgo as pg';
return view.extend({
    load:function(){return pg.status();},
    render:function(value){
        var c=value.core || {}, rows=[];
        function add(label,kind,choices,current,strategy){
            var select=pg.select(choices,current), group=strategy ? pg.select(['selector','fallback','urltest','auto'].map(function(v){return [v,v];}),strategy) : null;
            rows.push(E('div',{'class':'cbi-value'},[E('label',{'class':'cbi-value-title'},label),E('div',{'class':'cbi-value-field'},[select,' ',group || '', ' ',pg.button('应用',function(){return pg.call('set',[kind,select.value,group ? group.value : ''],['kind','value','strategy']).then(pg.confirmed);})])]));
        }
        add('默认出站','mode',[['rules','规则'],['global','全局代理'],['direct','直连']],c.outbound_mode);
        add('节点组','node',(c.nodes || []).map(function(n){return [n,n];}),(c.nodes || [])[0],c.node_strategy || 'fallback');
        add('协议组','protocol',['anchor','quota','folio'].map(function(n){return[n,n];}),(c.protocol_order || [])[0],c.protocol_strategy || 'fallback');
        add('到节点地址族','family',[['auto','自动'],['ipv4-only','仅 IPv4'],['ipv6-only','仅 IPv6']],c.node_family);
        var limit=E('input',{type:'number',min:1024,max:1000000000,value:c.upload_bytes_per_second || 2500000});
        rows.push(E('div',{'class':'cbi-value'},[E('label',{'class':'cbi-value-title'},'共享上行限额 B/s'),E('div',{'class':'cbi-value-field'},[limit,' ',pg.button('应用',function(){return pg.call('set',['limit',limit.value,''],['kind','value','strategy']).then(pg.confirmed);})])]));
        return E('div',{},[E('h2',{},'代理策略'),E('p',{},'三协议共用身份、连接池和预算。这里的限额约束 PassGo 实例；全网整形由系统 SQM 管理。'),E('div',{},rows)]);
    },handleSaveApply:null,handleSave:null,handleReset:null
});
