'use strict';
'require view';
'require poll';
'require passgo as pg';

// Endpoint metadata is only returned by this explicit, local paginated read.
async function readPage(data, after) {
    if(!data.core)return data;
    var observed=data.core;
    var page=await pg.call('flow_page',[after==null?'':String(after),observed.instance,String(observed.generation)],['after','instance','generation']);
    var health=page.health;
    if(!pg.sameScope(observed,health)){
        var error=new Error('连接上下文已改变，请重新读取。');
        error.scopeChanged=true;throw error;
    }
    if(!Number.isSafeInteger(health.sequence) || health.sequence<observed.sequence ||
        !Number.isSafeInteger(health.active_flows) ||
        (page.after ?? null)!==(after ?? null) || !Array.isArray(page.flows) ||
        page.flows.length>7 || page.flows.length>health.active_flows ||
        page.flows.some((flow,i)=>!flow.endpoints || !Number.isSafeInteger(flow.id) ||
            flow.id<=(i?page.flows[i-1].id:after ?? 0)) ||
        page.next!=null && page.next!==page.flows.at(-1)?.id)throw new Error('连接分页回执不完整，请重新读取。');
    var core=Object.assign({},observed,{sequence:health.sequence,application_upload_bytes:health.application_upload_bytes,
        application_download_bytes:health.application_download_bytes,flows_total:health.active_flows,
        application_upload_rate:health.application_upload_rate,application_download_rate:health.application_download_rate,
        flows:page.flows,flows_after:page.after,flows_next:page.next});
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
    var u=flow.udp, carrier=String(flow.carrier || '').toUpperCase();
    function counts(label,record,items){
        items.forEach(([name,key,unit])=>add(label+' · '+name,record[key]==null?'未知':record[key]+(unit || '')));
    }
    if(u){
        counts('UDP 业务包',u,[['已提交','sent'],['回包入队','received'],['回包丢弃','dropped'],
            ['其中公平份额不足','fair_share_dropped'],['旧路径丢弃','stale_dropped'],['出站等待次数','send_waits']]);
        counts('UDP 队列',u,[['出站占用','send_queue_bytes',' B'],['出站峰值','send_peak_bytes',' B'],
            ['回包占用','reply_queue_bytes',' B'],['回包峰值','reply_peak_bytes',' B']]);
    }else if(flow.endpoints?.network?.toLowerCase()==='udp')add('UDP 业务包','未采集');
    if(carrier==='H2' && flow.mode==='stream-dgram')add('UDP 承载','H2 流内封装');
    if(carrier==='H3' && flow.datagrams?.detail){
        var d=flow.datagrams, t=d.detail;
        counts('H3 传输记录',d,[['已提交','sent'],['收到的匹配记录','received'],['激活前丢弃','inactive_dropped'],
            ['队列丢弃','queue_dropped'],['过大','too_large'],['发送失败','send_failed'],['发送等待','send_wait_micros',' μs']]);
        counts('H3 队列',t,[['入队','enqueued'],['字节不足','byte_dropped'],['公平份额不足','fair_dropped'],
            ['请求关闭','closed_dropped'],['修复存储不足','repair_dropped'],['占用','queued_bytes',' B'],
            ['峰值','peak_bytes',' B'],['最长排队','max_queue_micros',' μs']]);
        if(t.needs || t.repair_peak_bytes)counts('缺口修复',t,[['NEED 次数','needs'],['NEED 字节','need_bytes',' B'],
            ['修复占用','repair_bytes',' B'],['修复峰值','repair_peak_bytes',' B']]);
        add('计数范围','匹配记录不等于应用交付；发送成功不代表对端收到。');
    }else if(carrier==='H3')add('H3 传输记录','未采集');
    return facts.length?pg.table(facts):E('p',{'class':'pg-count'},'暂无额外技术参数');
}
return view.extend({
    readPage:readPage,
    load:async function(){var data=await pg.status();try{return await this.readPage(data,null);}catch(_){return Object.assign({},data,{core:null});}},
    render:function(data){
        var current=data.core, rows=new Map(), events=E('div'), priorEvents;
        var status=E('span',{'class':'pg-count',role:'status'}), count=E('span',{'class':'pg-count'});
        var sequence=0, writing=false, paging=false, reading=false;
        var path=pg.select([['','全部路径'],['direct','核心直连'],['proxy','代理']],'');
        var family=pg.select([['','全部地址族'],['IPv4','IPv4'],['IPv6','IPv6'],['未验证','目标未验证']],'');
        var sort=pg.select([['id','编号'],['application_download_bytes','下载量'],['application_upload_bytes','上传量']],'id');
        var empty=E('p',{'class':'pg-empty'});
        var stale=false;
        sort.onchange=path.onchange=family.onchange=function(){draw({core:current},stale);};
        function usable(){return !!current && !stale && !writing && !paging;}
        function sync(){
            first.pgSync();next.pgSync();retry.pgSync();
            rows.forEach(row=>row.children[6].firstChild.pgSync());
        }
        function failed(message,clear){
            if(clear)draw({core:null});
            stale=true;
            status.textContent=message;
            sync();
        }
        async function refresh(){
            if(document.hidden || writing || paging || reading || table.parentElement?.closest('[hidden]') || table.isConnected===false)return;
            reading=true;
            var ticket=++sequence, observed=current, changed=false;
            try {
                var data=await pg.status();
                if(ticket!==sequence || document.hidden)return;
                var same=pg.sameScope(observed,data.core);
                if(same && data.core.sequence<observed.sequence)return;
                changed=!same;
                var value=await readPage(data,same?observed.flows_after:null);
                if(ticket===sequence && !document.hidden)draw(value);
            } catch(error) {
                if(ticket===sequence)failed('连接详情未确认，请重新读取。',changed || error.scopeChanged);
            } finally {reading=false;sync();}
        }
        async function page(after){
            if(!usable() || reading)return;
            var observed=current, ticket=++sequence;
            paging=true;sync();
            try {
                var value=await readPage({core:observed},after);
                if(ticket===sequence)draw(value);
            } catch(error) {
                if(ticket===sequence)failed('翻页未确认，请重新读取。',error.scopeChanged);
            } finally {paging=false;sync();}
        }
        var first=pg.button('首页',()=>page(null),'pg-action',()=>usable() && !reading);
        var next=pg.button('下一页',()=>page(current.flows_next),'pg-action',()=>usable() && !reading && current.flows_next!=null);
        var retry=pg.button('重新读取',refresh,'pg-action pg-refresh',()=>!writing && !paging && !reading);
        async function closeFlow(id){
            if(!usable())return;
            writing=true;sync();
            var observed=current, ticket=++sequence, accepted=false, changed=false;
            try {
                var confirmed=await pg.mutate('close_flow',[String(id)],['id'],observed);
                accepted=true;
                changed=!pg.sameScope(observed,confirmed);
                if(!changed && confirmed.sequence<observed.sequence)throw new Error('操作回执已过期');
                var value=await readPage({core:confirmed},changed?null:observed.flows_after);
                if(ticket===sequence)draw(value);
            } catch(error) {
                if(ticket===sequence)failed(accepted?'关闭请求已接收，连接详情读取失败，请重新读取。':
                    '未确认关闭结果，请先只读核对。',changed || error.scopeChanged);
            } finally {writing=false;sync();}
        }

        var columns=['编号','目标','来源','路径','上传 / 下载','详情','操作'];
        var table=E('table',{'class':'pg-data pg-grid pg-flows','aria-label':'活动连接'},[E('tr',{},columns.map(s=>E('th',{scope:'col'},s)))]);
        function draw(value,keepStale=false){
            if(!pg.sameScope(current,value.core)){rows.forEach(row=>row.remove());rows.clear();}
            current=value.core;
            stale=keepStale;
            var c=current || {}, alive=new Set();
            if(!stale)status.textContent=current?'已读取活动连接':'核心状态未知，连接操作已停用。';
            var visible=(c.flows || []).filter(function(f){
                return (!path.value || path.value===(directFlow(f)?'direct':'proxy')) &&
                    (!family.value || family.value===familyLabel(f.target_family));
            }).sort((a,b)=>sort.value==='id'?a.id-b.id:b[sort.value]-a[sort.value] || a.id-b.id);
            empty.textContent=!current?'核心状态未知':!c.flows?.length?c.flows_after!=null?'本页已空，可返回首页':'暂无活动连接':!visible.length?'无匹配连接':'';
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
                    row.children[6].appendChild(pg.button('关闭连接 '+f.id,function(){if(rows.get(f.id)===row)return closeFlow(f.id);},'pg-action pg-danger pg-x',()=>usable() && rows.get(f.id)===row));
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
            sync();
        }
        draw(data);poll.add(refresh,3);
        return pg.page('活动连接','查看核心已建立连接的目标、来源、实际路径与累计流量。',[
            pg.section('活动连接',null,[
                E('div',{'class':'pg-actions'},[first,next,retry,count]),
                E('div',{'class':'pg-editor-tools'},[pg.field('路径',path),pg.field('目标地址族',family),pg.field('排序',sort)]),
                E('div',{'class':'pg-flow-list'},table),empty,
                E('small',{'class':'pg-help'},'仅统计核心连接，不含内核直连例外和 WAN 字节。目标 IP 仅在远端确认后显示。')]),
            pg.section('最近原因码',null,events)],E('div',{'class':'pg-approval'},[status]));
    },handleSaveApply:null,handleSave:null,handleReset:null
});
