'use strict';
'require view';
'require ui';
'require passgo as pg';
'require passgo_editor as editor';

return view.extend({
    load:function(){return Promise.allSettled([editor.load(),pg.configuration(),pg.status()]);},
    render:function(loaded){
        loaded=loaded || [];
        function received(index){return loaded[index]?.status==='fulfilled'?loaded[index].value:null;}
        var initial=received(0),readiness=received(1) || {},runtime=received(2)?.core || {};
        var gate=pg.writeGate(received(2)?.gateway);
        var epoch=0,onlineEpoch=0,pending=false,onlineCandidate=null,base=initial?.profile?.revision || null;
        function field(key){return initial?.profile?.fields.find(f=>f.key===key)?.value || '';}
        var status=E('p',{'class':'pg-status-note',role:'status'},initial?'已载入设备配置，修改后保存，下次启动生效。':'配置读取失败，可重新导入完整配置或修复配置文件。');
        var online=E('input',{type:'password',value:field('profile_source.url'),maxlength:4096,spellcheck:'false',autocomplete:'new-password',
            placeholder:'粘贴 VPS 生成的完整配置订阅链接','aria-label':'配置订阅地址',input:function(){
                onlineEpoch++;
                if(!pending)discardOnline('订阅地址已改变，请重新下载并预览。');
            }});
        var onlineStatus=E('p',{'class':'pg-status-note',role:'status'},online.value?'已载入订阅地址，尚未下载。点击“下载并预览”，核对后点击“确认保存”。':'填写完整配置订阅地址，再点击“下载并预览”。');
        var onlinePreview=E('div',{'aria-label':'完整配置预览'}),downloadOnlineButton,saveOnlineButton,cancelOnlineButton;
        var raw=E('textarea',{rows:22,spellcheck:'false',autocomplete:'off','class':'pg-control pg-code-editor','aria-label':'配置文件内容',input:function(){epoch++;}},'');
        var secretRows=[],credentials=E('div'),credentialStatus=E('p',{'class':'pg-status-note',role:'status'});
        (readiness.nodes || []).filter(function(node){return !node.credential_in_profile;}).forEach(function(node){
            var input=E('input',{type:'password',maxlength:64,autocomplete:'new-password',spellcheck:'false',
                placeholder:node.credential_configured?'已配置；留空保留':'填写 64 位认证令牌','aria-label':node.name+' 认证令牌'});
            secretRows.push({node:node,input:input});
            credentials.appendChild(pg.setting(node.name+' · 认证令牌',input,node.credential_configured?'已配置，填写新值可更换。':'未配置；从 VPS 连接资料复制认证令牌。'));
        });
        if(!secretRows.length)credentials.appendChild(E('p',{'class':'pg-status-note'},(readiness.nodes || []).length?'认证信息已包含在配置中；编辑节点可更换。':'完整订阅会自动设置节点认证信息。'));
        var assignedSections=['inbound','dns','nodes','proxy_groups','tun','url_test','transport','resources','subscription','profile_source','updates'];
        function extraSection(section){return !assignedSections.includes(section);}
        var forms=[];
        function saved(next,source){
            initial={profile:next};
            forms.forEach(f=>{if(f!==source)f.pgRefresh(next);});
        }
        function form(groups,options){
            if(!initial?.profile)return E('p',{'class':'pg-empty'},'配置暂不可读取，请使用订阅导入或配置文件修复。');
            var result=editor.render(initial,groups,{...options,gate,saved});
            forms.push(result);return result;
        }
        var subscriptionStatus=E('div');
        var dnsEditor;
        async function clearDns(){
            var core=(await pg.summary()).core;
            if(core?.running!==true)throw new Error('请先启动核心，再清理 DNS 缓存。');
            await pg.mutate('clear_dns_cache',[],[],core);
            pg.notice('DNS 解析缓存已清理，Fake-IP 映射和现有连接保持不变。');
        }
        async function resetFakeIp(){
            var summary=await pg.summary();
            if(!(summary.core?.running===false || (!summary.core && ['stopped','blocked'].includes(summary.gateway?.phase))))
                throw new Error('请先在运行状态停止核心，再重置 Fake-IP 映射。');
            if(!window.confirm('重置已保存的 Fake-IP 映射？终端缓存的旧地址将失效，需要重新解析域名。'))return;
            var result=await pg.profile({type:'clear_fake_ip_cache',revision:dnsEditor.pgRevision()});
            pg.notice(result.notice);
        }
        var nodeBusy=false,nodeEpoch=0,updateNodes;
        function subscription(c){
            runtime=c || {};
            var configured=runtime.subscription_configured;
            subscriptionStatus.replaceChildren(pg.table([
                ['已保存的订阅来源',field('subscription.url')?'已设置':'未设置'],
                ['运行配置',configured===true?'已设置':configured===false?'未设置':'尚未确认'],
                ['更新状态',runtime.subscription_update_running?'正在更新':runtime.subscription_update_status || (runtime.running?'尚无更新结果':'启动后可更新节点')],
                ['更新范围','仅更新节点，保留本地规则、DNS 和认证信息']]));
            updateNodes?.pgSync();
        }
        subscription(runtime);
        pg.follow(subscriptionStatus,()=>runtime.subscription_update_running && !nodeBusy,async function(){
            var ticket=++nodeEpoch;
            try {
                var next=(await pg.status()).core;
                if(ticket===nodeEpoch && (!pg.sameScope(runtime,next) || next.sequence>=runtime.sequence))subscription(next);
            } catch(_) {
                if(ticket===nodeEpoch)subscriptionStatus.textContent='更新结果暂不可读，稍后继续核对。';
            }
        });
        async function saveCredentials(){
            var values={},submitted=[];
            secretRows.forEach(function(row){
                var value=row.input.value.trim();if(!value)return;
                if(!/^[a-fA-F0-9]{64}$/.test(value))throw new Error(row.node.name+' 的认证令牌须为 64 位十六进制。');
                values[row.node.credential_name]=value;submitted.push([row.input,row.input.value]);
            });
            if(!submitted.length){credentialStatus.textContent='认证信息未更改，原凭据保留。';return;}
            await pg.prepareProfileWrite();
            await pg.call('credentials',[JSON.stringify(values)],['text']);
            submitted.forEach(function(row){if(row[0].value===row[1])row[0].value='';});
            credentialStatus.textContent='认证信息已保存，下次启动生效。';
        }
        async function refreshNodes(){
            if(nodeBusy || runtime.subscription_update_running)return;
            nodeBusy=true;++nodeEpoch;
            try {
                var c=(await pg.status()).core;
                if(!c?.running)throw new Error('请先启动核心，再更新节点订阅。');
                if(c.subscription_configured!==true)throw new Error('当前配置未设置节点订阅地址。');
                if(c.subscription_update_running){subscription(c);return;}
                var receipt=await pg.mutate('update_subscription',[],[],c);
                if(receipt)subscription(receipt);
                subscription((await pg.status()).core);
            } finally {nodeBusy=false;updateNodes?.pgSync();}
        }
        function syncOnline(){[downloadOnlineButton,saveOnlineButton,cancelOnlineButton].forEach(b=>b?.pgSync?.());}
        async function discardOnline(message){
            var candidate=onlineCandidate;onlineCandidate=null;onlinePreview.replaceChildren();syncOnline();
            if(message)onlineStatus.textContent=message;
            if(candidate)await pg.profile({type:'abort_import',upload:candidate.upload}).catch(function(){});
        }
        async function updateOnline(){
            if(pending)return;
            var url=online.value.trim(),version=onlineEpoch;
            if(!url)throw new Error('请填写配置订阅地址。');
            pending=true;syncOnline();var upload;
            try {
                await discardOnline();
                onlineStatus.textContent='正在下载并检查完整配置，进度可在运行日志查看…';
                var reply=await pg.call('fetch_profile',[url],['url']),p=reply.explanation;upload=p?.upload;
                if(!/^[a-f0-9]{32}$/.test(upload || '') || !p?.preview || !Array.isArray(p.preview.nodes))throw new Error('订阅未返回有效配置，原配置保留。');
                if(version!==onlineEpoch || online.value.trim()!==url)throw new Error('订阅地址已改变，未保存。');
                var preview=p.preview;
                if(preview.valid===false){onlineStatus.textContent=preview.impact.note;return;}
                onlineCandidate={upload:upload,preview:preview,url:url,version:version};upload=null;
                onlinePreview.replaceChildren(pg.table([['节点数量',String(preview.nodes.length)],['配置影响',preview.impact.note]]));
                onlineStatus.textContent='下载和检查已完成，尚未保存。核对预览后点击“确认保存”；点击“取消预览”保留当前配置。';
            } catch(error) {
                onlineStatus.textContent=error.message;
                throw error;
            } finally {if(upload)await pg.profile({type:'abort_import',upload:upload}).catch(function(){});pending=false;syncOnline();}
        }
        async function saveOnline(){
            if(pending || !onlineCandidate)return;
            var candidate=onlineCandidate,preview=candidate.preview,version=candidate.version,url=candidate.url;
            if(version!==onlineEpoch || online.value.trim()!==url){await discardOnline('订阅地址已改变，请重新下载并预览。');return;}
            if(!window.confirm('保存完整配置：'+preview.nodes.length+' 个节点。'+preview.impact.note+'\n将替换设备配置，当前未保存的设置不会被提交。保存后请在运行状态启动核心并确认接管。确认保存？')){
                onlineStatus.textContent='尚未保存，预览已保留。可点击“确认保存”继续，或点击“取消预览”。';return;
            }
            pending=true;syncOnline();
            try {
                var saved=await pg.profile({type:'commit_import',upload:candidate.upload,revision:preview.revision,candidate:preview.candidate_sha256});
                onlineStatus.textContent=saved.notice || '订阅配置已保存，正在重新载入页面…';
                if(version===onlineEpoch && online.value.trim()===url && !epoch && !secretRows.some(r=>r.input.value) && !forms.some(f=>f.pgDirty?.()))
                    setTimeout(function(){window.location.reload();},0);
                else onlineStatus.textContent='配置已更新，未保存的编辑已保留。请核对后重新加载。';
            } catch(error) {
                onlineStatus.textContent=error.message;
                throw error;
            } finally {await discardOnline();pending=false;syncOnline();}
        }
        async function saveRaw(){
            if(pending)return;
            var text=raw.value,version=epoch;pending=true;var staged;
            try {
                staged=await pg.stageImport(text);var p=staged.preview;
                if(version!==epoch || raw.value!==text)throw new Error('编辑内容已改变，请重新保存。');
                if(base && base!==p.revision)throw new Error('设备配置已更新，当前编辑内容保留，请核对后再保存。');
                if(p.valid===false){status.textContent=p.impact.note;return;}
                if(!window.confirm('保存完整配置：'+p.nodes.length+' 个节点。\n'+p.impact.note+'\n确认保存？'))return;
                var saved=await pg.profile({type:'commit_import',upload:staged.upload,revision:p.revision,candidate:p.candidate_sha256});
                if(version===epoch)base=saved.explanation?.revision || base;
                status.textContent=saved.notice || '配置已保存，下次启动生效。';
            } finally {if(staged)await pg.profile({type:'abort_import',upload:staged.upload}).catch(function(){});pending=false;}
        }
        async function readRaw(){
            if(pending)return;
            if(raw.value && !window.confirm('放弃当前编辑内容，重新加载设备配置？'))return;
            var version=epoch,p=await pg.profile({type:'backup'});if(version!==epoch)return;
            raw.value=p.explanation.text;base=p.explanation.revision;status.textContent='已重新加载设备配置。';
        }
        async function exportRaw(){
            var p=(await pg.profile({type:'backup'})).explanation;if(!p?.text)throw new Error('配置导出失败。');
            var url=URL.createObjectURL(new Blob([p.text],{type:'application/yaml;charset=utf-8'})),link=E('a',{href:url,download:'passgo-config.yaml'});
            document.body.appendChild(link);link.click();link.remove();setTimeout(()=>URL.revokeObjectURL(url),1000);
        }
        var upload=E('input',{type:'file',accept:'.yaml,.yml,.toml','aria-label':'上传配置文件',change:function(e){
            var file=e.target.files[0];if(!file)return;
            if(file.size>1048576)throw new Error('配置文件最多 1 MiB。');
            if(raw.value && !window.confirm('用所选文件替换当前编辑内容？'))return;
            var version=++epoch;return file.text().then(function(text){if(version===epoch){raw.value=text;base=null;status.textContent='已载入文件，检查后保存。';}});
        }});
        var page=pg.page('配置订阅',null,[
            pg.section('订阅管理',null,()=>[
                E('div',{'class':'pg-source-grid'},[
                    E('section',{'class':'pg-source-panel'},[
                        E('h3',{},'完整配置'),E('p',{'class':'pg-status-note'},'更新会替换本地设置，请先核对来源。'),
                        pg.setting('完整配置订阅地址',online,'使用 VPS 的 OpenWrt 完整配置链接，自签链接请保留证书指纹部分。'),
                        E('div',{'class':'pg-actions'},[
                            downloadOnlineButton=gate.button('下载并预览',updateOnline,'cbi-button cbi-button-apply pg-primary',()=>!pending),
                            saveOnlineButton=gate.button('确认保存',saveOnline,'cbi-button cbi-button-save',()=>!pending && !!onlineCandidate),
                            cancelOnlineButton=pg.button('取消预览',()=>discardOnline('已取消预览，当前配置与核心运行状态保留。'),'cbi-button cbi-button-reset',()=>!pending && !!onlineCandidate)
                        ]),onlineStatus,onlinePreview
                    ]),
                    E('section',{'class':'pg-source-panel'},[
                        E('h3',{},'节点自动更新'),E('p',{'class':'pg-status-note'},'使用 VPS 的 nodes.yaml 链接。更新会保留规则、DNS、TUN 和认证信息。'),
                        form(s=>s==='subscription',{actions:[updateNodes=gate.button('更新节点',refreshNodes,'cbi-button cbi-button-apply',()=>!nodeBusy && !runtime.subscription_update_running)]}),subscriptionStatus
                    ])
                ])
            ],'subscriptions'),
            pg.section('节点管理','订阅节点自动显示在列表中，按需编辑或添加。',()=>[form(s=>s==='nodes',{nodes:true,credentials:readiness.nodes}),E('h3',{},'认证信息'),credentials,
                secretRows.length?E('div',{'class':'pg-actions'},[gate.button('保存认证信息',saveCredentials,'cbi-button cbi-button-save pg-primary')]):'',credentialStatus],'nodes'),
            pg.section('节点组','创建和编辑命名组；成员只引用现有节点，修改经核心预览后保存。',()=>form(s=>s==='proxy_groups'),'groups'),
            pg.section('DNS 设置',null,()=>[dnsEditor=form(s=>s==='dns',{cacheRows:{
                'DNS':()=>[pg.setting('清理 DNS 缓存',pg.button('清理',clearDns,'cbi-button cbi-button-neutral'),
                    '无需停止核心。仅清除 DNS 解析结果，保留 Fake-IP 映射。DNS 缓存关闭时没有解析记录可清理。')],
                'DNS 例外':()=>[E('details',{'class':'pg-fold'},[E('summary',{},'高级操作'),
                    pg.setting('重置 Fake-IP 映射',gate.button('重置',resetFakeIp,'cbi-button cbi-button-remove'),
                        '仅在停止核心后使用。删除持久映射，终端需要重新解析域名。')])]
            }})],'dns'),
            pg.section('入站与 TUN','混合代理使用本机回环监听；接管接口和设备范围请在网络设置中配置。',()=>form(s=>['inbound','tun'].includes(s)),'tun'),
            pg.section('传输与资源','拥塞控制影响本端 H3 发送，UDP 模式按实际能力协商。资源预算默认自动，受控预留与实际内存不同；高级预算和按需测速可展开调整。',
                ()=>form(s=>['transport','resources','url_test'].includes(s),{sectionOrder:['transport','resources','url_test'],advancedSections:['resources','url_test']}),'transport'),
            ...(initial?.profile?.fields.some(f=>extraSection(f.section))?
                [pg.section('其他设置','新增配置节仍由核心解释和校验。',()=>form(extraSection),'other')]:[]),
            pg.section('配置文件',null,function(){readRaw().catch(function(error){status.textContent=error.message;});return [pg.setting('上传配置',upload),status,pg.field('配置内容',raw,'BEGIN CERTIFICATE 是用于验证服务器的公开证书，服务器私钥不应出现在客户端配置中。'),E('div',{'class':'pg-actions'},[
                gate.button('保存配置',saveRaw,'cbi-button cbi-button-save pg-primary'),pg.button('重新加载',readRaw,'cbi-button cbi-button-reset'),pg.button('导出配置',exportRaw,'cbi-button cbi-button-neutral')
            ])];},'file')
        ],null,false,g=>gate.update(page,g));
        return page;
    },handleSaveApply:null,handleSave:null,handleReset:null
});
