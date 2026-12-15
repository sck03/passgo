'use strict';
'require view';
'require poll';
'require passgo as pg';
function flag(v, yes, no) { return v===true ? yes : v===false ? no : '状态未知'; }
function kernelHits(receipt) {
    if(!receipt || !receipt.direct)return '尚无有效核验';
    return ['IPv4','IPv6'].map(function(family){
        var d=receipt.direct[family];
        return family+(d ? ' '+d.packets+' 包 / '+d.bytes+' B' : ' 未配置');
    }).join('；')+'（'+receipt.time+'，本次装载以来）';
}
function confirmation(g) {
    if(g.confirmation==='pending' && g.pending>0) return g.pending+' 秒，超时恢复上次确认配置';
    return ({confirmed:'已确认',none:'无待确认变更',expired:'确认已到期，等待恢复',pending_unknown:'待确认，剩余时间未知'})[g.confirmation] || '状态未知';
}
return view.extend({
    load: function() { return pg.status().catch(function(){return {};}); },
    render: function(data) {
        var content = E('div',{'class':'pg-status-table'}), diagnostics=E('div',{'class':'pg-status-table','aria-live':'polite'}), cells=[], lastConfirmed='尚未确认';
        var last, identity=null, epoch=0, receipt=null;
        function stamp(c) {
            return c && typeof c.instance==='string' && c.instance && Number.isSafeInteger(c.generation) && Number.isSafeInteger(c.network_generation)
                ? [c.instance,c.generation,c.network_generation,c.running].join(':') : null;
        }
        function draw(value, fresh=true) {
            var c=value.core || {}, g=value.gateway || {};
            var coreStamp=stamp(c), key=coreStamp && coreStamp+':'+g.phase+':'+g.configured;
            if(key!==identity){identity=key;epoch++;receipt=null;diagnostics.replaceChildren();}
            last=value;
            if(fresh && value.core) lastConfirmed=new Date().toLocaleTimeString();
            var fileMatch=receipt ? flag(receipt.matches,'与保存文件一致','与保存文件不一致')+'（'+receipt.time+' 核对）':'与保存文件是否一致：未核对';
            var rows=[
                ['核心状态', flag(c.running,'运行中','已停止')], ['监督器阶段', g.phase && g.phase!=='unknown' ? g.phase : '状态未知'],
                ['最近读取核心快照', lastConfirmed],
                ['设备配置文件',flag(g.configured,'已保存','未找到')],
                ['核心实际配置',c.running===true && Number.isSafeInteger(c.generation) ? '运行代数 '+c.generation+'；'+fileMatch : flag(c.running,'运行版本未知','核心已停止')],
                ['系统接管核验', receipt ? receipt.network+'（'+receipt.time+'；不代表实测业务路径）' : '尚无本次实例的核验结果；可运行下方诊断'],
                ['内核直连例外命中',kernelHits(receipt)],
                ['包入口拒绝分类', c.resources?.udp_ingress?.packet_rejections ? JSON.stringify(c.resources.udp_ingress.packet_rejections) : '状态未知'],
                ['待确认时间', confirmation(g)],
                ['节点凭据文件', flag(g.credentials,'已保存','未找到')],
                ['出站模式', c.outbound_mode], ['节点 / 协议策略', (c.node_strategy || '—') + ' / ' + (c.protocol_strategy || '—')],
                ['到节点地址族', c.node_family], ['活动连接', Array.isArray(c.flows) ? c.flows.length : '状态未知'],
                ['协商上限', c.resources ? c.resources.limits : '未知'],
                ['实现范围', c.resources && c.resources.capabilities ? Object.keys(c.resources.capabilities).sort().map(function(k){return c.resources.capabilities[k];}).join('\n') : '未知'],
                ['本机 UDP 入口丢弃', c.resources && c.resources.udp_ingress ? c.resources.udp_ingress.packets+' 包 / '+c.resources.udp_ingress.bytes+' B；队列满 '+c.resources.udp_ingress.queue_full+'，队列关闭 '+c.resources.udp_ingress.queue_closed+'，关联上限 '+c.resources.udp_ingress.flow_limit+'，DNS 名额 '+c.resources.udp_ingress.dns_limit : '未知'],
                ['资源占用', c.resources ? '业务 '+c.resources.flows_used+'/'+c.resources.flows_limit+'（含建连），测速 '+c.resources.measurements_used+'/'+c.resources.measurements_limit+'，配置操作 '+c.resources.commands_used+'/'+c.resources.commands_limit : '未知'],
                ['订阅更新', flag(c.subscription_configured,c.subscription_update_status || '已配置','未配置')],
                ['应用上传 / 下载', c.application_upload_bytes==null || c.application_download_bytes==null ? '状态未知' : c.application_upload_bytes+' / '+c.application_download_bytes+' B'],
                ['共享上行限额', c.upload_bytes_per_second == null ? '—' : c.upload_bytes_per_second + ' B/s'],
                ['FakeIP 映射', c.fake_ip ? (c.fake_ip.used==null?'未知':c.fake_ip.used)+' / '+c.fake_ip.capacity+' · '+c.fake_ip.state : '未启用或未知']
            ];
            if(!cells.length) content.appendChild(E('table',{'class':'table'},rows.map(function(r){var cell=E('td',{'class':'td'});cells.push(cell);return E('tr',{'class':'tr'},[E('th',{'class':'th'},r[0]),cell]);})));
            rows.forEach(function(r,i){var text=String(r[1]==null?'—':r[1]);if(cells[i].textContent!==text)cells[i].textContent=text;});
        }
        function showDiagnostics(){
            var started=epoch;receipt=null;diagnostics.replaceChildren();draw(last,false);
            return pg.call('diagnostics').then(function(d){
                if(started!==epoch)return;
                var verified=({verified:'本次核验通过',unverified:'本次未能核验通过',not_active:'不在活动接管阶段'})[d.network_verification] || '状态未知';
                if(identity && stamp(d.file_check)===stamp(last.core) && d.phase===last.gateway?.phase){
                    receipt={matches:d.file_check.saved_file_matches,network:verified,time:new Date().toLocaleTimeString(),direct:d.network_verification==='verified'?d.kernel_direct:null};
                    draw(last,false);
                }
                var rows=Object.keys(d.dependencies || {}).map(k=>[k,flag(d.dependencies[k],'已安装','缺少')]);
                rows.push(['拥有状态',d.phase],['核心可执行',d.core_available],['TUN 设备',d.tun_available],['fw4 就绪',d.fw4_ready],['最近恢复原因',d.last_recovery_reason],['作用范围',d.capture_scope]);
                diagnostics.replaceChildren(pg.table(rows));
            });
        }
        draw(data);
        poll.add(function() { if (document.hidden) return Promise.resolve(); return pg.status().then(draw).catch(function(){draw({});}); }, 3);
        return pg.page('PassGo · 运行概览','旁路由只处理经所选接口、符合设备范围的流量。路由器自身出站保持系统网络路径。',[
            pg.section('运行状态','保存文件、核心加载和系统接管分别核对。静态内核直连不计入下方核心数据。',content),
            pg.section('诊断与控制','核对配置与网络规则只在主动诊断时执行，不会启动服务或更改网络。',[
                E('div',{'class':'pg-actions'},[pg.button('依赖与恢复诊断',showDiagnostics),pg.button('启动',function(){return pg.call('start');}),pg.button('停止并恢复网络',function(){return pg.call('stop');}),pg.button('确认本次网关配置',function(){return pg.call('confirm').then(()=>pg.notice('网关配置已由监督器确认；实际网络路径须单独核验。'));},'cbi-button-positive')]),diagnostics])]);
    }, handleSaveApply:null, handleSave:null, handleReset:null
});
