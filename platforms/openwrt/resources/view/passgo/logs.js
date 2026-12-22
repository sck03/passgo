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
        NETWORK_CHANGED:'网络发生变化，后续连接将重新选择路径。',LISTENER_RESTART_REQUIRED:'监听或缓存范围已改变，请重新启动核心。'};
    var code=message.split(/\s/,1)[0];
    var faults={OPEN_LIMIT:'开流额度不足，请检查并发连接与服务端设备限额。',OPEN_DENIED:'目标被出口规则拒绝。',
        OPEN_TIMEOUT:'开流超时，请检查节点链路。',OPEN_TLS:'节点证书验证失败。',OPEN_AUTH:'节点认证失败。',
        DIAL:'目标连接失败。',TIMEOUT:'连接无进展，已超时。',EXPIRED:'恢复期限已到，连接已结束。',
        ANCHOR_REATTACHED:'连接已重附着；频繁出现时请检查链路稳定性。',LOG_CAPACITY:'日志事件较多，已合并或丢弃超额事件。',
        RULE_UPDATE_FAILED:'规则更新失败，继续使用当前规则。',RULES_UPDATED:'规则更新完成，新连接使用新规则。'};
    if(known[code] || faults[code])message=(known[code] || faults[code])+message.slice(code.length);
    var stages={'admission':'准入','restore-target':'还原目标','routing':'匹配规则','capacity':'分配连接名额',
        'direct-connect':'直连解析与建连','node-connect':'节点解析与建连','target-open':'远端目标开流','forward':'收发数据','recovery':'恢复连接'};
    message=message.replace(/kind=(TCP|UDP)/g,'[$1]').replace(/route=(DIRECT|PROXY|REJECT|UNKNOWN)/g,(_,v)=>({DIRECT:'直连',PROXY:'代理',REJECT:'规则拒绝',UNKNOWN:'路径未选定'})[v])
        .replace(/rule=(\d+|default-direct|default|unknown|builtin-cn|builtin-lan|builtin-invalid-target)/g,(_,v)=>
            ({unknown:'规则尚未匹配',default:'默认代理规则','default-direct':'默认直连规则','builtin-cn':'内置 CN 规则','builtin-lan':'内置局域网规则','builtin-invalid-target':'内置无效目标规则'})[v] || '规则 #'+v)
        .replace(/protocol=(Anchor|Quota|Folio|direct|unknown)/g,(_,v)=>'协议：'+(({direct:'本机 TCP/UDP',unknown:'尚未选定'})[v] || v))
        .replace(/carrier=(H2|H3|local|unknown)/g,(_,v)=>'承载：'+(({local:'本机套接字',unknown:'尚未选定'})[v] || v))
        .replace(/stage=([a-z-]+)/g,(_,v)=>'阶段：'+(stages[v] || v))
        .replace(/node=(\d+|unknown|local)/g,(_,v)=>v==='unknown'?'节点尚未选定':v==='local'?'本机直连':'节点 #'+v)
        .replace(/config_generation=(\d+)/g,'配置代数：$1')
        .replace(/occurrences=(\d+)/g,'同类次数：$1').replace(/last_event=(\d+)/g,'最近事件：$1').replace(/last_flow=(\d+|none)/g,(_,v)=>v==='none'?'':'最近连接：'+v);
    return {time:time,level:level,source:tag==='passgo-supervisor' || explanations[parts[4]]?'管理':tag==='passgo-core'?'核心':'程序',message:message};
}
return view.extend({
    load:function(){return pg.call('logs').catch(function(){return {text:''};});},
    render:function(data){
        var output=E('div',{'class':'pg-log-view','aria-label':'PassGo 运行日志',role:'log','aria-live':'off'});
        var status=E('p',{'class':'pg-log-status',role:'status'}),pending=false,paused=false,lastText='';
        var level=pg.select([['','全部级别'],['info','信息'],['warning','警告'],['error','错误'],['debug','调试']],'');
        level.setAttribute('aria-label','日志级别');
        function draw(text){
            lastText=text || '';
            var lines=lastText.split(/\r?\n/).filter(Boolean).slice(-120).map(entry).filter(Boolean).reverse();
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
            try{var value=await pg.call('logs');draw(value.text);status.textContent='更新时间：'+new Date().toLocaleTimeString();}
            catch(error){status.textContent='日志读取失败：'+error.message;}
            finally{pending=false;}
        }
        draw(data.text);poll.add(()=>refresh(false),5);
        var pause=pg.button('暂停刷新',function(){paused=!paused;pause.textContent=paused?'继续刷新':'暂停刷新';},'pg-action');
        return pg.page('运行日志',null,[pg.section('运行日志',null,[
            E('div',{'class':'pg-actions'},[level,pg.button('刷新日志',()=>refresh(true),'pg-action pg-refresh'),pause,
                pg.button('回到最新日志',()=>{output.scrollTop=0;},'pg-action pg-up')]),status,output
        ])]);
    },handleSave:null,handleSaveApply:null,handleReset:null
});
