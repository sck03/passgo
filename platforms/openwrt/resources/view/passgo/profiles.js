'use strict';
'require view';
'require ui';
'require passgo as pg';
'require passgo_editor as editor';
return view.extend({
    load:function(){return {};},
    render:function(){
        var reader=null,epoch=0,base=null;
        function invalidate(){epoch++;if(reader){reader.abort();formatStatus.textContent='读取已取消；草稿未被替换。';}}
        var profile=E('textarea',{'class':'cbi-input-textarea pg-control pg-code-editor',rows:24,spellcheck:'false',autocomplete:'off','input':invalidate,'aria-label':'PassGo YAML 或 TOML 配置'});
        var secrets=E('textarea',{'class':'cbi-input-textarea pg-control',rows:3,autocomplete:'off',spellcheck:'false','aria-label':'PassGo 节点凭据','placeholder':'{"PASSGO_NODE_TOKEN":"64 位十六进制令牌"}'});
        var formatStatus=E('p',{'class':'pg-status-note',role:'status'},'尚未读取配置。');
        var cancel=pg.button('取消读取',function(){invalidate();formatStatus.textContent='读取已取消；草稿未被替换。';},'pg-action pg-x',()=>!!reader && !reader.signal.aborted);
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
            if(profile.value && !window.confirm('用所选文件替换编辑区的草稿？')){upload.value='';return;}
            var format=/\.toml$/i.test(f.name)?'TOML':'YAML';
            invalidate();var version=epoch;
            return f.text().then(function(text){if(version!==epoch)return;profile.value=text;base=null;formatStatus.textContent='已载入 '+format+' 文件；格式与规则由核心统一识别、校验。';});
        }});
        upload.id='pg-profile-upload';
        var uploadField=pg.setting('本地文件',upload,'YAML、YML 或 TOML，最多 1 MiB。上传暂存 5 分钟。');
        secrets.id='pg-profile-secrets';
        var profileField=pg.field('配置内容',profile,'设备保存为 client.toml。原文修复限 64 KiB，导入与导出限 1 MiB。');
        var credentialField=pg.field('节点凭据 JSON',secrets,'凭据只写入设备私有文件，不回显到状态页或配置备份；令牌不得粘贴进配置正文。');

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
        var subscription=E('div'), credentials=E('p',{'class':'pg-status-note',role:'status'});
        async function readSubscription(){
            subscription.replaceChildren();
            var c=(await pg.status()).core || {};
            subscription.replaceChildren(pg.table([['运行版本',c.generation],['订阅来源',c.subscription_configured==null?'未知':c.subscription_configured?'已配置':'未配置'],
                ['更新状态',c.subscription_update_running?'更新中':c.subscription_update_status || '未知']]));
            return c;
        }
        async function refreshSubscription(){
            var observed=await readSubscription();
            if(!observed?.running || !observed.instance || !Number.isSafeInteger(observed.generation))throw new Error('核心状态未确认，未刷新订阅。');
            if(observed.subscription_configured!==true){pg.notice(observed.subscription_configured===false?'当前运行配置没有订阅来源。':'订阅状态未知，未提交。');return;}
            if(!window.confirm('刷新核心运行配置（第 '+observed.generation+' 代）的订阅节点？不会提交编辑区草稿。'))return;
            await pg.mutate('update_subscription',[],[],observed);
            subscription.replaceChildren(E('p',{'class':'pg-status-note'},'更新已提交，结果待读取。'));
        }

        var form=E('div'), open=pg.button('读取可视化配置',async function(){
            var data=await editor.load();
            form.replaceChildren(editor.render(data));
        },'pg-action pg-open pg-primary');
        form.appendChild(open);
        async function saveSecrets(){
            var submitted=secrets.value;
            await pg.call('credentials',[submitted],['text']);
            if(secrets.value===submitted)secrets.value='';
            credentials.textContent='凭据文件已保存；核心尚未应用，下次启动读取。';
        }
        return pg.page('配置管理',null,[
            pg.section('节点、DNS 与 TUN','可视化编辑与源码各自保留草稿。停止核心后保存，历史版本不含凭据。',form),
            pg.section('配置文件',null,[pg.setting('设备配置',[pg.button('读取已保存的 YAML',()=>loadSaved(false),'pg-action pg-open'),
                pg.button('读取原文（修复）',()=>loadSaved(true),'pg-action pg-open'),cancel]),uploadField,formatStatus,profileField,
                E('div',{'class':'pg-actions'},[
                    pg.button('预览并保存配置',saveProfile,'pg-action pg-save pg-primary'),
                    pg.button('导出 YAML 私密备份',downloadBackup,'pg-action pg-download'),
                    pg.button('校验网关与核心配置',function(){return pg.call('validate').then(function(){pg.notice('只读校验通过；未应用配置或改变系统接管。');});},'pg-action pg-check')
                ])]),
            pg.section('节点凭据',null,[credentialField,E('div',{'class':'pg-actions'},[pg.button('保存凭据',saveSecrets,'pg-action pg-save pg-primary'),credentials])]),
            pg.section('订阅','仅针对当前运行版本，不提交编辑区草稿。',[E('div',{'class':'pg-toolbar'},[
                pg.button('读取订阅状态',readSubscription,'pg-action pg-check'),pg.button('刷新订阅节点',refreshSubscription,'pg-action pg-refresh pg-primary')]),subscription])
        ]);
    },handleSaveApply:null,handleSave:null,handleReset:null
});
