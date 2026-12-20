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
    load: function() {return Promise.allSettled([pg.summary(),pg.preflight()]).then(function(v){
        var value=v[0].status==='fulfilled'?v[0].value:{};value.preflight=v[1].status==='fulfilled'?v[1].value:null;return value;
    });},
    render: function(data) {
        var metrics=E('dl',{'class':'pg-metrics'}), cells={}, lastConfirmed='尚未确认';
        var diagnostics=E('div',{'aria-live':'polite'}), extra=E('div');
        var startup=E('div',{'class':'pg-startup','aria-live':'polite'});
        function startupStatus(value){
            if(!value || value.ready!==false){startup.replaceChildren();return;}
            startup.replaceChildren(E('strong',{},'启动检查未通过'),E('p',{},value.message || '请检查配置。'),
                E('a',{'class':'cbi-button cbi-button-edit',href:L.url('admin','services','passgo','profiles')+'#nodes'},'配置节点认证'),
                E('a',{'class':'cbi-button cbi-button-neutral',href:L.url('admin','services','passgo','logs')},'查看运行日志'));
        }
        startupStatus(data.preflight);
        function group(title,labels){
            return E('div',{},[E('h3',{'class':'pg-group-title'},title),E('table',{'class':'pg-data pg-facts'},labels.map(function(label){
                cells[label]=E('td');
                return E('tr',{},[E('th',{scope:'row'},label),cells[label]]);
            }))]);
        }
        ['核心状态','活动连接','应用上传','应用下载'].forEach(function(label){
            cells[label]=E('dd');metrics.appendChild(E('div',{},[E('dt',{},label),cells[label]]));
        });
        var content=E('div',{},[metrics,E('div',{'class':'pg-split'},[
            group('运行配置',['插件版本','核心实际配置','设备配置文件','节点凭据文件','订阅更新','最近读取时间']),
            group('网关接管',['监督器阶段','待确认时间','系统接管核验','内核直连例外命中'])
        ])]);
        var last, identity=null, epoch=0, receipt=null, details=null, ticket=0;
        var approval=pg.confirmation();
        function stamp(c) {
            return c && typeof c.instance==='string' && c.instance && Number.isSafeInteger(c.generation) && Number.isSafeInteger(c.network_generation)
                ? [c.instance,c.generation,c.network_generation,c.running].join(':') : null;
        }
        function draw(value, fresh=true) {
            var c=value.core || {}, g=value.gateway || {};
            var coreStamp=stamp(c), key=coreStamp && [coreStamp,g.phase,g.activation,g.configured].join(':');
            if(key!==identity){identity=key;epoch++;receipt=null;details=null;diagnostics.replaceChildren();extra.replaceChildren();}
            if(fresh)approval.update(g);
            if(c.resources)details=c;
            var info=details || c;
            last=value;
            if(fresh && value.core) lastConfirmed=new Date().toLocaleTimeString();
            var fileMatch=receipt ? flag(receipt.matches,'与保存文件一致','与保存文件不一致')+'（'+receipt.time+' 核对）':'与保存文件是否一致：未核对';
            var rows=[
                ['核心状态', flag(c.running,'运行中','已停止')], ['监督器阶段', ({active:'活动中',starting:'启动中',blocked:'已阻断',stopped:'已停止'})[g.phase] || '状态未知'],
                ['插件版本',g.version || '未知'], ['最近读取时间', lastConfirmed],
                ['设备配置文件',flag(g.configured,'已保存','未找到')],
                ['核心实际配置',c.running===true && Number.isSafeInteger(c.generation) ? '运行代数 '+c.generation+'；'+fileMatch : flag(c.running,'运行版本未知','核心已停止')],
                ['系统接管核验', receipt ? receipt.network+'（'+receipt.time+'；不代表实测业务路径）' : '尚无本次实例的核验结果'],
                ['内核直连例外命中',kernelHits(receipt)],
                ['待确认时间', confirmation(g)],
                ['节点凭据文件', flag(g.credentials,'已保存','未找到')],
                ['活动连接', c.active_flows ?? (Array.isArray(c.flows) ? c.flows.length : '状态未知')],
                ['应用上传',pg.bytes(c.application_upload_bytes)],['应用下载',pg.bytes(c.application_download_bytes)],
                ['订阅更新', identity && !details && c.subscription_configured==null ? '尚未读取资源详情' : flag(info.subscription_configured,info.subscription_update_status || '已配置','未配置')]
            ];
            cells['核心状态'].setAttribute('data-state',flag(c.running,'running','stopped'));
            rows.forEach(function(r){var cell=cells[r[0]], text=String(r[1] ?? '—');if(cell.textContent!==text)cell.textContent=text;});
        }
        async function resources(){
            var started=epoch, result=await pg.status(), c=result.core;
            if(!identity || started!==epoch || stamp(c)!==stamp(last.core))throw new Error('运行状态已变化，请重新读取详情。');
            details=c;draw(last,false);
            var resources=c.resources, limits=resources?['flows','measurements','commands'].map(function(key,i){
                return [['业务连接（含建连）','按需测量','配置操作'][i],resources[key+'_used'],resources[key+'_limit']];
            }):[];
            extra.replaceChildren(limits.length?pg.grid('核心资源',['资源','已用','上限'],limits):E('p',{},'资源占用未知'),pg.table([
                ['读取时间',new Date().toLocaleTimeString()],['出站模式', c.outbound_mode], ['节点 / 协议策略', (c.node_strategy || '—') + ' / ' + (c.protocol_strategy || '—')],
                ['到节点地址族', c.node_family],
                ['包入口拒绝分类', c.resources?.udp_ingress?.packet_rejections ? JSON.stringify(c.resources.udp_ingress.packet_rejections) : '状态未知'],
                ['协商上限', c.resources ? c.resources.limits : '未知'],
                ['实现范围', c.resources && c.resources.capabilities ? Object.keys(c.resources.capabilities).sort().map(function(k){return c.resources.capabilities[k];}).join('\n') : '未知'],
                ['本机 UDP 入口丢弃', c.resources && c.resources.udp_ingress ? c.resources.udp_ingress.packets+' 包 / '+c.resources.udp_ingress.bytes+' B；队列满 '+c.resources.udp_ingress.queue_full+'，队列关闭 '+c.resources.udp_ingress.queue_closed+'，关联上限 '+c.resources.udp_ingress.flow_limit+'，DNS 名额 '+c.resources.udp_ingress.dns_limit : '未知'],
                ['共享上行限额', c.upload_bytes_per_second == null ? '—' : c.upload_bytes_per_second + ' B/s'],
                ['FakeIP 映射', c.fake_ip ? (c.fake_ip.used==null?'未知':c.fake_ip.used)+' / '+c.fake_ip.capacity+' · '+c.fake_ip.state : '未启用或未知']
            ]));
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
                diagnostics.replaceChildren(E('p',{'class':'pg-status-note'},verified),pg.table(rows));
            });
        }
        draw(data);
        function refresh(){
            if(document.hidden)return Promise.resolve();
            var request=++ticket;
            return pg.summary().then(function(v){if(ticket===request)draw(v);},function(){if(ticket===request)draw({});});
        }
        poll.add(refresh,3);
        return pg.page('运行状态',null,[
            pg.section('运行状态',null,[startup,content,E('small',{'class':'pg-help'},'流量统计来自当前核心。')]),
            pg.section('核心资源',null,[E('div',{'class':'pg-toolbar'},[pg.button('读取资源详情',resources,'pg-action pg-refresh')]),extra]),
            pg.section('接管诊断','只读核验，不改变当前接管。',[pg.button('依赖与恢复诊断',showDiagnostics,'pg-action pg-refresh'),diagnostics])
        ],E('div',{'class':'pg-approval'},[approval.element,
            pg.button('启动',async function(){try{await pg.call('start');startupStatus(null);}catch(error){startupStatus(error.details || {ready:false,message:error.message});throw error;}},'cbi-button cbi-button-apply pg-primary'),
            pg.button('停止并恢复网络',()=>pg.call('stop'),'pg-action pg-stop pg-danger')]));
    }, handleSaveApply:null, handleSave:null, handleReset:null
});
