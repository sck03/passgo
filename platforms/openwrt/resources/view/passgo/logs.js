'use strict';
'require view';
'require poll';
'require passgo as pg';
var explanations={
    'Recovery conflict; owned state retained':'网络恢复未完成，已保留恢复记录，请检查网络设置。',
    'Unconfirmed gateway startup failed; previous configuration restored':'启动未完成，已恢复上次确认的配置。',
    'Unconfirmed gateway configuration rolled back':'未在规定时间内确认，已恢复上次配置。',
    'Startup configuration check failed':'启动检查未通过，请检查节点、认证信息与网络设置。'
};
function entry(raw){
    var parts=raw.match(/^(.*?)\s+(?:[\w-]+\.)?(emerg|alert|crit|info|notice|warn|warning|err|error|debug)\s+(passgo(?:-(?:core|supervisor))?)(?:\[\d+\])?:\s*(.*)$/i);
    if(!parts)return null;
    var message=parts[4],time=parts[1],level=parts[2].toLowerCase(),tag=parts[3].toLowerCase();
    var event=message.match(/^PASSGO_EVENT (info|warning|error) (.*)$/);
    if(event){level=event[1];message=event[2];tag='passgo-core';}
    var parsed=new Date(time);if(time && Number.isFinite(parsed.getTime()))time=parsed.toLocaleString('zh-CN',{hour12:false});
    level=({emerg:'error',alert:'error',crit:'error',err:'error',warn:'warning',notice:'info'})[level] || level;
    message=explanations[message] || message;
    var known={DNS_CAPACITY:'DNS 请求较多，已限制新增请求。',DNS_UNAVAILABLE:'DNS 查询失败，请检查解析设置。',
        MISSING_CREDENTIAL:'节点缺少认证信息。',DENIED:'目标访问被规则拒绝。',FLOW_CLOSED:'连接已结束。',
        NETWORK_CHANGED:'网络发生变化，后续连接将重新选择路径。',DNS_CACHE_CLEARED:'DNS 解析缓存已清理，Fake-IP 映射保持不变。',
        LISTENER_RESTART_REQUIRED:'监听或缓存范围已改变，请重新启动核心。'};
    var code=message.split(/\s/,1)[0];
    var lifecycle={STARTUP_STAGE:'核心启动中',STARTUP_FAILED:'核心启动或运行失败',DAEMON_STARTED:'核心已启动',
        DAEMON_READY:'核心监听已就绪',DAEMON_STOPPED:'核心已停止',GATEWAY_STAGE:'网关启动中',
        GATEWAY_FAILED:'网关操作失败',GATEWAY_READY:'设备接管已启用',GATEWAY_CONFIRMED:'本次接管变更已确认',
        GATEWAY_ROLLBACK:'已恢复上次确认配置',GATEWAY_STOPPED:'监督器已停止',
        MISSING_DEPENDENCY:'缺少运行组件',FW4_NOT_READY:'系统防火墙未就绪',UNSUPPORTED_OPENWRT:'系统版本不受支持',
        CONFIGURATION_CHECK_FAILED:'配置检查失败',INTERFACE_NOT_FOUND:'接管接口不可用',
        GATEWAY_CONFIGURATION_INVALID:'接管方案生成失败',CORE_EXITED:'核心提前退出，请核对核心启动错误',
        CORE_READY_TIMEOUT:'核心或 TUN 未在 60 秒内就绪',CORE_UNAVAILABLE:'核心程序缺失或不可执行',MONITOR_EXITED:'网络监视器已退出'};
    if(lifecycle[code])message=lifecycle[code]+message.slice(code.length);
    if(code.startsWith('DOWNLOAD_')) {
        var fields=Object.fromEntries(Array.from(message.matchAll(/([a-z]+)=([^ ]+)/g),m=>[m[1],m[2]]));
        // The first progress event only reports the response headers.
        if(code==='DOWNLOAD_PROGRESS' && fields.received==='0')return null;
        var attempt=fields.attempt==='1'?'':'（第 '+fields.attempt+' 次尝试）';
        var size=pg.bytes(Number(fields.received));
        var downloadStages={
            STARTED:attempt?'开始重试'+attempt:'开始下载',
            PROGRESS:'正在下载'+attempt,
            RETRY:'第 '+fields.attempt+' 次尝试失败，准备重试（最多尝试 '+fields.attempts+' 次）',
            COMPLETE:'下载完成，共 '+size+(attempt || '（未重试）'),
            FAILED:'下载失败'+attempt
        };
        var resources={sites:'域名规则',ip:'IP 规则',manifest:'规则清单',metadata:'发布信息',subscription:'订阅配置'};
        var causes={REQUEST:'请求失败',REFUSED:'来源拒绝请求',TIMEOUT:'下载超时',INTERRUPTED:'正文中断',TOO_LARGE:'正文超限',INCOMPLETE:'响应不完整'};
        message=(resources[fields.resource] || '配置或规则')+'：'+(downloadStages[code.slice(9)] || '下载状态');
        if(fields.cause && fields.cause!=='NONE')message+='，'+(causes[fields.cause] || fields.cause);
        if(code!=='DOWNLOAD_COMPLETE' && fields.received!=='0')
            message+='，已下载 '+size+(fields.total==='unknown'?'（总大小未知）':' / '+pg.bytes(Number(fields.total)));
        // Older daemons could combine identical stages from separate requests.
        if(Number(fields.occurrences)>1)message+='（已合并 '+fields.occurrences+' 条同类记录）';
    }
    var missingFakeIp='Fake-IP 映射缺失，无法还原目标域名。请让终端重新解析域名。“保存 Fake-IP 缓存”可在重启后保留已有映射。';
    var forwardFailure=message.includes('route=PROXY') && !/\bcause=[a-z]/.test(message)
        ?'代理连接在收发数据时中断，请用请求编号核对 VPS 日志。':'连接在收发数据时中断。';
    if(code==='DIAL' && /\bstage=forward\b/.test(message) && /\bkind=TCP\b/.test(message)){
        var transfer={'broken-pipe':'写入 TCP 数据时连接已关闭，未完成传输。','connection-reset':'TCP 连接在传输中被重置。'};
        message=message.replace(/\bcause=(broken-pipe|connection-reset)\b/,function(_,cause){
            forwardFailure=transfer[cause];return '';
        });
    }
    var faults={OPEN_LIMIT:'可用连接资源不足。',OPEN_DENIED:'目标被出口规则拒绝。',
        OPEN_DEVICE_LIMIT:'服务端为此身份配置的业务配额已满。',
        OPEN_GLOBAL_LIMIT:(message.includes('stage=capacity')?'本机':'服务端')+'缓冲预算不足或已达到配置的业务配额。',
        OPEN_QUEUE_LIMIT:'等待连接的请求较多，队列已满。',OPEN_QUEUE_TIMEOUT:'等待连接资源超时。',
        OPEN_DIAL:message.includes('stage=target-open')?'服务端连接目标失败，可用请求编号核对服务端日志。':'连接建立失败，请核对失败阶段。',
        OPEN_DNS:message.includes('stage=restore-target')?missingFakeIp:'域名解析失败。',OPEN_FAKE_IP_MISSING:missingFakeIp,
        OPEN_TRANSPORT_CLOSED:'开流期间承载连接中断。',TRANSPORT_CLOSED:'传输连接已结束。',
        OPEN_TIMEOUT:'开流超时，请检查节点链路。',OPEN_TLS:'节点证书验证失败。',OPEN_AUTH:'节点认证失败。',
        DIAL:message.includes('stage=forward')?forwardFailure:'目标连接失败。',TIMEOUT:'连接无进展，已超时。',EXPIRED:'恢复期限已到，连接已结束。',
        ANCHOR_REATTACHED:'原连接已恢复。',LOG_CAPACITY:'日志事件较多，已合并或丢弃超额事件。',
        RULE_UPDATE_FAILED:'规则更新失败，继续使用当前规则。',RULES_UPDATED:'规则更新完成，新连接使用新规则。'};
    if(known[code] || faults[code])message=(known[code] || faults[code])+message.slice(code.length);
    if(code.startsWith('ANCHOR_RECOVERY_')) {
        var cause=code.slice('ANCHOR_RECOVERY_'.length);
        message='正在恢复原连接，原因：'+(({QUIC_TIMEOUT:'QUIC 连接超时',PEER_CLOSED:'对端关闭了承载',PEER_TRANSPORT_CLOSED:'对端关闭了 QUIC 连接',
            QUIC_PROTOCOL_ERROR:'QUIC 协议错误',LOCAL_CLOSED:'本端关闭了承载',PEER_RESET:'对端重置了承载',TRANSPORT_CLOSED:'可靠承载已结束',TIMEOUT:'承载操作超时'})[cause] || cause)+message.slice(code.length);
    }
    var stages={'admission':'服务端资源检查','restore-target':'还原目标','routing':'匹配规则','capacity':'本机资源检查',
        'direct-connect':'直连解析与建连','node-connect':'节点解析与建连','target-open':'远端目标开流','forward':'收发数据','recovery':'恢复连接或网络',
        'target-resolve':'目标解析','target-authorize':'出口授权','target-dial':'目标连接','target-connect':'目标连接','open-reply':'开流回复',
        'pool-wait':'等待连接池','reuse':'复用连接','tls-config':'准备证书','resolve':'节点解析','handshake':'安全握手',
        'http-setup':'建立 HTTP 承载','capabilities':'认证与能力确认',process:'进程初始化',environment:'加载运行环境',
        'runtime-build':'创建运行时','config-path':'检查配置路径','config-load':'读取配置','configuration-check':'校验配置',
        'gateway-policy':'检查接管策略','listener-bind':'绑定监听端口',runtime:'运行任务',dependencies:'检查运行组件',
        'interface-resolve':'识别接管接口','network-plan':'生成双栈接管方案',activation:'准备配置变更',
        preflight:'启动检查','ownership-check':'检查网络所有权','core-ready':'等待核心与 TUN 就绪',
        'capture-install':'安装自有接管规则','capture-verify':'核验接管规则','capture-active':'接管已启用',
        confirmation:'确认配置','startup-failed':'启动失败恢复','confirmation-expired':'确认超时恢复'};
    message=message.replace(/kind=(TCP|UDP)/g,'[$1]').replace(/route=(DIRECT|PROXY|REJECT|UNKNOWN)/g,(_,v)=>({DIRECT:'直连',PROXY:'代理',REJECT:'规则拒绝',UNKNOWN:'路径未选定'})[v])
        .replace(/rule=(\d+|default-direct|default|unknown|builtin-cn|builtin-lan|builtin-invalid-target)/g,(_,v)=>
            ({unknown:'规则尚未匹配',default:'默认代理规则','default-direct':'默认直连规则','builtin-cn':'内置 CN 规则','builtin-lan':'内置局域网规则','builtin-invalid-target':'内置无效目标规则'})[v] || '规则 #'+v)
        .replace(/protocol=([A-Za-z][A-Za-z0-9_-]*)/g,(_,v)=>'协议：'+(({direct:'本机 TCP/UDP',unknown:'尚未选定'})[v] || v))
        .replace(/carrier=(H2|H3|local|unknown)/g,(_,v)=>'承载：'+(({local:'本机套接字',unknown:'尚未选定'})[v] || v))
        .replace(/stage=([a-z-]+)/g,(_,v)=>'阶段：'+(stages[v] || v))
        .replace(/setup_budget_ms=(\d+)/g,'准备期限：$1 毫秒')
        .replace(/setup_trial=(true|false)/g,(_,v)=>v==='true'?'短时承载试探（尚未向目标开流）':'正常承载准备')
        .replace(/node=(\d+|unknown|local)/g,(_,v)=>v==='unknown'?'节点尚未选定':v==='local'?'本机直连':'节点 #'+v)
        .replace(/config_generation=\d+\s*/g,'').replace(/last_event=\d+\s*/g,'')
        .replace(/occurrences=(\d+)/g,(_,v)=>Number(v)>1?'发生次数：'+v:'')
        .replace(/last_flow=(\d+|none)/g,(_,v)=>v==='none'?'':'连接编号：'+v)
        .replace(/side=(client|server)/g,(_,v)=>v==='client'?'客户端':'服务端')
        .replace(/source_tag=([a-f0-9]{16}|unknown)/g,(_,v)=>v==='unknown'?'':'来源标识：'+v)
        .replace(/cause=([A-Z_]+)\b/g,(raw,v)=>code===v || code==='OPEN_'+v || (code==='OPEN_FAKE_IP_MISSING' && v==='DNS')?'':raw)
        .replace(/cause=([A-Za-z_-]+)/g,(_,v)=>'原因：'+(({'connection-refused':'目标拒绝连接','connection-reset':'连接被重置','network-unreachable':'网络不可达',
            'host-unreachable':'目标不可达',timeout:'超时','permission-denied':'权限不足','broken-pipe':'连接已关闭',truncated:'响应不完整'})[v] || v))
        .replace(/trace=([a-f0-9]{32})/g,'请求编号：$1').replace(/target_port=(\d+)/g,'目标端口：$1')
        .replace(/elapsed_ms=(\d+)/g,'耗时：$1 ms').replace(/exit_status=(\d+)/g,'退出码：$1')
        .replace(/os_error=([\w-]+)/g,(_,v)=>v==='unknown'?'':'系统错误码：'+v).trim();
    return {time:time,order:Number.isFinite(parsed.getTime())?parsed.getTime():0,level:level,source:tag==='passgo-supervisor' || explanations[parts[4]]?'管理':tag==='passgo-core'?'核心':'程序',message:message};
}
return view.extend({
    load:function(){return pg.call('logs').catch(function(){return {ok:false};});},
    render:function(data){
        var output=E('div',{'class':'pg-log-view','aria-label':'PassGo 运行日志',role:'log','aria-live':'off'});
        var status=E('p',{'class':'pg-log-status',role:'status'}),pending=false,paused=false,lastText='',management='',startupReport='';
        var level=pg.select([['','全部级别'],['info','信息'],['warning','警告'],['error','错误'],['debug','调试']],'');
        level.setAttribute('aria-label','日志级别');
        function details(value){
            if(value.ok===false)throw new Error('日志存储读取失败');
            management=value.management_text || '';startupReport=value.startup_report || '';
            status.textContent='更新时间：'+new Date().toLocaleTimeString()+
                (value.core_log_available===false?'；核心日志暂不可读取，显示独立管理日志':'；核心日志最多保留 '+(value.retention_hours || 24)+' 小时；占用 '+pg.bytes(value.used_bytes)+' / '+pg.bytes(value.capacity_bytes))+
                '；管理日志最多 80 条，重启设备后清空'+
                '；最近清理：'+(value.last_cleanup?new Date(value.last_cleanup*1000).toLocaleString('zh-CN',{hour12:false}):'尚无记录')+
                (value.dropped?'；丢弃 '+value.dropped+' 条':'')+(value.write_failed?'；存储失败 '+value.write_failed+' 次':'');
        }
        function draw(text){
            lastText=text || '';
            var lines=[lastText,management].flatMap(text=>text.split(/\r?\n/).filter(Boolean).slice(-120).map(entry).filter(Boolean))
                .sort((a,b)=>a.order-b.order).slice(-120).reverse();
            try{var report=JSON.parse(startupReport);if(report.ready===false || report.ok===false)
                lines.unshift({time:'最近启动检查',level:'error',source:'管理',message:report.message || report.code || '启动检查失败'});
            }catch(_){}
            lines=lines.filter(item=>!level.value || item.level===level.value);
            output.replaceChildren(lines.length?E('table',{'class':'pg-log-table'},[
                E('thead',{},E('tr',{},['时间','级别','来源','内容'].map(label=>E('th',{},label)))),
                E('tbody',{},lines.map(item=>E('tr',{},[E('td',{'class':'pg-log-time'},item.time || '—'),
                    E('td',{},E('span',{'class':'pg-log-level','data-level':item.level},({info:'信息',warning:'警告',error:'错误',debug:'调试'})[item.level] || '信息')),
                    E('td',{'class':'pg-log-source'},[item.source]),E('td',{},[item.message])])))
            ]):E('p',{'class':'pg-empty'},lastText?'暂无此级别的日志。':'暂无运行日志。'));
        }
        level.onchange=()=>draw(lastText);
        async function refresh(force){
            if(pending || document.hidden || paused && force!==true)return;
            pending=true;
            try{var value=await pg.call('logs');details(value);draw(value.text);}
            catch(error){status.textContent='日志读取失败：'+error.message;}
            finally{pending=false;}
        }
        try{details(data);draw(data.text);}catch(error){status.textContent=error.message;output.textContent='日志状态未知，请重试读取。';}poll.add(()=>refresh(false),5);
        var pause=pg.button('暂停刷新',function(){paused=!paused;pause.textContent=paused?'继续刷新':'暂停刷新';},'pg-action');
        return pg.page('运行日志',null,[pg.section('运行日志','核心未就绪时仍可查看启动阶段、退出码及配置检查原因。',[
            E('div',{'class':'pg-actions'},[level,pg.button('刷新日志',()=>refresh(true),'pg-action pg-refresh'),pause,
                pg.button('回到最新日志',()=>{output.scrollTop=0;},'pg-action pg-up')]),status,output
        ])]);
    },handleSave:null,handleSaveApply:null,handleReset:null
});
