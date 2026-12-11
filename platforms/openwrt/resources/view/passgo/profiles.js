'use strict';
'require view';
'require ui';
'require passgo as pg';
return view.extend({
    load:function(){return {};},
    render:function(){
        var reader=null,epoch=0,base=null;
        function invalidate(){epoch++;if(reader){reader.abort();formatStatus.textContent='读取已取消；草稿未被替换。';}}
        var profile=E('textarea',{'class':'cbi-input-textarea pg-control pg-code-editor',rows:24,spellcheck:'false',autocomplete:'off','input':invalidate,'aria-label':'PassGo YAML 或 TOML 配置'});
        var secrets=E('textarea',{'class':'cbi-input-textarea pg-control',rows:3,autocomplete:'off',spellcheck:'false','aria-label':'PassGo 节点凭据','placeholder':'{"PASSGO_NODE_TOKEN":"64 位十六进制令牌"}'});
        var formatStatus=E('p',{'class':'pg-status-note','role':'status','aria-live':'polite'},'尚未读取配置。按需读取已保存的 YAML，或选择文件／粘贴内容进行完整替换。');
        var cancel=pg.button('取消读取',function(){invalidate();formatStatus.textContent='读取已取消；草稿未被替换。';},null,()=>!!reader && !reader.signal.aborted);
        async function loadSaved(raw){
            if(reader || (profile.value && !window.confirm('以设备上的配置替换当前草稿？')))return;
            var job=reader=new AbortController(), version=++epoch;
            cancel.disabled=false;
            try {
                var value=raw ? await pg.call('profile') : (await pg.profile({type:'export'},{signal:job.signal,progress:function(n,total){if(epoch===version)formatStatus.textContent='正在读取 YAML：'+Math.floor(100*n/total)+'%';}})).explanation;
                if(job.signal.aborted || version!==epoch)return;
                if(!value || typeof value.text!=='string' || !/^[a-f0-9]{64}$/.test(value.revision))throw new Error('未取得有效配置版本');
                profile.value=value.text;base=value.revision;
                formatStatus.textContent=raw?'当前编辑区：设备配置原文（修复模式）。':'当前编辑区：YAML（核心从已保存配置生成）。';
            } catch(error) {
                if(version===epoch){formatStatus.textContent='读取未完成；草稿未被替换。';throw error;}
            } finally {reader=null;cancel.disabled=true;}
        }
        var upload=E('input',{type:'file',accept:'.yaml,.yml,.toml','class':'pg-control','change':function(e){
            var f=e.target.files[0];if(!f)return;
            if(f.size>1048576){ui.addNotification(null,E('p',{},'配置不得超过 1 MiB'),'error');return;}
            var format=/\.toml$/i.test(f.name)?'TOML':'YAML';
            invalidate();var version=epoch;
            return f.text().then(function(text){if(version!==epoch)return;profile.value=text;base=null;formatStatus.textContent='已载入 '+format+' 文件；格式与规则由核心统一识别、校验。';});
        }});
        upload.id='pg-profile-upload';
        var uploadField=pg.field('导入配置文件',upload,'支持 YAML、YML、TOML；最多 1 MiB。上传暂存 5 分钟，过期后需重新预览。',true);
        secrets.id='pg-profile-secrets';
        var profileField=pg.field('配置内容',profile,'按需读取为 YAML；也可粘贴或上传 TOML。核心将两种格式转换到同一配置模型，设备仍保存为 client.toml。原文修复入口限 64 KiB；完整分块导入／导出上限 1 MiB。不等于完整兼容 Mihomo 配置。',true);
        var credentialField=pg.field('节点凭据 JSON',secrets,'凭据只写入设备私有文件，不回显到状态页或配置备份；令牌不得粘贴进配置正文。',true);

        function downloadBackup(){
            return pg.profile({type:'export'}).then(function(result){
                if(result.error) throw new Error(result.error);
                var value=result.explanation;
                if(!value || typeof value.text!=='string') throw new Error('备份未确认');
                if(!window.confirm(value.note)) return;
                var url=URL.createObjectURL(new Blob([value.text],{type:'application/yaml;charset=utf-8'}));
                var link=E('a',{href:url,download:'passgo-backup.yaml'});
                document.body.appendChild(link);link.click();link.remove();
                setTimeout(function(){URL.revokeObjectURL(url);},1000);
            });
        }
        async function saveProfile(){
            var candidate=profile.value,version=epoch;
            var staged=await pg.stageImport(candidate),p=staged.preview;
            try {
                if(version!==epoch || profile.value!==candidate)throw new Error('草稿已改变，未提交。');
                if(base!==null && base!==p.revision)throw new Error('设备配置已改变，未覆盖；请保留草稿、重新读取后再编辑。');
                if(p.valid===false){pg.notice(p.impact.note);return;}
                if(!window.confirm('将替换完整配置：节点 '+p.nodes.length+'，路由规则 '+p.rules+'，DNS 规则 '+p.dns_rules+'。\n'+p.impact.note+'\nSHA-256：'+p.candidate_sha256+'\n凭据和证书须单独准备。确认保存？')) return;
                var result=await pg.profile({type:'commit_import',upload:staged.upload,revision:p.revision,candidate:p.candidate_sha256});
                if(version===epoch && /^[a-f0-9]{64}$/.test(result.explanation?.revision || ''))base=result.explanation.revision;
                pg.notice(result.notice || '文件已保存；核心尚未应用，下次启动生效；系统接管须另行确认。');
            } finally { await pg.profile({type:'abort_import',upload:staged.upload}).catch(function(){}); }
        }
        async function refreshSubscription(){
            var observed=(await pg.status()).core;
            if(!observed?.running || !observed.instance || !Number.isSafeInteger(observed.generation))throw new Error('核心状态未确认，未刷新订阅。');
            if(observed.subscription_configured!==true){pg.notice(observed.subscription_configured===false?'当前运行配置没有订阅来源。':'订阅状态未知，未提交。');return;}
            if(!window.confirm('刷新核心运行配置（第 '+observed.generation+' 代）的订阅节点？不会提交编辑区草稿。'))return;
            await pg.mutate('update_subscription',[],[],observed);
            pg.notice('更新已提交，请在运行概览查看结果。');
        }

        return pg.page('核心配置','以核心校验结果为准；保存配置不会自动启动服务或改变系统接管。',[
            pg.section('配置文件','推荐 YAML；兼容 YAML、YML 和 TOML。上传后先由核心完整解析和预览，确认后才替换本地配置。',[formatStatus,
                E('div',{'class':'pg-actions'},[pg.button('读取已保存的 YAML',()=>loadSaved(false)),cancel,pg.button('读取原文（修复）',()=>loadSaved(true))]),uploadField,profileField,
                E('div',{'class':'pg-actions'},[
                    pg.button('导出 YAML 私密备份',downloadBackup),
                    pg.button('预览并保存配置',saveProfile),
                    pg.button('校验网关与核心配置',function(){return pg.call('validate').then(function(){pg.notice('只读校验通过；未应用配置或改变系统接管。');});})
                ])]),
            pg.section('节点凭据','凭据与可编辑配置分开保存，便于备份配置时不带出令牌。',[credentialField,pg.button('保存凭据',function(){return pg.call('credentials',[secrets.value],['text']).then(function(){secrets.value='';pg.notice('凭据文件已保存；核心尚未应用，下次启动读取。');});})]),
            pg.section('订阅','仅在点击时核对核心运行版本；只刷新该版本已声明的来源，不读取或覆盖编辑区。',pg.button('刷新订阅节点',refreshSubscription))
        ]);
    },handleSaveApply:null,handleSave:null,handleReset:null
});
