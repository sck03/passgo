'use strict';
'require view';
'require poll';
'require passgo as pg';
function flag(v, yes, no) {return v===true?yes:v===false?no:'状态未知';}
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
        var cells={},last={},identity=null,epoch=0,ticket=0,receipt=null,previous=null,busy=false;
        var modeSnapshot=data.strategy || null,modeButtons=[],diagnostics=E('div'),extra=E('div');
        var approval=pg.confirmation(),startup=E('div',{'class':'pg-startup','aria-live':'polite'});
        function startupStatus(value){
            startup.replaceChildren();
            if(value?.ready!==false)return;
            startup.appendChild(E('strong',{},'启动检查未通过'));
            startup.appendChild(E('p',{},value.message || '请检查配置。'));
            startup.appendChild(E('a',{'class':'cbi-button',href:L.url('admin','services','passgo','profiles')+'#nodes'},'配置节点'));
            startup.appendChild(E('a',{'class':'cbi-button',href:L.url('admin','services','passgo','logs')},'查看日志'));
        }
        function metrics(labels){return E('dl',{'class':'pg-metrics pg-dashboard-metrics'},labels.map(function(label){
            cells[label]=E('dd');return E('div',{},[E('dt',{},label),cells[label]]);
        }));}
        function facts(labels){return E('table',{'class':'pg-data pg-facts'},labels.map(function(label){
            cells[label]=E('td');return E('tr',{},[E('th',{scope:'row'},label),cells[label]]);
        }));}
        var cards=metrics(['核心状态','上传速度','下载速度','累计上传','累计下载','活动连接','核心内存','核心 CPU']);
        var technical=facts(['核心实际配置','设备配置文件','节点凭据文件','待确认时间','系统接管核验','内核直连例外命中']);
        var version=E('span',{'class':'pg-count'});
        function put(label,text){var node=cells[label];text=String(text ?? '状态未知');if(node.textContent!==text)node.textContent=text;}
        function syncModes(){modeButtons.forEach(function(item){
            item.button.disabled=busy || !modeSnapshot?.running;
            item.button.setAttribute('aria-pressed',String(modeSnapshot?.outbound_mode===item.value));
        });}
        var modes=E('div',{'class':'pg-actions','aria-label':'出站模式'},['rule','global','direct'].map(function(value,index){
            var button=pg.button(['规则分流','全局代理','全部直连'][index],async function(){
                var observed=modeSnapshot;if(!observed)return;
                busy=true;++ticket;syncModes();
                try {
                    var next=await pg.mutate('set',['mode',value,''],['kind','value','strategy'],observed);
                    modeSnapshot=next;draw({core:next,gateway:last.gateway},false);
                } catch(error){modeSnapshot=null;throw error;}
                finally {busy=false;syncModes();}
            },'pg-action',()=>!busy && !!modeSnapshot?.running);
            modeButtons.push({value:value,button:button});return button;
        }));
        function draw(value,fresh=true){
            var c=value.core || {},g=value.gateway || {},now=performance.now();
            var key=stamp(c) && [stamp(c),g.phase,g.activation,g.configured].join(':');
            if(key!==identity){identity=key;epoch++;receipt=null;previous=null;diagnostics.replaceChildren();extra.replaceChildren();
                ['上传速度','下载速度','核心内存','核心 CPU'].forEach(label=>put(label,'状态未知'));}
            if(modeSnapshot && (c.instance!==modeSnapshot.instance || c.generation!==modeSnapshot.generation))modeSnapshot=null;
            if(fresh)approval.update(g);
            last=value;version.textContent=g.version || '版本未知';
            put('核心状态',flag(c.running,'运行中','已停止'));cells['核心状态'].setAttribute('data-state',flag(c.running,'running','stopped'));
            put('活动连接',c.active_flows ?? c.flows?.length);
            put('累计上传',pg.bytes(c.application_upload_bytes));put('累计下载',pg.bytes(c.application_download_bytes));
            if(fresh){
                var duration=previous?(now-previous.time)/1000:0;
                ['upload','download'].forEach(function(direction,index){
                    var count=c['application_'+direction+'_bytes'],before=previous?.core['application_'+direction+'_bytes'];
                    var valid=identity && duration>0 && duration<=15 && Number.isSafeInteger(count) && Number.isSafeInteger(before) && count>=before;
                    put(['上传速度','下载速度'][index],valid?pg.bytes((count-before)/duration)+'/s':'状态未知');
                });
                var p=value.process,old=previous?.process,cpu=null;
                put('核心内存',pg.bytes(p?.rss_bytes));
                if(p && old && p.identity===old.identity && p.system_ticks>old.system_ticks && p.cpu_ticks>=old.cpu_ticks && duration<=15)
                    cpu=(p.cpu_ticks-old.cpu_ticks)*p.cpu_count*100/(p.system_ticks-old.system_ticks);
                put('核心 CPU',Number.isFinite(cpu)?cpu.toFixed(1)+'%':'状态未知');
                previous=identity?{time:now,core:c,process:p}:null;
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
            var started=epoch,c=(await pg.status()).core;
            if(started!==epoch || !identity || stamp(c)!==stamp(last.core))throw new Error('状态已变化，请重新读取。');
            modeSnapshot=c;syncModes();
            extra.replaceChildren(pg.table([
                ['核心内存（RSS）',pg.bytes(last.process?.rss_bytes)],
                ['按占用分摊内存（PSS）',pg.bytes(last.process?.pss_bytes)],
                ['匿名内存',pg.bytes(last.process?.anonymous_bytes)],
                ['出站模式',c.outbound_mode],['节点策略',c.node_strategy],['协议策略',c.protocol_strategy],
                ['共享上行限额',pg.bytes(c.upload_bytes_per_second)+'/s'],
                ['业务 / 测量 / 控制名额',c.resources?['flows','measurements','commands'].map(k=>c.resources[k+'_used']+' / '+c.resources[k+'_limit']).join('；'):'未知'],
                ['实现范围',c.resources?.capabilities?Object.values(c.resources.capabilities).join('\n'):'未知']
            ]));
        }
        function showDiagnostics(){
            var started=epoch;receipt=null;draw(last,false);
            return pg.call('diagnostics').then(function(d){
                if(started!==epoch)return;
                var network=({verified:'本次核验通过',unverified:'本次未能核验通过',not_active:'不在活动接管阶段'})[d.network_verification] || '状态未知';
                if(identity && stamp(d.file_check)===stamp(last.core) && d.phase===last.gateway?.phase){
                    receipt={matches:d.file_check.saved_file_matches,network:network,time:new Date().toLocaleTimeString(),direct:d.network_verification==='verified'?d.kernel_direct:null};draw(last,false);
                }
                diagnostics.replaceChildren(pg.table(Object.keys(d.dependencies || {}).map(k=>[k,flag(d.dependencies[k],'已安装','缺少')])));
            });
        }
        function refresh(){
            if(document.hidden || busy)return Promise.resolve();var request=++ticket;
            return pg.dashboard().then(function(value){if(ticket===request)draw(value);},function(){if(ticket===request)draw({});});
        }
        draw(data);poll.add(refresh,3);
        return pg.page('运行状态',null,[pg.section('运行状态',null,[startup,cards,
            E('div',{'class':'pg-dashboard-summary'},[modes,E('div',{'class':'pg-actions'},[
                E('a',{'class':'pg-action',href:L.url('admin','services','passgo','connections')},'查看活动连接'),
                E('a',{'class':'pg-action',href:L.url('admin','services','passgo','profiles')},'管理配置与订阅')])]),
            E('p',{'class':'pg-help'},'速率与流量来自当前核心，内存与 CPU 来自核心进程。'),
            E('details',{'class':'pg-fold'},[E('summary',{},'诊断信息'),technical,E('div',{'class':'pg-actions'},[
                pg.button('读取资源详情',resources,'pg-action pg-refresh'),pg.button('依赖与恢复诊断',showDiagnostics,'pg-action pg-refresh')]),
                E('p',{'class':'pg-help'},'点击“依赖与恢复诊断”核对保存配置和系统接管；结论仅对应本次实例与核验时间。'),extra,diagnostics])
        ])],E('div',{'class':'pg-approval'},[version,approval.element,
            pg.button('刷新状态',async function(){modeSnapshot=(await pg.status()).core;await refresh();syncModes();},'pg-action pg-refresh'),
            pg.button('启动',async function(){try{await pg.call('start');startupStatus(null);}catch(error){startupStatus(error.details || {ready:false,message:error.message});throw error;}modeSnapshot=(await pg.status()).core;await refresh();},'pg-primary'),
            pg.button('停止并恢复网络',async function(){await pg.call('stop');await refresh();},'pg-action pg-stop pg-danger')]));
    },handleSaveApply:null,handleSave:null,handleReset:null
});
