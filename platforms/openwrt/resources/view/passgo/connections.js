'use strict';
'require view';
'require poll';
'require passgo as pg';
return view.extend({
    load:function(){return pg.status();},
    render:function(data){
        var current=data.core, instance='', rows=new Map(), events=E('pre'), status=E('p',{'role':'status'});
        var sequence=0, writing=false;
        var path=pg.select([['','全部路径'],['direct','核心直连'],['proxy','代理']],'');
        var family=pg.select([['','全部地址族'],['IPv4','IPv4'],['IPv6','IPv6'],['未验证','目标未验证']],'');
        path.onchange=family.onchange=function(){draw({core:current});};
        function refresh(){
            if(document.hidden || writing)return Promise.resolve();
            var ticket=++sequence;
            return pg.status().then(function(v){if(ticket===sequence)draw(v);},function(){if(ticket===sequence)draw({});});
        }
        async function change(name,id){
            if(writing || !current)return;
            writing=true;
            ++sequence;
            try {
                var next=await pg.mutate(name,id==null?[]:[String(id)],id==null?[]:['id'],current);
                draw({core:next});
                if(id==null)pg.confirmed();
            } finally {writing=false;}
        }
        var update=pg.button('更新核心规则',function(){return change('update_rules');},null,function(){return !!current;});
        var table=E('table',{'class':'table'},[E('tr',{'class':'tr'},['编号','节点','协议 / 承载','到节点 / 到目标','上传 / 下载','选择依据','原生数据报','操作'].map(function(s){return E('th',{'class':'th'},s);}))]);
        function draw(value){
            current=value.core;
            update.disabled=!current;
            var c=current || {}, alive=new Set();
            status.textContent=current ? '已确认版本 '+c.generation : '核心状态未知；连接操作已停用。';
            if(instance!==c.instance){rows.forEach(function(r){r.remove();});rows.clear();instance=c.instance;}
            (c.flows || []).forEach(function(f){
                var direct=f.selection_reason==='DIRECT_RULE';
                if(path.value && path.value!==(direct?'direct':'proxy'))return;
                if(family.value && family.value!==f.target_family)return;
                alive.add(f.id);var row=rows.get(f.id);
                if(!row){
                    row=E('tr',{'class':'tr'},Array.from({length:7},function(){return E('td',{'class':'td'});}));
                    row.appendChild(E('td',{},pg.button('关闭连接 '+f.id,function(){if(rows.get(f.id)===row)return change('close_flow',f.id);})));
                    rows.set(f.id,row);table.appendChild(row);
                }
                var d=f.datagrams, packets=d ? '提交 '+d.sent+' / 匹配 '+d.received+' / 激活前丢弃 '+(d.inactive_dropped==null?'未知':d.inactive_dropped)+' / 队列丢弃 '+d.queue_dropped+' / 应用丢弃 '+d.application_dropped : '无观测';
                packets+='；'+(f.mode || '未知')+' 协商载荷 '+(f.negotiated_payload==null?'不适用/未知':f.negotiated_payload+' B');
                [f.id,f.node,f.protocol+' / '+f.carrier,f.node_family+' / '+f.target_family,f.application_upload_bytes+' / '+f.application_download_bytes,pg.selection(f.selection_reason,c.selection_reasons),packets].forEach(function(text,i){text=String(text);if(row.children[i].textContent!==text)row.children[i].textContent=text;});
            });
            rows.forEach(function(row,id){if(!alive.has(id)){row.remove();rows.delete(id);}});
            var text=(c.events || []).map(function(e){return e.id+' · '+e.reason;}).join('\n') || '无事件';
            if(events.textContent!==text)events.textContent=text;
        }
        draw(data);poll.add(refresh,3);
        return E('div',{},[E('h2',{},'连接与诊断'),E('p',{},'仅核心连接；内核直连例外不在此表。WAN 字节未测量。'),status,
            E('label',{},['路径 ',path]),E('label',{},[' 目标地址族 ',family]),E('div',{style:'overflow-x:auto'},table),
            E('h3',{},'最近原因码'),events,update]);
    },handleSaveApply:null,handleSave:null,handleReset:null
});
