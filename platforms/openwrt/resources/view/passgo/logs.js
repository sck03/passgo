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
var components=new Set(['ip','nft','flock','ubus','uci','jsonfilter','sha256sum','fw4','passgo']);
var results={opened:'随后已建立连接，结束状态未知',completed:'连接已正常结束',cancelled:'连接已取消',
    'open-failed':'建立连接失败','forward-failed':'转发失败',unknown:'结果未知'};
function trace(value){return /^[a-f0-9]{32}$/.test(value) && !/^0+$/.test(value)?'trace:'+value:null;}
function own(map,key){return Object.prototype.hasOwnProperty.call(map,key);}
function exitCode(value){return /^\d{1,3}$/.test(value || '') && Number(value)<=255;}
function exportText(items){
    return 'PassGo 运行日志摘要\n仅包含当前筛选的最近日志与受控错误字段；不包含原始日志内容。\n\n'+items.map(item=>
        (item.order?new Date(item.order).toISOString():'时间未知')+' ['+item.level+'] ['+item.source+'] '+item.safeMessage+
        (item.safeFields.length?'\n'+item.safeFields.join(' '):'')).join('\n\n')+'\n';
}
function downloadSummary(items){
    var blob=new Blob([exportText(items)],{type:'text/plain;charset=utf-8'}),url=URL.createObjectURL(blob),link=document.createElement('a');
    try{
        link.href=url;link.download='passgo-log-summary-'+new Date().toISOString().replace(/[:.]/g,'-')+'.txt';
        document.body.appendChild(link);link.click();
    }finally{link.remove();URL.revokeObjectURL(url);}
}
function entry(raw){
    var parts=raw.match(/^(.*?)\s+(?:[\w-]+\.)?(emerg|alert|crit|info|notice|warn|warning|err|error|debug)\s+(passgo(?:-(?:core|supervisor))?)(?:\[\d+\])?:\s*(.*)$/i);
    if(!parts)return null;
    var message=parts[4],time=parts[1],level=parts[2].toLowerCase(),tag=parts[3].toLowerCase();
    var event=message.match(/^PASSGO_EVENT (info|warning|error) (.*)$/);
    if(event){level=event[1];message=event[2];tag='passgo-core';}
    var original=message,fields=Object.fromEntries(Array.from(message.matchAll(/(?:^|\s)([a-z_]+)=([^\s]+)/g),m=>[m[1],m[2]]));
    var parsed=new Date(time);if(time && Number.isFinite(parsed.getTime()))time=parsed.toLocaleString('zh-CN',{hour12:false});
    level=({emerg:'error',alert:'error',crit:'error',err:'error',warn:'warning',notice:'info'})[level] || level;
    message=own(explanations,message)?explanations[message]:message;
    var known={DNS_CAPACITY:'DNS 请求较多，已限制新增请求。',DNS_UNAVAILABLE:'DNS 查询失败，请检查解析设置。',
        MISSING_CREDENTIAL:'节点缺少认证信息。',DENIED:'目标访问被规则拒绝。',FLOW_CLOSED:'连接已结束。',
        NETWORK_CHANGED:'网络发生变化，后续连接将重新选择路径。',DNS_CACHE_CLEARED:'DNS 解析缓存已清理，Fake-IP 映射保持不变。',
        LISTENER_RESTART_REQUIRED:'监听或缓存范围已改变，请重新启动核心。',NETWORK_MONITOR_READY:'网络变化监视已就绪。',
        CONFIGURATION_APPLIED:'配置已应用。',LIFECYCLE_CHANGED:'核心运行状态已更新。',PLATFORM_CONFIRMED:'系统网络接管已确认。',
        MEMORY_CACHE_RELEASED:'可回收缓存已释放。',MEMORY_PRESSURE_NORMAL:'内存压力已恢复正常。',MEMORY_PRESSURE_APPLIED:'内存紧张，核心已收紧资源使用。',
        SUBSCRIPTION_APPLIED:'订阅已更新并应用。',DNS_CANCELLED:'DNS 查询已取消。',
        UDP_QUEUE_DROP:'数据报处理不及，已丢弃超出队列容量的数据包。',UDP_APP_DROP:'数据报处理不及，已丢弃超出队列容量的数据包。',
        UDP_TOO_LARGE:'数据报超过当前路径支持的大小，已丢弃。',UDP_PAYLOAD_EXCEEDED:'数据报超过当前路径支持的大小，已丢弃。',
        UDP_SEND_FAILED:'数据报发送失败，请检查网络和目标服务。',UDP_PATH:'数据报通道状态已更新。',
        OPENED:'连接已建立。',COMPLETED:'连接已完成。',CANCELLED:'连接已取消。',CANCEL_REQUESTED:'已请求取消连接。',OPEN_CANCELLED:'连接已取消。'};
    var code=message.split(/\s/,1)[0];
    if(!/^[A-Z][A-Z0-9_]{0,63}$/.test(code))code='';
    var lifecycle={STARTUP_STAGE:'核心启动中',STARTUP_FAILED:'核心启动或运行失败',DAEMON_STARTED:'核心已启动',
        DAEMON_READY:'核心监听已就绪',DAEMON_STOPPED:'核心已停止',GATEWAY_STAGE:'网关启动中',
        GATEWAY_FAILED:'网关操作失败',GATEWAY_READY:'设备接管已启用',GATEWAY_CONFIRMED:'本次接管变更已确认',
        GATEWAY_ROLLBACK:'已恢复上次确认配置',GATEWAY_STOPPED:'核心已停止，自有网络状态已清理',
        GATEWAY_BLOCKED:'核心已停止，所选设备按故障策略保持阻断',GATEWAY_RECOVERY_FAILED:'网络或配置恢复未完成，已保留恢复记录，请查看失败阶段',
        MISSING_DEPENDENCY:'缺少运行组件',FW4_NOT_READY:'系统防火墙未就绪',UNSUPPORTED_OPENWRT:'系统版本不受支持',
        CONFIGURATION_CHECK_FAILED:'配置检查失败',INTERFACE_NOT_FOUND:'接管接口不可用',
        INTERFACE_CHANGED:'接管入口发生变化，正在核对网络并按故障策略恢复',
        GATEWAY_CONFIGURATION_INVALID:'接管方案生成失败',CORE_EXITED:'核心提前退出，请核对核心启动错误',
        CORE_READY_TIMEOUT:'核心或 TUN 未在 60 秒内就绪',CORE_UNAVAILABLE:'核心程序缺失或不可执行',MONITOR_EXITED:'网络监视器已退出',
        GATEWAY_CLIENTS_REQUIRED:'尚未选择接管设备，请在网关设置中添加设备',TUN_IPV6_REQUIRED:'TUN 缺少 IPv6 配置，请核对入站与 TUN 设置',
        GATEWAY_DNS_REQUIRED:'DNS 接管设置不完整，请核对 DNS 与 TUN 设置',FAKE_IP_STORE_INVALID:'Fake-IP 持久化文件不可用，请核对 DNS 设置并保留原文件'};
    if(lifecycle[code])message=lifecycle[code]+message.slice(code.length);
    if(code.startsWith('DOWNLOAD_')) {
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
    var forwardFailure=fields.route==='PROXY' && (!fields.cause || fields.cause==='DIAL')
        ?'代理连接在收发数据时中断，请用请求编号核对 VPS 日志。':'连接在收发数据时中断。';
    if(['DIAL','TRANSPORT_IO','FORWARD_IO'].includes(code) && fields.kind==='TCP'){
        var transfer={'broken-pipe':'写入 TCP 数据时连接已关闭，未完成传输。','connection-reset':'TCP 连接在传输中被重置。'};
        if(own(transfer,fields.cause)){
            forwardFailure=transfer[fields.cause];
            message=message.replace(/\s+cause=(?:broken-pipe|connection-reset)(?=\s|$)/,'');
        }
    }
    if(fields.kind==='UDP')forwardFailure='UDP 数据转发失败。';
    var openFailure={'target-open':'服务端连接目标失败，可用请求编号核对服务端日志。','node-connect':'连接代理节点失败，请检查节点和网络状态。',
        'download-bind':'下行通道绑定失败，请查看技术详情。'};
    var faults={OPEN_LIMIT:'可用连接资源不足。',OPEN_DENIED:'目标被出口规则拒绝。',
        OPEN_DEVICE_LIMIT:'服务端为此身份配置的业务配额已满。',
        OPEN_GLOBAL_LIMIT:(fields.stage==='capacity'?'本机':'服务端')+'缓冲预算不足或已达到配置的业务配额。',
        OPEN_QUEUE_LIMIT:'等待连接的请求较多，队列已满。',OPEN_QUEUE_TIMEOUT:'等待连接资源超时。',
        OPEN_DIAL:own(openFailure,fields.stage)?openFailure[fields.stage]:'连接建立失败，请核对失败阶段。',
        OPEN_DNS:fields.stage==='restore-target'?missingFakeIp:'域名解析失败。',OPEN_FAKE_IP_MISSING:missingFakeIp,
        OPEN_TRANSPORT_CLOSED:'开流期间承载连接中断。',TRANSPORT_CLOSED:'传输连接已结束。',
        OPEN_TIMEOUT:'开流超时，请检查节点链路。',OPEN_TLS:'节点证书验证失败。',OPEN_AUTH:'节点认证失败。',
        SETUP_TIMEOUT:'准备节点连接超时。',SETUP_UNAVAILABLE:'节点连接不可用。',
        FLOW_AFTER_SETUP:'节点连接准备曾失败。',FORWARD_IO:forwardFailure,TRANSPORT_IO:forwardFailure,TRANSPORT_FAILED:'转发承载不可用。',
        DIAL:forwardFailure,TIMEOUT:'连接无进展，已超时。',EXPIRED:pg.expiry('EXPIRED',fields),OPEN_EXPIRED:pg.expiry('OPEN_EXPIRED',fields),
        ANCHOR_REATTACHED:'原连接已恢复。',LOG_CAPACITY:'日志事件较多，已合并或丢弃超额事件。',
        RULE_UPDATE_FAILED:'规则更新失败，继续使用当前规则。',RULES_UPDATED:'规则更新完成，新连接使用新规则。'};
    var aliases={AUTH:'OPEN_AUTH',TLS:'OPEN_TLS',DNS:'OPEN_DNS',CAPABILITY:'OPEN_CAPABILITY',
        LIMIT:'OPEN_LIMIT',DEVICE_LIMIT:'OPEN_DEVICE_LIMIT',GLOBAL_LIMIT:'OPEN_GLOBAL_LIMIT',QUEUE_LIMIT:'OPEN_QUEUE_LIMIT',QUEUE_TIMEOUT:'OPEN_QUEUE_TIMEOUT'};
    faults.OPEN_CAPABILITY='当前节点不支持所需的连接方式，请检查节点配置。';
    if(own(aliases,code))faults[code]=faults[aliases[code]];
    if(known[code] || faults[code])message=(known[code] || faults[code])+message.slice(code.length);
    if(code.startsWith('ANCHOR_RECOVERY_')) {
        var cause=code.slice('ANCHOR_RECOVERY_'.length);
        message='正在恢复原连接，原因：'+(({QUIC_TIMEOUT:'QUIC 连接超时',PEER_CLOSED:'对端关闭了承载',PEER_TRANSPORT_CLOSED:'对端关闭了 QUIC 连接',
            QUIC_PROTOCOL_ERROR:'QUIC 协议错误',LOCAL_CLOSED:'本端关闭了承载',PEER_RESET:'对端重置了承载',TRANSPORT_CLOSED:'可靠承载已结束',TIMEOUT:'承载操作超时'})[cause] || cause)+message.slice(code.length);
    }
    var stages={'probe':'探测','url-test':'按需测量','open':'建立连接','cancel':'取消','cancelled':'取消','admission':'服务端资源检查','restore-target':'还原目标','routing':'匹配规则','capacity':'本机资源检查',
        'direct-connect':'直连解析与建连','node-connect':'节点解析与建连','target-open':'远端目标开流','forward':'收发数据','recovery':'恢复连接或网络',
        'target-resolve':'目标解析','target-authorize':'出口授权','target-dial':'目标连接','target-connect':'目标连接','open-reply':'开流回复',
        'pool-wait':'等待连接池','reuse':'复用连接','tls-config':'准备证书','resolve':'节点解析','handshake':'安全握手',
        'http-setup':'建立 HTTP 承载','capabilities':'首次协商节点能力','capabilities-refresh':'刷新节点能力','download-bind':'下行通道绑定',
        process:'进程初始化',environment:'加载运行环境',
        'runtime-build':'创建运行时','config-path':'检查配置路径','config-load':'读取配置','configuration-check':'校验配置',
        'gateway-policy':'检查接管策略','listener-bind':'绑定监听端口',runtime:'运行任务',dependencies:'检查运行组件',
        'server-bind':'绑定监听端口','proxy-listener':'运行本机代理入口','dns-listener':'运行 DNS 服务','control-listener':'运行本机控制服务',
        'tun-start':'启动虚拟网卡','tasks-started':'运行核心服务',
        'interface-resolve':'识别接管接口','interface-wait':'等待所选入口就绪','network-plan':'生成双栈接管方案',activation:'准备配置变更',
        preflight:'启动检查','ownership-check':'检查网络所有权','core-ready':'等待核心与 TUN 就绪',
        'capture-install':'安装自有接管规则','capture-verify':'核验接管规则','capture-active':'接管已启用',
        confirmation:'确认配置','startup-failed':'启动失败恢复','confirmation-expired':'确认超时恢复',
        'recovery-ownership':'核对网络所有权','capture-block':'保留故障阻断规则','network-cleanup':'清理自有网络规则',
        'core-stop':'等待核心停止','recovery-state':'保存恢复状态','configuration-restore':'恢复已确认配置','recovery-complete':'恢复处理完成'};
    message=message.replace(/kind=(TCP|UDP)/g,'[$1]').replace(/route=(DIRECT|PROXY|REJECT|UNKNOWN)/g,(_,v)=>({DIRECT:'直连',PROXY:'代理',REJECT:'规则拒绝',UNKNOWN:'路径未选定'})[v])
        .replace(/rule=(\d+|default-direct|default|unknown|builtin-cn|builtin-lan|builtin-invalid-target)/g,(_,v)=>
            ({unknown:'规则尚未匹配',default:'默认代理规则','default-direct':'默认直连规则','builtin-cn':'内置 CN 规则','builtin-lan':'内置局域网规则','builtin-invalid-target':'内置无效目标规则'})[v] || '规则 #'+v)
        .replace(/protocol=([A-Za-z][A-Za-z0-9_-]*)/g,(_,v)=>'协议：'+(({direct:'本机 TCP/UDP',unknown:'尚未选定'})[v] || v))
        .replace(/carrier=(H2|H3|local|unknown)/g,(_,v)=>'承载：'+(({local:'本机套接字',unknown:'尚未选定'})[v] || v))
        .replace(/\b(stage|setup_origin)=([a-z-]+)/g,(_,key,v)=>(key==='stage'?'阶段：':'发起操作：')+(own(stages,v)?stages[v]:'未知阶段'))
        .replace(/setup_budget_ms=(\d+)/g,'准备期限：$1 毫秒')
        .replace(/setup_trial=(true|false)/g,(_,v)=>v==='true'?'承载试选':'正式准备')
        .replace(/setup_source=(budget|transport)/g,(_,v)=>v==='budget'?'准备期限已到':'承载返回的错误')
        .replace(/setup_elapsed_ms=(\d+)/g,'本次准备耗时：$1 ms')
        .replace(/setup_failures=(\d+)/g,'准备失败次数：$1')
        .replace(/outcome=([a-z-]+)/g,(_,v)=>v==='unknown'?'':own(results,v)?results[v]:'结果未知')
        .replace(/node=(\d+|unknown|local)/g,(_,v)=>v==='unknown'?'节点尚未选定':v==='local'?'本机直连':'节点 #'+v)
        .replace(/config_generation=\d+\s*/g,'').replace(/last_event=\d+\s*/g,'')
        .replace(/occurrences=(\d+)/g,(_,v)=>Number(v)>1?'发生次数：'+v:'')
        .replace(/last_flow=(\d+|none)/g,(_,v)=>v==='none'?'':'连接编号：'+v)
        .replace(/side=(client|server)/g,(_,v)=>v==='client'?'客户端':'服务端')
        .replace(/source_tag=([a-f0-9]{16}|unknown)/g,(_,v)=>v==='unknown'?'':'来源标识：'+v)
        .replace(/cause=([A-Z_]+)\b/g,(raw,v)=>code===v || code==='OPEN_'+v || (code==='OPEN_FAKE_IP_MISSING' && v==='DNS')?'':raw)
        .replace(/cause=([A-Za-z_-]+)/g,(_,v)=>'原因：'+(({'connection-refused':'目标拒绝连接','connection-reset':'连接被重置','network-unreachable':'网络不可达',
            'host-unreachable':'目标不可达',timeout:'超时','permission-denied':'权限不足','broken-pipe':'连接已关闭','connection-aborted':'连接已中止',io:'读写失败',truncated:'响应不完整'})[v] || v))
        .replace(/\b(trace|setup_trace)=([a-f0-9]{32})/g,(_,key,v)=>(key==='trace'?'请求编号：':'准备请求编号：')+v).replace(/target_port=(\d+)/g,'目标端口：$1')
        .replace(/\belapsed_ms=(\d+)/g,'请求总耗时：$1 ms').replace(/exit_status=(\d+)/g,'退出码：$1')
        .replace(/os_error=([\w-]+)/g,(_,v)=>v==='unknown'?'':'系统错误码：'+v).trim();
    var reasons={io:'系统读写操作失败，请检查权限与监听设置',config:'配置校验失败，请检查配置',config_field:'配置项无效，请检查对应设置',
        rules_invalid:'规则文件无效，请检查或重新更新规则',tls_certificate_or_key_invalid:'证书或私钥无效，请检查证书设置',
        cancelled:'操作已取消',core_failure:'核心任务失败，请查看技术详情',operation_failed:'操作失败，请查看技术详情'};
    var ioErrors={AddrInUse:'监听地址或端口已被占用，请修改监听设置或停止占用程序',PermissionDenied:'权限不足，请检查运行权限',
        AddrNotAvailable:'监听地址不可用，请检查地址与网络接口',NotFound:'所需文件或设备不存在，请检查安装与配置',
        TimedOut:'系统操作超时，请检查网络与设备状态',OutOfMemory:'可用内存不足，请释放资源或降低并发',
        ConnectionRefused:'连接被拒绝，请检查目标服务',ConnectionReset:'连接被重置，请检查网络',
        NetworkUnreachable:'网络不可达，请检查接口与路由',HostUnreachable:'目标不可达，请检查网络',
        InvalidInput:'设置值无效，请检查配置',InvalidData:'读取到无效数据，请检查配置文件',
        BrokenPipe:'连接已关闭，操作未完成',UnexpectedEof:'数据意外中断，操作未完成'};
    var fieldNames={listen:'监听',dns:'DNS',tun:'TUN',nodes:'节点',resources:'资源预算',control:'本地控制',protocols:'协议',
        rules:'规则',devices:'设备',certificate:'证书',private_key:'私钥',subscription:'订阅',configuration:'配置'};
    if(lifecycle[code]){
        message=code==='STARTUP_FAILED'?(fields.reason==='io'?(own(ioErrors,fields.kind)?ioErrors[fields.kind]:reasons.io):(own(reasons,fields.reason)?reasons[fields.reason]:lifecycle[code])):lifecycle[code];
        if(code==='STARTUP_FAILED' && fields.reason==='config_field')message+='（'+(own(fieldNames,fields.field)?fieldNames[fields.field]:'配置')+'）';
        if(fields.stage || fields.task)message+='；阶段：'+(own(stages,fields.task)?stages[fields.task]:own(stages,fields.stage)?stages[fields.stage]:'未知阶段');
        if(components.has(fields.component))message+='；组件：'+fields.component;
        if(exitCode(fields.core_exit_status))message+='；核心退出码：'+fields.core_exit_status;
        if(exitCode(fields.supervisor_exit_status) && fields.supervisor_exit_status!=='0')message+='；监督器退出码：'+fields.supervisor_exit_status;
    }
    var safeMessage=lifecycle[code]?message:(known[code] || faults[code] || (own(explanations,original)?explanations[original]:'未识别的程序事件，原始内容仅在本机显示'));
    if(code.startsWith('DOWNLOAD_'))safeMessage='配置或规则下载事件';
    if(code.startsWith('ANCHOR_RECOVERY_'))safeMessage='正在恢复原连接';
    var safeFields=[];
    if(lifecycle[code] || known[code] || faults[code])safeFields.push('event='+code);
    if(own(stages,fields.stage))safeFields.push('stage='+fields.stage);
    if(own(stages,fields.task))safeFields.push('task='+fields.task);
    if(own(reasons,fields.reason))safeFields.push('reason='+fields.reason);
    if(own(ioErrors,fields.kind) || ['TCP','UDP'].includes(fields.kind))safeFields.push('kind='+fields.kind);
    if(components.has(fields.component))safeFields.push('component='+fields.component);
    for(var key of ['supervisor_exit_status','core_exit_status'])if(exitCode(fields[key]))safeFields.push(key+'='+fields[key]);
    if(/^-?\d{1,10}$/.test(fields.os_code || ''))safeFields.push('os_code='+fields.os_code);
    var request=null,setupRequest=null;
    if(!fields.occurrences || fields.occurrences==='1'){
        request=trace(fields.trace);
        if(request)setupRequest=trace(fields.setup_trace);
        else if(!fields.trace && /^[1-9]\d{0,19}$/.test(fields.flow_id))request='flow:'+fields.flow_id;
    }
    var outcome=own(results,fields.outcome)?fields.outcome:'unknown';
    if(outcome!=='unknown')safeMessage+=' '+results[outcome];
    return {key:raw,code:code,request:request,setupRequest:setupRequest,outcome:outcome,time:time,order:Number.isFinite(parsed.getTime())?parsed.getTime():0,level:level,
        source:tag==='passgo-supervisor' || own(explanations,parts[4])?'管理':tag==='passgo-core'?'核心':'程序',message:message,
        technical:(code || Object.keys(fields).length)?original.slice(0,4096):'',safeMessage:safeMessage,safeFields:safeFields};
}
// Records are newest first. Never infer a request from timing, node or target.
function byRequest(records){
    var outcomes=new Map(),prepared=new Map(),result=[];
    var terminal=new Set(['EXPIRED','TIMEOUT','CANCELLED','DIAL','COMPLETED','TRANSPORT_CLOSED','TRANSPORT_IO','FORWARD_IO','TRANSPORT_FAILED','ANCHOR_REATTACHED','AUTH','DENIED','LIMIT']);
    for(var item of records){
        if(['DAEMON_STARTED','DAEMON_STOPPED','DAEMON_READY'].includes(item.code)){outcomes.clear();prepared.clear();}
        if(item.code==='SETUP_TIMEOUT' || item.code==='SETUP_UNAVAILABLE'){
            var follow=item.request && prepared.get(item.source+':'+item.request) || 'unknown';
            item.message+='（'+results[follow]+'）';
            item.safeMessage+='（'+results[follow]+'）';
            item.key+='\n'+follow;
        }
        if(item.request){
            var key=item.source+':'+item.request;
            if(item.outcome!=='unknown'){
                for(var id of [item.request,item.setupRequest]){
                    var related=item.source+':'+id;
                    if(id && !prepared.has(related))prepared.set(related,item.outcome);
                }
            }
            if(item.code.startsWith('ANCHOR_RECOVERY_') && outcomes.has(key)){
                var row=outcomes.get(key);
                if(!row.recovered){
                    row.message+='（含恢复告警）';
                    row.safeMessage+='（含恢复告警）';
                    row.recovered=true;
                }
                row.technical+='\n'+item.technical;
                row.key+='\n'+item.key;
                continue;
            }
            if(terminal.has(item.code) || item.code==='FLOW_AFTER_SETUP' && item.outcome!=='opened')outcomes.set(key,item);
            else if(item.code==='OPENED')outcomes.delete(key);
        }
        result.push(item);
    }
    return result;
}

return view.extend({
    load:function(){return pg.call('logs',['read','','0'],['scope','before','current']).catch(function(){return {ok:false};});},
    render:function(data){
        var output=E('div',{'class':'pg-log-view','aria-label':'PassGo 运行日志',role:'log','aria-live':'off'});
        var status=E('p',{'class':'pg-log-status',role:'status'}),count=E('p',{'class':'pg-help'}),pending=false,paused=false,lastText='',management='',startupReport='';
        var truncated=false,scope='read',current=false,before='',next='',pageOffset=0,moreLocal=false,revision=0;
        var parsedInput=[],parsedLines=[],visible=[],rendered=null,rows=new Map(),table,body;
        var level=pg.select([['','全部级别'],['info','信息'],['warning','警告'],['error','错误'],['debug','调试']],'');
        level.setAttribute('aria-label','日志级别');
        var source=pg.select([['','全部来源'],['管理','启动与管理'],['核心','核心'],['本次','本次核心启动'],['程序','程序']],'');
        source.setAttribute('aria-label','日志来源');
        var older=pg.button('读取更早记录',function(){
            if(moreLocal){pageOffset+=120;output.scrollTop=0;draw(lastText);return;}
            return refresh(true,next);
        },'pg-action',()=>!pending && (moreLocal || !!next));
        function details(value){
            if(value.ok===false)throw new Error('日志存储读取失败');
            truncated=value.truncated===true;
            next=truncated && /^[0-9a-f]{72}$/.test(value.next_before || '')?value.next_before:'';
            management=value.management_text || '';startupReport=value.startup_report || '';
            status.textContent='更新时间：'+new Date().toLocaleTimeString()+
                (value.core_log_available===false?'；核心日志暂不可读取，显示独立管理日志':'；核心日志最多保留 '+(value.retention_hours || 24)+' 小时；占用 '+pg.bytes(value.used_bytes)+' / '+pg.bytes(value.capacity_bytes))+
                '；管理日志最多 80 条，重启设备后清空'+
                '；最近清理：'+(value.last_cleanup?new Date(value.last_cleanup*1000).toLocaleString('zh-CN',{hour12:false}):'尚无记录')+
                (value.dropped?'；丢弃 '+value.dropped+' 条':'')+(value.write_failed?'；存储失败 '+value.write_failed+' 次':'')+
                (value.cleanup_failed?'；自动清理失败 '+value.cleanup_failed+' 次':'')+
                (value.last_cleanup_error?'；最近失败 '+(value.last_cleanup_error.utc?new Date(value.last_cleanup_error.utc*1000).toLocaleString('zh-CN',{hour12:false}):'时间未知')+
                    ' · '+({permission:'目录或文件权限不足',invalid_store:'日志存储格式异常',busy:'日志存储正忙',no_space:'存储空间不足'}[value.last_cleanup_error.kind]||'存储读写失败'):'');
        }
        function draw(text){
            lastText=text || '';
            var input=[lastText,management,startupReport];
            if(input.some((value,index)=>value!==parsedInput[index])){
                parsedInput=input;
                parsedLines=byRequest([lastText,management].flatMap(text=>text.split(/\r?\n/).filter(Boolean).map(entry).filter(Boolean))
                    .sort((a,b)=>a.order-b.order).reverse());
                try{var report=JSON.parse(startupReport);if(report.ready===false || report.ok===false){
                    var record=entry('2000-01-01T00:00:00Z user.error passgo-supervisor: '+report.code+' stage=preflight'+(components.has(report.component)?' component='+report.component:''));
                    parsedLines.unshift({key:'startup:'+startupReport,time:'最近启动检查',order:0,level:'error',source:'管理',
                        message:report.message || record.message || '启动检查失败',safeMessage:record.safeMessage,safeFields:record.safeFields});
                }}catch(_){}
                var occurrences=new Map();parsedLines.forEach(item=>{var index=occurrences.get(item.key) || 0;occurrences.set(item.key,index+1);item.key+='\n'+index;});
            }
            var selected=source.value==='本次'?'核心':source.value;
            var matches=parsedLines.filter(item=>(!level.value || item.level===level.value || level.value==='warning' && item.recovered) && (!selected || item.source===selected));
            visible=matches.slice(pageOffset,pageOffset+120);
            moreLocal=pageOffset+visible.length<matches.length;
            older.hidden=!!selected && selected!=='核心';
            older.pgSync();
            count.textContent='本次读取匹配 '+matches.length+' 条，显示 '+visible.length+' 条。'+
                (truncated?'核心还有更早记录。':'')+(before || pageOffset?'正在查看较早记录，已暂停跟进。':'')+
                (current?'已核对本次核心启动。':'')+'每页最多显示 120 条，导出仅含当前显示的脱敏摘要。';
            if(rendered && visible.length===rendered.length && visible.every((item,index)=>item.key===rendered[index]))return;
            rendered=visible.map(item=>item.key);
            var scroll=output.scrollTop || 0,pinned=scroll<=2,anchor,offset;
            if(!pinned && body && output.getBoundingClientRect){
                offset=output.getBoundingClientRect().top;
                anchor=Array.from(body.children).find(row=>row.getBoundingClientRect().bottom>offset);
                if(anchor)offset=anchor.getBoundingClientRect().top;
            }
            if(!visible.length){output.replaceChildren(E('p',{'class':'pg-empty'},parsedLines.length?'暂无符合筛选条件的日志。':'暂无运行日志。'));rows.clear();table=body=null;return;}
            if(!table){
                body=E('tbody');table=E('table',{'class':'pg-log-table'},[
                    E('thead',{},E('tr',{},['时间','级别','来源','内容'].map(label=>E('th',{},label)))),body]);
                output.replaceChildren(table);
            }
            var keep=new Set();
            visible.forEach((item,index)=>{
                keep.add(item.key);var row=rows.get(item.key);
                if(!row){
                    var content=E('td',{},[item.message]);
                    if(item.technical){
                        var technical=E('details',{'class':'pg-log-technical'},[E('summary',{},'技术详情（仅本机显示）')]);
                        technical.ontoggle=function(){if(technical.open && technical.children.length===1)technical.appendChild(E('pre',{},item.technical));};
                        content.appendChild(technical);
                    }
                    row=E('tr',{},[E('td',{'class':'pg-log-time'},item.time || '—'),
                        E('td',{},E('span',{'class':'pg-log-level','data-level':item.level},({info:'信息',warning:'警告',error:'错误',debug:'调试'})[item.level] || '信息')),
                        E('td',{'class':'pg-log-source'},[item.source]),content]);rows.set(item.key,row);
                }
                if(body.children[index]!==row)body.insertBefore(row,body.children[index] || null);
            });
            for(var [key,row] of rows)if(!keep.has(key)){row.remove();rows.delete(key);}
            output.scrollTop=pinned?0:anchor && anchor.parentNode===body?scroll+anchor.getBoundingClientRect().top-offset:scroll;
        }
        function wantedScope(){
            return ['warning','error','info'].includes(level.value) && (truncated || scope!=='read')?level.value:'read';
        }
        level.onchange=source.onchange=function(){
            ++revision;
            pageOffset=0;
            if(before || current!==(source.value==='本次') || scope!==wantedScope())return refresh(true,'');
            draw(lastText);
        };
        async function refresh(force,cursor){
            if(pending || document.hidden || (paused || before || pageOffset) && force!==true)return;
            pending=true;older.pgSync();
            var target=wantedScope(),live=source.value==='本次',ticket=revision;
            try{
                var value=await pg.call('logs',[target,cursor || '',live?'1':'0'],['scope','before','current']);
                if(ticket===revision){
                    if(live && value.start_confirmed!==true)throw new Error('无法核对本次核心启动。');
                    details(value);scope=target;current=live;before=cursor || '';pageOffset=0;
                    if(force)output.scrollTop=0;
                    draw(value.text);
                }
            } catch(error){
                if(ticket===revision)status.textContent='日志读取失败，仍显示上次确认的结果。'+(cursor?'记录可能已轮换，请回到最新日志。':error.message);
            }
            finally{pending=false;older.pgSync();}
            if(ticket!==revision)return refresh(true,'');
        }
        try{details(data);draw(data.text);}catch(error){status.textContent=error.message;output.textContent='日志状态未知，请重试读取。';}poll.add(()=>refresh(false),5);
        var pause=pg.button('暂停刷新',function(){paused=!paused;pause.textContent=paused?'继续刷新':'暂停刷新';},'pg-action');
        return pg.page('运行日志',null,[pg.section('运行日志','核心未就绪时仍可查看启动阶段与具体失败原因。导出仅含当前筛选的摘要及受控错误码，原始日志保留在本机。',[
            E('div',{'class':'pg-actions'},[level,source,pg.button('刷新日志',()=>refresh(true),'pg-action pg-refresh'),pause,
                older,pg.button('回到最新日志',()=>refresh(true,''),'pg-action pg-up'),pg.button('导出脱敏摘要',()=>downloadSummary(visible),'pg-action')]),status,count,output
        ])]);
    },handleSave:null,handleSaveApply:null,handleReset:null
});
