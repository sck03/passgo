'use strict';
'require view';
'require poll';
'require passgo as pg';
return view.extend({
    load:function(){return pg.status();},
    render:function(data){
        var current=data.core, instance='', rows=new Map(), events=E('pre'), status=E('p');
        var table=E('table',{'class':'table'},[E('tr',{'class':'tr'},['编号','节点','协议 / 承载','到节点 / 到目标','上传 / 下载','选择依据','原生数据报','操作'].map(function(s){return E('th',{'class':'th'},s);}))]);
        function draw(value){
            current=value.core;
            var c=current || {}, alive=new Set();
            status.textContent=current ? '已确认版本 '+c.generation : '核心状态未知；连接操作已停用。';
            if(instance!==c.instance){rows.forEach(function(r){r.remove();});rows.clear();instance=c.instance;}
            (c.flows || []).forEach(function(f){
                alive.add(f.id);var row=rows.get(f.id);
                if(!row){
                    row=E('tr',{'class':'tr'},Array.from({length:7},function(){return E('td',{'class':'td'});}));
                    row.appendChild(E('td',{},pg.button('关闭连接 '+f.id,function(){return pg.mutate('close_flow',[String(f.id)],['id'],current).then(function(next){draw({core:next});});})));
                    rows.set(f.id,row);table.appendChild(row);
                }
                var d=f.datagrams, packets=d ? '提交 '+d.sent+' / 收包 '+d.received+' / 队列丢弃 '+d.queue_dropped+' / 应用丢弃 '+d.application_dropped : '无观测';packets+='；'+f.mode+' 协商载荷 '+(f.negotiated_payload==null?'不适用/未知':f.negotiated_payload+' B');
                [f.id,f.node,f.protocol+' / '+f.carrier,f.node_family+' / '+f.target_family,f.application_upload_bytes+' / '+f.application_download_bytes,pg.selection(f.selection_reason,c.selection_reasons),packets].forEach(function(text,i){text=String(text);if(row.children[i].textContent!==text)row.children[i].textContent=text;});
            });
            rows.forEach(function(row,id){if(!alive.has(id)){row.remove();rows.delete(id);}});
            var text=(c.events || []).map(function(e){return e.id+' · '+e.reason;}).join('\n') || '无事件';
            if(events.textContent!==text)events.textContent=text;
        }
        draw(data);poll.add(function(){if(document.hidden)return Promise.resolve();return pg.status().then(draw).catch(function(){draw({});});},3);
        return E('div',{},[E('h2',{},'连接与诊断'),E('p',{},'默认不显示访问目标和载荷。应用字节与共享预算分别统计；WAN 字节未测量。'),status,table,E('h3',{},'最近原因码'),events,pg.button('更新核心规则',function(){return pg.mutate('update_rules',[],[],current).then(function(next){draw({core:next});pg.confirmed();});})]);
    },handleSaveApply:null,handleSave:null,handleReset:null
});
