'use strict';
'require view';
'require poll';
'require passgo as pg';

// Endpoint metadata is only returned by this explicit, local paginated read.
async function readPage(data, after) {
    if(!data.core)return data;
    var observed=data.core;
    var core=await pg.call('flow_page',[after==null?'':String(after),observed.instance,String(observed.generation)],['after','instance','generation']);
    if(core.instance!==observed.instance || core.generation!==observed.generation)throw new Error('连接状态已改变，请重新读取。');
    return Object.assign({},data,{core:core});
}
function endpoint(host, port) {
    if(!host)return '';
    return (host.includes(':')?'['+host+']':host)+(port==null?'':':'+port);
}
function familyLabel(value) {return ({ipv4:'IPv4',ipv6:'IPv6',unverified:'未验证',IPv4:'IPv4',IPv6:'IPv6','未验证':'未验证'})[value] || '';}
function directFlow(flow) {return flow.selection_reason==='DIRECT_RULE';}
function details(flow, core) {
    var facts=[], direct=directFlow(flow);
    function add(label,value) {if(value!=null && value!=='')facts.push([label,String(value)]);}
    add('到目标',familyLabel(flow.target_family));
    if(!direct){
        add('到节点',familyLabel(flow.node_family));
        if(flow.selection_reason)add('选择原因',pg.selection(flow.selection_reason,core.selection_reasons));
        if(flow.mode!=='tcp')add('交付模式',flow.mode);
        if(flow.negotiated_payload!=null)add('协商载荷',flow.negotiated_payload+' B');
        if(flow.negotiated_window!=null)add('协商窗口上界',flow.negotiated_window+' B（随写入进展增长）');
        add('下行承载',flow.download_carrier);
        add('下行到节点',familyLabel(flow.download_family));
        if(flow.download_quality){var q=flow.download_quality;add('下行 QUIC','RTT '+q.rtt_ms+' ms；累计丢失 / 发送 '+q.lost_packets+' / '+q.sent_packets+'；载荷 MTU '+q.datagram_mtu+' B');}
        add('交付配置',flow.profile);
        add('节点入口端口',flow.node_port);
        add('下行端口',flow.download_port);
    }
    if(flow.datagrams){
        var d=flow.datagrams;
        [['已提交',d.sent],['收到的匹配记录',d.received],['激活前丢弃',d.inactive_dropped],['队列丢弃',d.queue_dropped],['应用丢弃',d.application_dropped],['过大',d.too_large],['发送失败',d.send_failed]].forEach(function(item){add('数据报 · '+item[0],item[1]);});
        add('计数范围','匹配记录不等于应用交付；发送成功不代表对端收到。');
        if(d.send_wait_micros)add('数据报发送等待',d.send_wait_micros+' μs');
    }
    return facts.length?pg.table(facts):E('p',{'class':'pg-count'},'暂无额外技术参数');
}
return view.extend({
    load:async function(){var data=await pg.status();try{return await readPage(data,null);}catch(_){return Object.assign({},data,{core:null});}},
    render:function(data){
        var current=data.core, instance='', rows=new Map(), events=E('div'), priorEvents;
        var status=E('span',{'class':'pg-count',role:'status'}), count=E('span',{'class':'pg-count'});
        var sequence=0, writing=false, paging=false, reading=false;
        var path=pg.select([['','全部路径'],['direct','核心直连'],['proxy','代理']],'');
        var family=pg.select([['','全部地址族'],['IPv4','IPv4'],['IPv6','IPv6'],['未验证','目标未验证']],'');
        var sort=pg.select([['id','编号'],['application_download_bytes','下载量'],['application_upload_bytes','上传量']],'id');
        var empty=E('p',{'class':'pg-empty'});
        sort.onchange=path.onchange=family.onchange=function(){draw({core:current});};
        function sameIdentity(a,b){return a && b && a.instance===b.instance && a.generation===b.generation;}
        async function refresh(){
            if(document.hidden || writing || paging || reading)return;
            reading=true;
            var ticket=++sequence, observed=current;
            try {
                var data=await pg.status();
                if(ticket!==sequence)return;
                var value=await readPage(data,sameIdentity(observed,data.core)?observed.flows_after:null);
                if(ticket===sequence)draw(value);
            } catch(_) {if(ticket===sequence)draw({});}
            finally {reading=false;}
        }
        async function page(after){
            if(!current || writing || paging || reading)return;
            var observed=current, ticket=++sequence;
            paging=true;
            try {var next=await readPage({core:observed},after);if(ticket===sequence)draw(next);}
            finally {paging=false;}
        }
        var first=pg.button('首页',()=>page(null),'pg-action',()=>!!current);
        var next=pg.button('下一页',()=>page(current.flows_next),'pg-action',()=>!!current && current.flows_next!=null);
        async function closeFlow(id){
            if(writing || !current)return;
            writing=true;
            var observed=current, ticket=++sequence;
            try {
                var confirmed=await pg.mutate('close_flow',[String(id)],['id'],observed);
                draw({core:confirmed});
                try {
                    var value=await readPage({core:confirmed},sameIdentity(observed,confirmed)?observed.flows_after:null);
                    if(ticket===sequence)draw(value);
                } catch(_) {if(ticket===sequence)status.textContent='关闭操作已确认；连接详情读取失败，请稍后刷新。';}
            } finally {writing=false;}
        }

        var columns=['编号','目标','来源','路径','上传 / 下载','详情','操作'];
        var table=E('table',{'class':'pg-data pg-grid pg-flows','aria-label':'活动连接'},[E('tr',{},columns.map(s=>E('th',{scope:'col'},s)))]);
        function draw(value){
            current=value.core;
            first.disabled=!current;next.disabled=!current || current.flows_next==null;
            var c=current || {}, alive=new Set();
            status.textContent=current?'已读取活动连接':'核心状态未知；连接操作已停用。';
            if(instance!==c.instance){rows.forEach(function(r){r.remove();});rows.clear();instance=c.instance;}
            var visible=(c.flows || []).filter(function(f){
                return (!path.value || path.value===(directFlow(f)?'direct':'proxy')) &&
                    (!family.value || family.value===familyLabel(f.target_family));
            }).sort((a,b)=>sort.value==='id'?a.id-b.id:b[sort.value]-a[sort.value] || a.id-b.id);
            empty.textContent=!current?'核心状态未知':!c.flows?.length?'暂无活动连接':!visible.length?'无匹配连接':'';
            count.textContent=current?'本页显示 '+visible.length+' 条，共 '+(c.flows_total ?? c.flows?.length ?? 0)+' 条；筛选作用于本页':'';
            empty.hidden=!!visible.length;table.hidden=!visible.length;
            visible.forEach(function(f){
                alive.add(f.id);var row=rows.get(f.id);
                if(!row){
                    row=E('tr',{},columns.map(label=>E('td',{'data-label':label})));
                    [1,2,3].forEach(function(i){row.children[i].appendChild(E('div',{},[E('div',{'class':'pg-flow-main'}),E('small',{'class':'pg-flow-sub'})]));});
                    var body=E('div'),fold=E('details',{},[E('summary',{},'技术详情'),body]);
                    fold.ontoggle=function(){if(fold.open)body.replaceChildren(details(row.pgFlow,row.pgCore));};
                    row.children[5].appendChild(fold);
                    row.children[6].appendChild(pg.button('关闭连接 '+f.id,function(){if(rows.get(f.id)===row)return closeFlow(f.id);},'pg-action pg-danger pg-x'));
                    rows.set(f.id,row);table.appendChild(row);
                }
                row.pgFlow=f;row.pgCore=c;
                function text(cell,value){value=String(value);if(cell.textContent!==value)cell.textContent=value;}
                function pair(i,main,sub){var block=row.children[i].firstChild;text(block.children[0],main || '—');text(block.children[1],sub || '');block.children[1].hidden=!sub;}
                var direct=directFlow(f), endpoints=f.endpoints || {}, target=endpoints.target || {},source=endpoints.source || {};
                text(row.children[0],f.id);
                pair(1,endpoint(target.host,target.port),endpoints.connected_peer?'连接 IP · '+endpoints.connected_peer:'');
                pair(2,endpoint(source.host,source.port),({tun:'TUN',socks:'SOCKS',http:'HTTP',dns:'DNS'})[endpoints.ingress] || endpoints.ingress);
                pair(3,direct?'直连':f.node,[(endpoints.network || '').toUpperCase(),direct?'':(f.protocol || '').toUpperCase(),direct?'':(f.carrier || '').toUpperCase()].filter(Boolean).join(' · '));
                text(row.children[4],pg.bytes(f.application_upload_bytes)+' / '+pg.bytes(f.application_download_bytes));
                var fold=row.children[5].firstChild;if(fold.open)fold.children[1].replaceChildren(details(f,c));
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
        return pg.page('活动连接','查看核心已建立连接的目标、来源、实际路径与累计流量。',[
            pg.section('活动连接',null,[E('div',{'class':'pg-editor-tools'},[pg.field('路径',path),pg.field('目标地址族',family),pg.field('排序',sort)]),
                E('div',{'class':'pg-flow-list'},table),empty,E('div',{'class':'pg-actions'},[first,next,count,E('small',{'class':'pg-help'},'仅统计核心连接，不含内核直连例外和 WAN 字节。代理域名的最终解析 IP 未获远端证据时不显示。')])]),
            pg.section('最近原因码',null,events)],E('div',{'class':'pg-approval'},[status]));
    },handleSaveApply:null,handleSave:null,handleReset:null
});
