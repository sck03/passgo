'use strict';
'require view';
'require passgo as pg';
'require passgo_editor as editor';
return view.extend({
    load:function(){return Promise.all([pg.status(),editor.load().catch(function(){return null;})]).then(function(v){v[0].settings=v[1];return v[0];});},
    render:function(data){
        var current=null,epoch=0,pending=false;
        var coreInfo=E('div'),rulesInfo=E('div'),diagnosticInfo=E('div'),settings=E('div');
        var feedback=E('p',{'class':'pg-status-note',role:'status'}),diagnosticFeedback=E('p',{'class':'pg-status-note',role:'status'});
        var update=pg.button('更新 PGR 数据集',async function(){
            var observed=current;
            if(!observed?.running || pending)return;
            if(!window.confirm('按照当前配置的数据源与校验设置更新 PGR 数据集？失败保留旧数据集；成功只影响新业务。下载使用当前核心路由和共享预算。'))return;
            pending=true;++epoch;sync();
            try {
                var next=await pg.mutate('update_rules',[],[],observed);
                draw({core:next,gateway:lastGateway});
                feedback.textContent=next.rule_update_running?'更新请求已接纳，正在核对结果。':next.rule_update_status || '已接收更新回执。';
            } finally {pending=false;sync();}
        },'pg-action pg-refresh pg-primary',()=>!!current?.running && !current.rule_update_running && !pending);
        var lastGateway={};
        async function diagnose(){
            var observed=current;
            if(!observed?.instance || pending)return;
            pending=true;sync();
            var ticket=++epoch;
            try {
                var next=await pg.call('core_diagnostics',[observed.instance,String(observed.generation)],['instance','generation']);
                if(ticket!==epoch)return;
                if(!pg.sameScope(observed,next)){
                    draw({core:null});
                    throw new Error('核心上下文已变化，请先刷新状态。');
                }
                if(next.sequence<observed.sequence)throw new Error('诊断采样已过期。');
                draw({core:next,gateway:lastGateway});
                diagnosticFeedback.textContent='已读取最新诊断采样。';
            } catch(error) {
                diagnosticFeedback.textContent='诊断读取失败，旧采样仅供参考。';
                throw error;
            } finally {pending=false;sync();}
        }
        var available=()=>!!current?.instance && !pending;
        var diagnostics=pg.button('读取预算与背压',diagnose,'pg-action pg-refresh',available);
        var recheck=pg.button('刷新诊断状态',diagnose,'pg-action pg-refresh',available);
        var release=pg.button('释放空闲内存',async function(){
            var observed=current;if(!observed || pending)return;
            pending=true;++epoch;sync();
            try {var next=await pg.mutate('release_memory',[],[],observed);draw({core:next,gateway:lastGateway});diagnosticFeedback.textContent='可重建缓存已释放；正在使用的连接和稳定 Fake-IP 映射保留。';}
            finally {pending=false;sync();}
        },'pg-action pg-reset',available);
        function sync(){[update,diagnostics,recheck,release].forEach(b=>b.pgSync());}
        var diagnosticPanel=E('details',{'class':'pg-diagnostics'},[
            E('summary',{},'资源与背压诊断'),
            E('p',{'class':'pg-status-note'},'排障时按需读取。累计计数不代表 WAN 流量或对端交付，等待时间可能重叠。'),
            diagnosticInfo,E('div',{'class':'pg-actions'},[diagnostics,release,
                recheck]),diagnosticFeedback
        ]);
        diagnosticPanel.ontoggle=function(){if(diagnosticPanel.open)drawDiagnostics();};
        function draw(value){
            var next=value.core || null,following=current?.rule_update_running;
            if(pg.sameScope(current,next)){
                if(next.sequence<current.sequence)return;
                if(!next.backpressure && current.backpressure)next={...next,backpressure:current.backpressure};
            }else diagnosticFeedback.textContent='';
            current=next;lastGateway=value.gateway || lastGateway;
            if(following && !current?.rule_update_running)feedback.textContent=current?.rule_update_status || '更新终态未确认，请刷新状态。';
            coreInfo.replaceChildren(pg.table([
                ['已安装核心 / 插件版本',lastGateway.version || '未取得'],
                ['当前核心状态',current?.running===true?'运行中':current?.running===false?'已停止':'未取得核心确认'],
                ['升级范围','Rust 核心与 LuCI 使用同一个 PassGo 软件包'],
                ['配置保护','升级保留私有配置、凭据、规则和 FakeIP 数据；仍需核对启动与网络接管']
            ]));
            if(diagnosticPanel.open)drawDiagnostics();
            rulesInfo.replaceChildren(pg.table([
                ['标准数据集','sites.pgr（域名） / ip.pgr（地址）'],
                ['已加载规则类别',current?.rule_set_count ?? '未取得'],
                ['CN 类别',current?.cn_rules_ready===true?'可用':current?.cn_rules_ready===false?'未加载':'未知'],
                ['更新状态',current?.rule_update_running?'下载 / 校验 / 激活中':current?.rule_update_status || '尚无确认结果']
            ]));
            sync();
        }
        pg.follow(rulesInfo,()=>current?.rule_update_running && !pending,async function(){
            try {await refresh();} catch(_) {feedback.textContent='暂未读到更新结果，稍后继续核对。';}
        });
        function drawDiagnostics(){
            diagnosticInfo.replaceChildren(pg.table([
                ['配置版本',Number.isSafeInteger(current?.generation)?current.generation:'未知'],
                ['缓冲缓存',pg.bytes(current?.resources?.memory?.cached_bytes)+' / '+pg.bytes(current?.resources?.memory?.cache_limit_bytes)+'（独立于 RSS）'],
                ['缓冲使用中',pg.bytes(current?.resources?.memory?.in_use_bytes)],
                ['编码数据 / 控制',pg.bytes(current?.budget?.encoded_data_bytes)+' / '+pg.bytes(current?.budget?.control_bytes)],
                ['可靠补洞 / 校验',pg.bytes(current?.budget?.repair_bytes)+' / '+pg.bytes(current?.budget?.redundancy_bytes)],
                ['恢复控制',pg.bytes(current?.budget?.recovery_control_bytes)],
                ['发送前过期 UDP / 可选发送未确认',(current?.budget?.udp_expired_before_send ?? '未知')+' / '+(current?.budget?.optional_send_unconfirmed ?? '未知')],
                ['等待预算任务',current?.budget?.pending_jobs ?? '未知'],
                ['背压采样时间',current?.backpressure?.sampled_at ?? '尚未读取'],
                ['进程驻留内存（背压采样时）',pg.bytes(current?.backpressure?.resident_bytes)],
                ['上次读取的预算 / 承载等待 μs',(current?.backpressure?.budget_wait_micros ?? '尚未读取')+' / '+(current?.backpressure?.transport_send_wait_micros ?? '尚未读取')],
                ['上次读取的窗口 / 本地待写 μs',(current?.backpressure?.tcp_window_blocked_micros ?? '尚未读取')+' / '+(current?.backpressure?.tcp_write_pending_micros ?? '尚未读取')],
                ['实际写入 / 待写高水位',pg.bytes(current?.backpressure?.tcp_socket_written_bytes)+' / '+pg.bytes(current?.backpressure?.tcp_pending_peak_bytes)],
                ['观测范围','提交不代表 WAN 或对端交付；累计等待可能重叠，不能相加']
            ]));
        }
        async function refresh(){
            if(pending)return;
            var ticket=++epoch,value=await pg.status();
            if(ticket===epoch)draw(value);
        }
        settings.appendChild(data.settings?.profile?editor.render(data.settings,s=>s==='updates',{datasets:true}):
            E('p',{'class':'pg-status-note'},'数据集设置无法读取，请先检查配置文件。'));
        draw(data);
        var pruneStatus=E('p',{'class':'pg-status-note',role:'status'});
        var prune=pg.button('清理过期日志',async function(){
            if(!window.confirm('立即按当前保留策略清理过期和超出存储容量的核心日志？操作不可撤销。'))return;
            pruneStatus.textContent='正在清理…';
            try{
                await pg.call('prune_logs');
                pruneStatus.textContent='已完成本次清理。';
            }catch(error){pruneStatus.textContent='未确认清理结果，请只读核对。';throw error;}
        },'pg-action pg-reset');
        return pg.page('监控维护',null,[
            pg.section('插件更新','核心与界面使用同一个 PassGo 软件包。',[
                coreInfo,E('div',{'class':'pg-actions'},[
                    E('a',{'class':'pg-action pg-open',href:L.url('admin','system','package-manager')},'系统软件包管理'),
                    E('a',{'class':'pg-action pg-download',href:'https://github.com/sck03/passgo/releases',target:'_blank',rel:'noopener noreferrer'},'官方版本与软件包')
                ]),E('p',{'class':'pg-status-note'},'本页尚不提供自动核心安装。请使用匹配设备架构、附带校验清单的完整包升级；文件版本、运行实例与接管确认分别核对。')]),
            pg.section('规则数据集',null,[rulesInfo,E('div',{'class':'pg-actions'},[
                update,pg.button('刷新状态',refresh,'cbi-button cbi-button-neutral')]),feedback,settings]),
            pg.section('日志维护',null,[
                pg.setting('查看日志',E('a',{'class':'pg-action pg-open',href:L.url('admin','services','passgo','maintenance','logs')},'打开运行日志'),'按级别、来源筛选，原始详情仅在本机显示。'),
                pg.setting('手动清理',[prune,pruneStatus],'按保留策略处理核心日志，核心停止时仍可使用。'),
                pg.setting('自动策略',E('span',{},'跟随核心运行'),'受管核心运行期间每分钟检查一次，停止或停用后撤销本产品的维护任务。')
            ]),
            pg.section('使用帮助',null,[
                pg.table([
                    ['节点链路不可用','核对实际网络、到节点地址族、证书和独立引导 DNS；新业务可在 OPEN 前选择合格的 H2/H3 路径。'],
                    ['目标被拒绝','DENIED 是终态；核对路由和服务端授权，不换协议、节点或直连绕过。'],
                    ['DNS 失败','核对直连 / 代理解析器及 DNS 接管范围；代理解析失败不补发本地查询。'],
                    ['原生 UDP 不可用','H2 可靠载包不等于原生 UDP；需要原生或 Folio 修复时按实际协商能力判断。'],
                    ['配置或状态冲突','先只读刷新；文件已保存、核心已应用与系统接管已确认是三个状态，结果未知不自动重放。']
                ]),E('div',{'class':'pg-actions'},[
                    E('a',{'class':'pg-action pg-open',href:L.url('admin','services','passgo','maintenance','connections')},'连接与原因码'),
                    E('a',{'class':'pg-action pg-open',href:L.url('admin','services','passgo','proxies')},'代理路径与按需测量')
                ]),diagnosticPanel])
        ]);
    },handleSaveApply:null,handleSave:null,handleReset:null
});
