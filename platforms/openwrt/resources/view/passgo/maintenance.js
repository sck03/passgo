'use strict';
'require view';
'require passgo as pg';
'require passgo_editor as editor';
return view.extend({
    load:function(){return Promise.all([pg.summary(),editor.load().catch(function(){return null;})]).then(function(v){v[0].settings=v[1];return v[0];});},
    render:function(data){
        var current=null,epoch=0,pending=false;
        var coreInfo=E('div'),rulesInfo=E('div'),settings=E('div'),feedback=E('p',{'class':'pg-status-note',role:'status'});
        var update=pg.button('更新 PGR 数据集',async function(){
            var observed=current;
            if(!observed?.running || pending)return;
            if(!window.confirm('按照当前配置的数据源与校验设置更新 PGR 数据集？失败保留旧数据集；成功只影响新业务。下载使用当前核心路由和共享预算。'))return;
            pending=true;++epoch;
            try {
                var next=await pg.mutate('update_rules',[],[],observed);
                draw({core:next,gateway:lastGateway});
                feedback.textContent='更新请求已接纳；请刷新状态核对下载、校验与激活结果。';
            } finally {pending=false;update.disabled=!current?.running || current.rule_update_running;}
        },'pg-action pg-refresh pg-primary',()=>!!current?.running && !current.rule_update_running && !pending);
        var lastGateway={};
        var release=pg.button('释放空闲内存',async function(){
            var observed=current;if(!observed || pending)return;
            pending=true;++epoch;
            try {var next=await pg.mutate('release_memory',[],[],observed);draw({core:next,gateway:lastGateway});feedback.textContent='可重建缓存已释放；正在使用的连接和稳定 Fake-IP 映射保留。';}
            finally {pending=false;release.disabled=!current?.instance;}
        },'pg-action pg-reset',()=>!!current?.instance && !pending);
        function draw(value){
            current=value.core || null;lastGateway=value.gateway || lastGateway;
            coreInfo.replaceChildren(pg.table([
                ['已安装核心 / 插件版本',lastGateway.version || '未取得'],
                ['当前核心状态',current?.running===true?'运行中':current?.running===false?'已停止':'未取得核心确认'],
                ['配置代数',Number.isSafeInteger(current?.generation)?current.generation:'未知'],
                ['缓冲缓存',pg.bytes(current?.resources?.memory?.cached_bytes)+' / '+pg.bytes(current?.resources?.memory?.cache_limit_bytes)+'（独立于 RSS）'],
                ['缓冲使用中',pg.bytes(current?.resources?.memory?.in_use_bytes)],
                ['升级范围','Rust 核心与 LuCI 使用同一个 PassGo 软件包'],
                ['配置保护','升级保留私有配置、凭据、规则和 FakeIP 数据；仍需核对启动与网络接管']
            ]));
            rulesInfo.replaceChildren(pg.table([
                ['标准数据集','sites.pgr（域名） / ip.pgr（地址）'],
                ['已加载规则类别',current?.rule_set_count ?? '未取得'],
                ['CN 类别',current?.cn_rules_ready===true?'可用':current?.cn_rules_ready===false?'未加载':'未知'],
                ['更新状态',current?.rule_update_running?'下载 / 校验 / 激活中':current?.rule_update_status || '尚无确认结果']
            ]));
            update.disabled=!current?.running || current.rule_update_running || pending;
            release.disabled=!current?.instance || pending;
        }
        async function refresh(){
            if(pending)return;
            var ticket=++epoch,value=await pg.status();
            if(ticket===epoch)draw(value);
        }
        settings.appendChild(data.settings?.profile?editor.render(data.settings,s=>s==='updates',{datasets:true}):
            E('p',{'class':'pg-status-note'},'数据集设置无法读取，请先检查配置文件。'));
        draw(data);
        return pg.page('更新管理',null,[
            pg.section('插件更新','核心与界面使用同一个 PassGo 软件包。',[
                coreInfo,E('div',{'class':'pg-actions'},[release,
                    E('a',{'class':'pg-action pg-open',href:L.url('admin','system','package-manager')},'系统软件包管理'),
                    E('a',{'class':'pg-action pg-download',href:'https://github.com/sck03/passgo/releases',target:'_blank',rel:'noopener noreferrer'},'官方版本与软件包')
                ]),E('p',{'class':'pg-status-note'},'本页尚不提供自动核心安装。请使用匹配设备架构、附带校验清单的完整包升级；文件版本、运行实例与接管确认分别核对。')]),
            pg.section('规则数据集',null,[rulesInfo,E('div',{'class':'pg-actions'},[
                update,pg.button('刷新状态',refresh,'cbi-button cbi-button-neutral')]),feedback,settings]),
            pg.section('使用帮助',null,[
                pg.table([
                    ['节点链路不可用','核对实际网络、到节点地址族、证书和独立引导 DNS；新业务可在 OPEN 前选择合格的 H2/H3 路径。'],
                    ['目标被拒绝','DENIED 是终态；核对路由和服务端授权，不换协议、节点或直连绕过。'],
                    ['DNS 失败','核对直连 / 代理解析器及 DNS 接管范围；代理解析失败不补发本地查询。'],
                    ['原生 UDP 不可用','H2 可靠载包不等于原生 UDP；需要原生或 Folio 修复时按实际协商能力判断。'],
                    ['配置或状态冲突','先只读刷新；文件已保存、核心已应用与系统接管已确认是三个状态，结果未知不自动重放。']
                ]),E('div',{'class':'pg-actions'},[
                    E('a',{'class':'pg-action pg-open',href:L.url('admin','services','passgo','connections')},'连接与原因码'),
                    E('a',{'class':'pg-action pg-open',href:L.url('admin','services','passgo','proxies')},'代理路径与按需测量')
                ])])
        ]);
    },handleSaveApply:null,handleSave:null,handleReset:null
});
