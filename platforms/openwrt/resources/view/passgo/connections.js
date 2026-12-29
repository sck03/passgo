'use strict';
'require view';
'require poll';
'require passgo as pg';
return view.extend({
    load:function(){return pg.status();},
    render:function(data){
        var current=data.core, instance='', rows=new Map(), events=E('div'), priorEvents;
        var status=E('span',{'class':'pg-count',role:'status'}), count=E('span',{'class':'pg-count'});
        var sequence=0, writing=false, paging=false, reading=false;
        var path=pg.select([['','全部路径'],['direct','核心直连'],['proxy','代理']],'');
        var family=pg.select([['','全部地址族'],['IPv4','IPv4'],['IPv6','IPv6'],['未验证','目标未验证']],'');
        var sort=pg.select([['id','编号'],['application_download_bytes','下载量'],['application_upload_bytes','上传量']],'id');
        var empty=E('p',{'class':'pg-empty'});
        sort.onchange=path.onchange=family.onchange=function(){draw({core:current});};
        function refresh(){
            if(document.hidden || writing || paging || reading)return Promise.resolve();
            reading=true;
            var ticket=++sequence;
            var request=current && current.flows_after!=null ? pg.call('flow_page',[String(current.flows_after),current.instance,String(current.generation)],['after','instance','generation']).then(core=>({core:core})) : pg.status();
            return request.then(function(v){if(ticket===sequence)draw(v);},function(){if(ticket===sequence)draw({});}).finally(function(){reading=false;});
        }
        async function page(after){
            if(!current || writing || paging)return;
            var observed=current, ticket=++sequence;
            paging=true;
            try {
                var next=await pg.call('flow_page',[after==null?'':String(after),observed.instance,String(observed.generation)],['after','instance','generation']);
                if(ticket===sequence && next.instance===observed.instance && next.generation===observed.generation)draw({core:next});
            } finally {paging=false;}
        }
        var first=pg.button('首页',()=>page(null),'pg-action',()=>!!current);
        var next=pg.button('下一页',()=>page(current.flows_next),'pg-action',()=>!!current && current.flows_next!=null);
        async function closeFlow(id){
            if(writing || !current)return;
            writing=true;
            ++sequence;
            try {
                var next=await pg.mutate('close_flow',[String(id)],['id'],current);
                draw({core:next});

            } finally {writing=false;}
        }

        var columns=['编号','节点','协议 / 承载','到节点 / 到目标','上传 / 下载','详情','操作'];
        var table=E('table',{'class':'pg-data pg-grid pg-flows','aria-label':'活动连接'},[E('tr',{},columns.map(s=>E('th',{scope:'col'},s)))]);
        function familyLabel(value){return ({ipv4:'IPv4',ipv6:'IPv6',unverified:'未验证'})[value] || value || '未知';}
        function draw(value){
            current=value.core;

            first.disabled=!current;next.disabled=!current || current.flows_next==null;
            var c=current || {}, alive=new Set();
            status.textContent=current ? '已确认版本 '+c.generation : '核心状态未知；连接操作已停用。';
            if(instance!==c.instance){rows.forEach(function(r){r.remove();});rows.clear();instance=c.instance;}
            var visible=(c.flows || []).filter(function(f){
                var direct=f.selection_reason==='DIRECT_RULE';
                return (!path.value || path.value===(direct?'direct':'proxy')) &&
                    (!family.value || family.value===familyLabel(f.target_family));
            }).sort((a,b)=>sort.value==='id'?a.id-b.id:b[sort.value]-a[sort.value] || a.id-b.id);
            empty.textContent=!current?'核心状态未知':!c.flows?.length?'暂无活动连接':!visible.length?'无匹配连接':'';
            count.textContent=current?'本页显示 '+visible.length+' 条，共 '+c.flows_total+' 条；筛选作用于本页':'';
            empty.hidden=!!visible.length;table.hidden=!visible.length;
            visible.forEach(function(f){
                alive.add(f.id);var row=rows.get(f.id);
                if(!row){
                    row=E('tr',{},columns.map(label=>E('td',{'data-label':label})));
                    row.children[5].appendChild(E('details',{},[E('summary',{},'选路与载荷'),E('p')]));
                    row.children[6].appendChild(pg.button('关闭连接 '+f.id,function(){if(rows.get(f.id)===row)return closeFlow(f.id);},'pg-action pg-danger pg-x'));
                    rows.set(f.id,row);table.appendChild(row);
                }
                var d=f.datagrams, packets=d ? '提交 '+d.sent+' / 匹配 '+d.received+' / 激活前丢弃 '+(d.inactive_dropped==null?'未知':d.inactive_dropped)+' / 队列丢弃 '+d.queue_dropped+' / 应用丢弃 '+d.application_dropped+' / 过大 '+(d.too_large ?? '未知')+' / 发送失败 '+(d.send_failed ?? '未知')+' / 等待 '+(d.send_wait_micros ?? '未知')+' μs' : '无观测';
                packets+='；'+(f.mode || '未知')+' 协商载荷 '+(f.negotiated_payload==null?'不适用/未知':f.negotiated_payload+' B');
                if(f.negotiated_window!=null)packets+='；协商窗口上界 '+f.negotiated_window+' B（按进展增长）';
                if(f.download_carrier)packets+='；下行承载 '+f.download_carrier;
                if(f.download_family)packets+='；下行到节点 '+f.download_family;
                if(f.download_quality){var q=f.download_quality;packets+='；下行 QUIC RTT '+q.rtt_ms+' ms，累计丢失/发送 '+q.lost_packets+'/'+q.sent_packets+'，载荷 MTU '+q.datagram_mtu+' B';}
                if(f.profile)packets+='；交付配置 '+f.profile;
                if(f.node_port!=null)packets+='；入口端口 '+f.node_port+'，下行端口 '+(f.download_port ?? '未知');
                var detail=row.children[5].firstChild.children[1], note='配置版本 '+(f.configuration_generation ?? '未知')+'；'+pg.selection(f.selection_reason,c.selection_reasons)+'；'+packets;
                if(detail.textContent!==note)detail.textContent=note;
                [f.id,f.node,f.protocol+' / '+f.carrier,familyLabel(f.node_family)+' / '+familyLabel(f.target_family),pg.bytes(f.application_upload_bytes)+' / '+pg.bytes(f.application_download_bytes)].forEach(function(text,i){text=String(text);if(row.children[i].textContent!==text)row.children[i].textContent=text;});
            });
            rows.forEach(function(row,id){if(!alive.has(id)){row.remove();rows.delete(id);}});
            visible.forEach(function(f,i){
                var row=rows.get(f.id), at=table.children[i+1];
                if(row!==at){
                    var focus=row.contains(document.activeElement)?document.activeElement:null;
                    table.insertBefore(row,at || null);
                    if(focus)focus.focus({preventScroll:true});
                }
            });
            var items=c.events || [], key=JSON.stringify([!!current,items]);
            if(priorEvents!==key){
                events.replaceChildren(items.length?pg.grid('最近原因码',['事件编号','连接编号','原因码'],items.map(e=>[e.id,e.flow_id,e.reason]),'pg-events'):
                    E('p',{'class':'pg-empty'},current?'暂无事件':'核心状态未知'));
                priorEvents=key;
            }
        }
        draw(data);poll.add(refresh,3);
        return pg.page('活动连接',null,[
            pg.section('活动连接',null,[E('div',{'class':'pg-editor-tools'},[pg.field('路径',path),pg.field('目标地址族',family),pg.field('排序',sort)]),
                table,empty,E('div',{'class':'pg-actions'},[first,next,count,E('small',{'class':'pg-help'},'仅统计核心连接，不含内核直连例外和 WAN 字节。')])]),
            pg.section('最近原因码',null,events)],E('div',{'class':'pg-approval'},[status]));
    },handleSaveApply:null,handleSave:null,handleReset:null
});
