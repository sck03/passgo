'use strict';
'require view';
'require poll';
'require passgo as pg';
'require passgo_checks as checks';
function flag(v, yes, no) {return v===true?yes:v===false?no:'状态未知';}
function quota(used,limit) {
    if(used==null || limit==null)return '未知';
    return used+' 条（配额 '+(limit===0?'未设置':limit+' 条')+'）';
}
function confirmation(g) {
    if(g.confirmation==='pending' && g.pending>0)return g.pending+' 秒，超时恢复上次确认配置';
    return ({confirmed:'已确认',none:'无待确认变更',expired:'确认已到期，等待恢复',pending_unknown:'待确认，剩余时间未知'})[g.confirmation] || '状态未知';
}
function stamp(c) {return c && c.instance && Number.isSafeInteger(c.generation) && Number.isSafeInteger(c.network_generation)?
    [c.instance,c.generation,c.network_generation,c.running].join(':'):null;}
return view.extend({
    load:function(){return Promise.allSettled([pg.dashboard(),pg.status()]).then(function(values){
        var data=values[0].status==='fulfilled'?values[0].value:{};
        data.strategy=values[1].status==='fulfilled'?values[1].value.core:null;return data;
    });},
    render:function(data){
        var cells={},last={},identity=null,epoch=0,ticket=0,mutation=0,receipt=null,previous=null,busy=false;
        var modeSnapshot=data.strategy || null,modeButtons=[],serviceButtons=[],diagnostics=E('div'),extra=E('div');
        var approval=pg.confirmation(),startup=E('div',{'class':'pg-startup','aria-live':'polite'});
        var pending=E('div',{'class':'pg-confirmation-banner'},approval.element);
        var service=E('div',{'class':'pg-service-card'});
        var progress=E('p',{'class':'pg-service-guidance',role:'status','aria-live':'polite'});
        function startupStatus(value){
            startup.replaceChildren();
            if(value?.ready!==false)return;
            startup.appendChild(E('strong',{},'启动检查未通过'));
            startup.appendChild(E('p',{},value.message || '请检查配置。'));
            var code=value.code || '',links;
            if(['GATEWAY_CONFIGURATION_INVALID','GATEWAY_CLIENTS_REQUIRED','INTERFACE_NOT_FOUND'].includes(code))
                links=[['gateway','','网关设置']];
            else if(['TUN_NOT_CONFIGURED','TUN_IPV6_REQUIRED','CONTROL_ENDPOINT_REQUIRED'].includes(code))
                links=[['profiles','#tun','入站与 TUN']];
            else if(code==='GATEWAY_DNS_REQUIRED')
                links=[['profiles','#dns','DNS 设置'],['profiles','#tun','入站与 TUN']];
            else if(['FAKE_IP_STORE_INVALID','FAKE_IP_STORE_BUSY'].includes(code))links=[['profiles','#dns','DNS 设置']];
            else if(['MISSING_DEPENDENCY','UNSUPPORTED_OPENWRT'].includes(code))
                links=[['maintenance/status','','更新与依赖']];
            else if(code==='FW4_NOT_READY')links=[['gateway','','网关设置']];
            else links=[['profiles','#nodes','配置节点']];
            links.forEach(function(link){startup.appendChild(E('a',{'class':'cbi-button',href:L.url('admin','services','passgo',...link[0].split('/'))+link[1]},link[2]));});
            startup.appendChild(E('a',{'class':'cbi-button',href:L.url('admin','services','passgo','maintenance','logs')},'查看日志'));
        }
        function metric(label){cells[label]=E('dd');return E('div',{},[E('dt',{},label),cells[label]]);}
        function traffic(label,total){return E('div',{'class':'pg-traffic-card'},[
            E('dl',{'class':'pg-rate'},metric(label)),E('dl',{'class':'pg-total'},metric(total))]);}
        function facts(labels){return E('table',{'class':'pg-data pg-facts'},labels.map(function(label){
            cells[label]=E('td');return E('tr',{},[E('th',{scope:'row'},label),cells[label]]);
        }));}
        var connectivity=checks.create();
        var state=E('dl',{'class':'pg-service-state'},metric('核心状态'));
        var capture=E('dl',{'class':'pg-capture-state','aria-label':'接管与确认'},[metric('网络接管'),metric('变更确认')]);
        var cards=E('div',{'class':'pg-traffic-grid','aria-label':'应用流量'},[
            traffic('上传速度','累计上传'),traffic('下载速度','累计下载'),
            E('div',{'class':'pg-traffic-card pg-flow-card'},[E('dl',{'class':'pg-rate'},metric('活动连接')),
                E('a',{'class':'pg-text-link',href:L.url('admin','services','passgo','maintenance','connections')},'查看活动连接')])]);
        var processStats=E('dl',{'class':'pg-process-summary'},[metric('核心内存'),metric('核心 CPU')]);
        var recent=E('p',{'class':'pg-status-note'});
        var strategy=facts(['配置版本','活动出口样本','节点候选','节点策略','协议策略','协议候选']);
        var technical=facts(['核心实际配置','设备配置文件','节点凭据文件','待确认时间','系统接管核验','内核直连例外命中']);
        var version=E('span',{'class':'pg-count'});
        function put(label,text){var node=cells[label];text=String(text ?? '状态未知');if(node.textContent!==text)node.textContent=text;}
        function syncModes(){modeButtons.forEach(function(item){
            item.button.disabled=pg.transition(last.gateway) || busy || !modeSnapshot?.running;
            item.button.setAttribute('aria-pressed',String(modeSnapshot?.outbound_mode===item.value));
        });
            serviceButtons.forEach(item=>{item.button.disabled=!item.enabled();});
            var names=Object.fromEntries((modeSnapshot?.strategy_catalog || []).map(item=>[item.key,item.label]));
            var nodes=modeSnapshot?.nodes;
            put('配置版本',modeSnapshot?.generation);
            var observed=modeSnapshot?.flows?.[0];
            put('活动出口样本',observed?(observed.selection_reason==='DIRECT_RULE'?'规则直连':
                [observed.node,observed.protocol,observed.carrier].filter(Boolean).join(' / ') || '未知'):
                modeSnapshot?'本页暂无连接':'未读取');
            var fault=modeSnapshot?.events?.slice().reverse().find(event=>
                /^(?:OPEN_[A-Z_]+|ANCHOR_RECOVERY_[A-Z_]+|DNS_UNAVAILABLE|DIAL|DENIED|TIMEOUT|EXPIRED|TRANSPORT_CLOSED|TRANSPORT_IO|FORWARD_IO|UDP_[A-Z_]*DROP|[A-Z_]+_FAILED)(?: |$)/.test(event.reason));
            var summary='最近异常 · ';
            if(!fault)summary+=modeSnapshot?'本次快照未见异常':'等待核心快照';
            else{
                var parts=fault.reason.split(' '),code=parts.shift();
                var desc=['EXPIRED','OPEN_EXPIRED'].includes(code)?pg.expiry(code,Object.fromEntries(parts.map(s=>s.split('=')))):'';
                summary+=(fault.flow_id!=null?'连接 #'+fault.flow_id+' · ':'')+desc+code;
            }
            if(recent.textContent!==summary)recent.textContent=summary;
            put('节点候选',nodes?.length?nodes[0]+(nodes.length>1?' 等 '+nodes.length+' 个':''):null);
            put('节点策略',modeSnapshot?names[pg.strategyKey(modeSnapshot.node_strategy)] || '状态未知':null);
            put('协议策略',modeSnapshot?names[pg.strategyKey(modeSnapshot.protocol_strategy)] || '状态未知':null);
            put('协议候选',Array.isArray(modeSnapshot?.protocol_order) && modeSnapshot.protocol_order.length?modeSnapshot.protocol_order.map(key=>modeSnapshot.protocol_catalog?.find(p=>p.key===key.toLowerCase())?.label || key).join(' / '):null);
        }
        var modes=E('div',{'class':'pg-actions','aria-label':'出站模式'},['rule','global','direct'].map(function(value,index){
            var button=pg.button(['规则分流','全局代理','全部直连'][index],async function(){
                var observed=modeSnapshot;if(!observed || busy)return;
                busy=true;++ticket;++mutation;syncModes();
                try {
                    var next=await pg.mutate('set',['mode',value,''],['kind','value','strategy'],observed);
                    modeSnapshot=next;draw({core:next,gateway:last.gateway},false);
                } catch(error){modeSnapshot=null;throw error;}
                finally {busy=false;syncModes();}
            },'pg-action',()=>!pg.transition(last.gateway) && !busy && !!modeSnapshot?.running);
            modeButtons.push({value:value,button:button});return button;
        }));
        function draw(value,fresh=true){
            var c=value.core || {},g=value.gateway || {},now=performance.now();
            var key=stamp(c) && [stamp(c),g.phase,g.activation,g.configured].join(':');
            if(key!==identity){identity=key;epoch++;receipt=null;previous=null;connectivity.invalidate();diagnostics.replaceChildren();extra.replaceChildren();
                ['上传速度','下载速度','核心内存','核心 CPU'].forEach(label=>put(label,'状态未知'));}
            if(modeSnapshot && (!stamp(c) || stamp(c)!==stamp(modeSnapshot)))modeSnapshot=null;
            if(fresh)approval.update(g);
            last=value;version.textContent=g.version || '版本未知';
            put('核心状态',g.phase==='uninitialized'?'尚未初始化':flag(c.running,'运行中','已停止'));
            var waiting=g.phase==='preparing' && g.interface_waiting===true;
            var fault=g.failure_blocked===true || g.phase==='blocked' || g.phase==='active' && c.running===false;
            service.setAttribute('data-state',fault?'fault':c.running===true?'running':c.running===false?'stopped':'unknown');
            put('网络接管',waiting?(g.failure_blocked?'阻断中，等待入口':'等待入口就绪'):({uninitialized:'尚未接管',active:'已接管',stopped:'已恢复原网络',blocked:'故障阻断中',preparing:'准备接管',starting:'正在启动',recovering:'正在恢复'})[g.phase]);
            put('变更确认',({confirmed:'已确认',none:'无待确认变更',pending:'等待确认',expired:'已到期，等待恢复',pending_unknown:'等待核对'})[g.confirmation]);
            cells['变更确认'].setAttribute('data-state',g.confirmation || 'unknown');
            cells['网络接管'].setAttribute('data-state',g.phase || 'unknown');
            pending.hidden=!['pending','pending_unknown','expired'].includes(g.confirmation);
            var uncertain=!g.phase || g.phase==='unknown' || g.phase==='active' && c.running!==true;
            progress.setAttribute('data-tone',fault?'error':uncertain?'warning':'normal');
            progress.textContent=waiting?(g.failure_blocked?'原故障阻断仍在。':'')+'正在等待网关入口全部就绪。可在网关设置刷新接口，或停止并恢复网络后修改设置。':
                g.phase==='blocked'?'接管已进入故障阻断。请查看日志；停止服务可请求恢复原网络。':
                g.phase==='active' && c.running!==true?'接管记录仍在，核心状态尚未确认。请刷新状态并查看日志，必要时停止并恢复网络。':
                uncertain?'暂时无法核对网络接管状态。请刷新状态或查看日志。':
                ['pending','pending_unknown','expired'].includes(g.confirmation)?'请先核对终端网络，再确认本次变更；超时将恢复上次配置。':
                pg.transition(g)?'正在应用或恢复，请等待状态核对；启动错误可在运行日志查看。':
                g.phase==='active' && c.running===true?'核心运行中，网络接管已确认。修改配置后需要重新应用。':
                g.configured===true?'配置已保存。启动后依次核对核心、网络接管和变更确认。':'请先保存配置，再启动并核对接管状态。';
            put('活动连接',c.active_flows ?? c.flows_total ?? c.flows?.length);
            put('累计上传',pg.bytes(c.application_upload_bytes));put('累计下载',pg.bytes(c.application_download_bytes));
            if(fresh){
                var duration=previous?(now-previous.time)/1000:0;
                ['upload','download'].forEach(function(direction,index){
                    var rate=c['application_'+direction+'_rate'];
                    var valid=identity && c.running===true && duration>0 && duration<=10 && Number.isSafeInteger(rate) && rate>=0;
                    put(['上传速度','下载速度'][index],valid?pg.bytes(rate)+'/s':identity && c.running===true?'待采样':'状态未知');
                });
                var p=value.process,old=previous?.process,cpu=null;
                put('核心内存',pg.bytes(p?.rss_bytes));
                if(p && old && p.identity===old.identity && p.system_ticks>old.system_ticks && p.cpu_ticks>=old.cpu_ticks && duration<=15)
                    cpu=(p.cpu_ticks-old.cpu_ticks)*p.cpu_count*100/(p.system_ticks-old.system_ticks);
                put('核心 CPU',Number.isFinite(cpu)?cpu.toFixed(1)+'%':'状态未知');
                previous=identity?{time:now,process:p}:null;
            }
            put('设备配置文件',flag(g.configured,'已保存','未找到'));put('节点凭据文件',flag(g.credentials,'已保存','未找到'));
            put('待确认时间',confirmation(g));
            put('核心实际配置',receipt?flag(receipt.matches,'与保存文件一致','与保存文件不一致'):'未核对');
            put('系统接管核验',receipt?receipt.network+'（'+receipt.time+'）':'尚无本次实例的核验结果');
            put('内核直连例外命中',receipt?.direct?['IPv4','IPv6'].map(function(family){var d=receipt.direct[family];
                return family+(d?' '+d.packets+' 包 / '+d.bytes+' B':' 未配置');}).join('；'):'尚无有效核验');
            syncModes();
        }
        async function resources(){
            var started=epoch,observed=mutation,c=(await pg.status()).core;
            if(busy || observed!==mutation || started!==epoch || !identity || stamp(c)!==stamp(last.core))throw new Error('状态已变化，请重新读取。');
            c=await pg.mutate('core_diagnostics',[],[],c);
            if(busy || observed!==mutation || started!==epoch || !c || stamp(c)!==stamp(last.core))throw new Error('状态已变化，请重新读取。');
            modeSnapshot=c;syncModes();
            var r=c.resources,remote=r?.remote,cap=remote?.capacity,udp=r?.udp_ingress;
            extra.replaceChildren(pg.table([
                ['核心内存（RSS）',pg.bytes(last.process?.rss_bytes)],
                ['按占用分摊内存（PSS）',pg.bytes(last.process?.pss_bytes)],
                ['匿名内存',pg.bytes(last.process?.anonymous_bytes)],
                ['出站模式',c.outbound_mode],['节点策略',c.node_strategy],['协议策略',c.protocol_strategy],
                ['共享上行限额',c.upload_bytes_per_second===0?'未限速':pg.bytes(c.upload_bytes_per_second)+'/s'],
                ['大流有效上限',c.bulk_bytes_per_second===0?'未限速':c.bulk_bytes_per_second==null?'未知':pg.bytes(c.bulk_bytes_per_second)+'/s'],
                ['网络变化监视',flag(c.network_monitor_active,'已启用','未启用')],
                ['冷却与待确认',c.cooldowns?.map(x=>x.layer+' / '+x.reason+' · 冷却 '+x.cooling_scopes+' · 待确认 '+x.awaiting_confirmation_scopes+' · 最长 '+x.max_retry_after_ms+' ms').join('\n') || '暂无记录'],
                ['业务 / 测量 / 控制名额',r?[quota(r.flows_used,r.flows_limit),r.measurements_used+' / '+r.measurements_limit,r.commands_used+' / '+r.commands_limit].join('；'):'未知'],
                ['本机缓冲预留',r?pg.bytes(r.flow_buffer_used)+' / '+pg.bytes(r.flow_buffer_limit)+'，其中承载 '+pg.bytes(r.connection_buffer_used):'未知'],
                ['入口丢弃合计',udp?(udp.packets ?? '未知')+' 次 / '+pg.bytes(udp.bytes):'未知'],
                ['入口解析拒绝（传输层可能未知）',udp?.packet_rejections?Object.entries(udp.packet_rejections).map(([key,value])=>key+' '+value+' 次').join('，') || '暂无记录':'未采集'],
                ['缓存保留',flag(r?.memory?.retention_suppressed,'暂缓保留','允许保留')],
                ['UDP 入口丢弃',udp?'关联缓冲不足 '+udp.flow_limit+' 包，队列满 '+udp.queue_full+' 包，队列关闭 '+udp.queue_closed+' 包，DNS 忙 '+udp.dns_limit+' 包':'未知'],
                ['等待连接 / 底层承载',c.resources?[c.resources.pending_used+' / '+c.resources.pending_limit,c.resources.connections_used+' 条（含建立中）；单条复用 '+(c.resources.streams_per_connection ?? '协商额度')].join('；'):'未知'],
                ['远端容量采样',cap?remote.node+' / '+remote.carrier+'，业务 '+quota(cap.global_used,cap.global_limit)+'，当前身份 '+quota(cap.device_used,cap.device_limit ?? 0)+'，缓冲预留 '+pg.bytes(cap.buffer_used)+' / '+pg.bytes(cap.buffer_limit)+'，其中承载 '+pg.bytes(cap.connection_buffer_used)+'（读取时样本年龄 '+remote.age_ms+' ms，非实时）':'尚未采样'],
                ['远端设备业务',cap?'建立中 '+cap.opening+' · TCP '+cap.tcp+' · UDP '+cap.udp+' · 分离 '+cap.detached:'未采样'],
                ['远端待处理',cap?'全局 '+cap.pending_used+' / '+(cap.pending_limit===0?'不排队':cap.pending_limit)+'，设备 '+cap.device_pending_used+' / '+(cap.device_pending_limit===0?'不排队':cap.device_pending_limit):'未采样'],
                ['实现范围',c.resources?.capabilities?Object.values(c.resources.capabilities).join('\n'):'未知']
            ]));
        }
        function showDiagnostics(){
            var started=epoch,observed=mutation;receipt=null;draw(last,false);
            return pg.call('diagnostics').then(function(d){
                if(started!==epoch || observed!==mutation || busy)return;
                var network=({verified:'本次核验通过',unverified:'本次未能核验通过',not_active:'不在活动接管阶段'})[d.network_verification] || '状态未知';
                if(identity && stamp(d.file_check)===stamp(last.core) && d.phase===last.gateway?.phase){
                    receipt={matches:d.file_check.saved_file_matches,network:network,time:new Date().toLocaleTimeString(),direct:d.network_verification==='verified'?d.kernel_direct:null};draw(last,false);
                }
                diagnostics.replaceChildren(pg.table(Object.keys(d.dependencies || {}).map(k=>[k,flag(d.dependencies[k],'已安装','缺少')])));
            });
        }
        var reading=false;
        async function readState(force){
            var request=++ticket;
            var value=await pg.dashboard().catch(()=>({}));
            if(request!==ticket)return;
            draw(value);
            if((force || !modeSnapshot) && stamp(value.core)){
                var next=await pg.status().then(x=>x.core,()=>null);
                if(request===ticket && stamp(next)===stamp(value.core)){
                    modeSnapshot=next;syncModes();
                }
            }
        }
        async function refresh(){
            if(connectivity.element.isConnected===false){connectivity.tick();return;}
            if(document.hidden){previous=null;return;}
            if(busy || reading)return;
            reading=true;
            try{await readState(false);}
            finally{reading=false;}
            if(!busy)connectivity.tick();
        }
        draw(data);poll.add(refresh,3);
        service.appendChild(E('div',{'class':'pg-service-main'},[E('div',{'class':'pg-service-symbol','aria-hidden':'true'}),E('div',{},[E('h3',{},'PassGo 服务'),state])]));
        service.appendChild(capture);
        function serviceButton(label,action,style,enabled=()=>!busy){
            var button=pg.button(label,async function(){
                if(busy || !enabled())return;
                busy=true;++ticket;++mutation;syncModes();
                try{await action();}
                finally{
                    modeSnapshot=null;
                    try{await readState(true);}
                    finally{busy=false;syncModes();}
                }
            },style,enabled);
            serviceButtons.push({button:button,enabled:enabled});return button;
        }
        function canStart(){
            return !pg.transition(last.gateway) && !busy && !canStop() &&
                (last.core?.running===false || ['uninitialized','stopped'].includes(last.gateway?.phase));
        }
        function canStop(){
            return !busy && (last.core?.running===true ||
                ['active','blocked','preparing','starting','recovering'].includes(last.gateway?.phase));
        }
        var shortcuts=E('div',{'class':'pg-actions pg-service-actions'},[
            serviceButton('启动',async function(){try{await pg.call('start');startupStatus(null);}catch(error){startupStatus(error.details || {ready:false,message:error.message});throw error;}},'pg-primary pg-play',canStart),
            serviceButton('停止并恢复网络',()=>pg.call('stop'),'pg-action pg-stop pg-danger',canStop),
            serviceButton('刷新状态',()=>{},'pg-action pg-refresh'),
            E('a',{'class':'cbi-button',href:L.url('admin','services','passgo','maintenance','logs')},'运行日志')
        ]);
        service.appendChild(shortcuts);
        service.appendChild(progress);
        syncModes();
        return pg.page('运行概览',null,[pg.section('运行状态',null,[startup,pending,
            E('div',{'class':'pg-overview-grid'},[service,E('div',{'class':'pg-route-card'},[
                E('h3',{},'新连接策略'),modes,strategy,E('p',{'class':'pg-help'},'切换仅影响后续新连接。出口与异常来自上次完整读取。'),
                E('a',{'class':'pg-text-link',href:L.url('admin','services','passgo','proxies')},'调整代理策略')])]),
            recent,
            E('div',{'class':'pg-traffic-head'},[E('h3',{},'应用流量'),E('span',{'class':'pg-help'},'来自当前核心；首个采样显示未知')]),cards,
            E('div',{'class':'pg-overview-footer'},[processStats,E('div',{'class':'pg-shortcuts'},[
                E('a',{'class':'pg-text-link',href:L.url('admin','services','passgo','profiles')},'配置与订阅'),
                E('a',{'class':'pg-text-link',href:L.url('admin','services','passgo','gateway')},'接管设备'),
                E('a',{'class':'pg-text-link',href:L.url('admin','services','passgo','maintenance','logs')},'运行日志')])]),
            E('details',{'class':'pg-fold pg-overview-checks',toggle:connectivity.toggle},[E('summary',{},'连通性检查与出口 IP'),connectivity.element]),
            E('details',{'class':'pg-fold pg-overview-diagnostics'},[E('summary',{},'诊断信息'),
                E('p',{'class':'pg-help'},'状态异常时按需读取。资源详情与系统核验分别展示，展开页面不会自动运行诊断。'),technical,E('div',{'class':'pg-actions'},[
                pg.button('读取资源详情',resources,'pg-action pg-refresh'),pg.button('依赖与恢复诊断',showDiagnostics,'pg-action pg-refresh')]),
                E('p',{'class':'pg-help'},'点击“依赖与恢复诊断”核对保存配置和系统接管；结论仅对应本次实例与核验时间。'),extra,diagnostics])
        ])],version,true);
    },handleSaveApply:null,handleSave:null,handleReset:null
});
