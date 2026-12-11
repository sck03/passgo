'use strict';
'require view';
'require ui';
'require passgo as pg';
return view.extend({
    load:function(){
        var profile=pg.profile({type:'export'}).then(function(result){
            var value=result.explanation;
            if(!value || typeof value.text!=='string')throw new Error('YAML 导出无效');
            return {text:value.text,format:'yaml'};
        }).catch(function(){return pg.call('profile').then(function(result){return {text:result.text || '',format:'raw'};});});
        return Promise.all([profile,pg.status()]).then(function(values){values[0].core=values[1].core;return values[0];});
    },
    render:function(data){
        var profile=E('textarea',{'class':'cbi-input-textarea pg-control pg-code-editor',rows:24,spellcheck:'false',autocomplete:'off','aria-label':'PassGo YAML 或 TOML 配置'},data.text || '');
        var secrets=E('textarea',{'class':'cbi-input-textarea pg-control',rows:3,autocomplete:'off',spellcheck:'false','aria-label':'PassGo 节点凭据','placeholder':'{"PASSGO_NODE_TOKEN":"64 位十六进制令牌"}'});
        var formatText=data.format==='yaml'?'当前编辑区：YAML（推荐；由核心从已保存配置生成）。':data.format==='toml'?'当前编辑区：TOML（兼容格式；核心会统一校验）。':data.text?'当前无法生成 YAML 视图，已显示设备配置文件原文；请先修复格式并通过核心预览。':'尚未读取到配置文件；请选择 YAML/TOML 文件或粘贴配置后预览。';
        var formatStatus=E('p',{'class':'pg-status-note','role':'status','aria-live':'polite'},formatText);
        var upload=E('input',{type:'file',accept:'.yaml,.yml,.toml','class':'pg-control','change':function(e){
            var f=e.target.files[0];if(!f)return;
            if(f.size>1048576){ui.addNotification(null,E('p',{},'配置不得超过 1 MiB'),'error');return;}
            var format=/\.toml$/i.test(f.name)?'TOML':'YAML';
            return f.text().then(function(text){profile.value=text;formatStatus.textContent='已载入 '+format+' 文件；格式与规则由核心统一识别、校验。';});
        }});
        upload.id='pg-profile-upload';
        var uploadField=pg.field('导入配置文件',upload,'支持 YAML、YML、TOML；最多 1 MiB。上传暂存 5 分钟，过期后需重新预览。',true);
        secrets.id='pg-profile-secrets';
        var profileField=pg.field('配置内容',profile,'默认展示 YAML；也可粘贴或上传 TOML。核心将两种格式转换到同一配置模型，设备仍按 OpenWrt 的 client.toml 路径保存；格式不会改变转发性能。规则语法与字段以 PassGo 文档为准，不等于完整兼容 Mihomo 配置。',true);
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
            var candidate=profile.value;
            var staged=await pg.stageImport(candidate),p=staged.preview;
            try {
                if(p.valid===false){pg.notice(p.impact.note);return;}
                if(!window.confirm('将替换完整配置：节点 '+p.nodes.length+'，路由规则 '+p.rules+'，DNS 规则 '+p.dns_rules+'。\n'+p.impact.note+'\nSHA-256：'+p.candidate_sha256+'\n凭据和证书须单独准备。确认保存？')) return;
                var result=await pg.profile({type:'commit_import',upload:staged.upload,revision:p.revision,candidate:p.candidate_sha256});
                pg.notice(result.notice || '文件已保存；核心尚未应用，下次启动生效；系统接管须另行确认。');
            } finally { await pg.profile({type:'abort_import',upload:staged.upload}).catch(function(){}); }
        }

        return pg.page('核心配置','以核心校验结果为准；保存配置不会自动启动服务或改变系统接管。',[
            pg.section('配置文件','推荐 YAML；兼容 YAML、YML 和 TOML。上传后先由核心完整解析和预览，确认后才替换本地配置。',[formatStatus,uploadField,profileField,
                E('div',{'class':'pg-actions'},[
                    pg.button('导出 YAML 私密备份',downloadBackup),
                    pg.button('预览并保存配置',saveProfile),
                    pg.button('校验网关与核心配置',function(){return pg.call('validate').then(function(){pg.notice('只读校验通过；未应用配置或改变系统接管。');});})
                ])]),
            pg.section('节点凭据','凭据与可编辑配置分开保存，便于备份配置时不带出令牌。',[credentialField,pg.button('保存凭据',function(){return pg.call('credentials',[secrets.value],['text']).then(function(){secrets.value='';pg.notice('凭据文件已保存；核心尚未应用，下次启动读取。');});})]),
            pg.section('订阅','只更新配置中已明确声明的订阅来源；是否应用仍需按核心状态确认。',pg.button('刷新订阅节点',function(){return pg.mutate('update_subscription',[],[],data.core).then(function(next){data.core=next;ui.addNotification(null,E('p',{},'更新已提交，请在运行概览查看结果。'));});}))
        ]);
    },handleSaveApply:null,handleSave:null,handleReset:null
});
