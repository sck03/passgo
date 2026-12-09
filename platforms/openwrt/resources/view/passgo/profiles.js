'use strict';
'require view';
'require ui';
'require passgo as pg';
return view.extend({
    load:function(){return Promise.all([pg.call('profile').catch(function(){return pg.profile({type:'export'}).then(function(r){return {text:r.explanation.text};});}),pg.status()]).then(function(v){v[0].core=v[1].core;return v[0];});},
    render:function(data){
        var profile=E('textarea',{'class':'cbi-input-textarea',rows:24,style:'width:100%;font-family:monospace',spellcheck:'false'},data.text || '');
        var secrets=E('textarea',{'class':'cbi-input-textarea',rows:3,style:'width:100%',autocomplete:'off',spellcheck:'false',placeholder:'{"PASSGO_NODE_TOKEN":"64 位十六进制令牌"}'});
        var upload=E('input',{type:'file',accept:'.yaml,.yml,.toml',change:function(e){var f=e.target.files[0];if(!f)return;if(f.size>1048576){ui.addNotification(null,E('p',{},'配置不得超过 1 MiB'),'error');return;}return f.text().then(function(t){profile.value=t;});}});
        return E('div',{},[E('h2',{},'核心配置'),E('p',{},'先停止服务，再保存凭据和导入 YAML / TOML。整份配置最多 1 MiB，分块上传后显示完整校验预览，确认才替换文件。上传保留五分钟，失效后重新预览。凭据只写入设备私有文件，不通过状态接口返回。'),
            pg.button('刷新订阅节点',function(){return pg.mutate('update_subscription',[],[],data.core).then(function(next){data.core=next;ui.addNotification(null,E('p',{},'更新已提交，请在状态页查看结果。'));});}),
            E('h3',{},'节点凭据'),secrets,pg.button('保存凭据',function(){return pg.call('credentials',[secrets.value],['text']).then(function(){secrets.value='';pg.notice('凭据文件已保存；核心尚未应用，下次启动读取。');});}),
            E('h3',{},'YAML / TOML 配置'),upload,profile,E('div',{'class':'cbi-page-actions'},[
                pg.button('导出私密配置备份',function(){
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
                }), ' ',
                pg.button('预览并保存配置',async function(){
                    var candidate=profile.value;
                    var staged=await pg.stageImport(candidate),p=staged.preview;
                    try {
                        if(p.valid===false){pg.notice(p.impact.note);return;}
                        if(!window.confirm('将替换完整配置：节点 '+p.nodes.length+'，路由规则 '+p.rules+'，DNS 规则 '+p.dns_rules+'。\n'+p.impact.note+'\nSHA-256：'+p.candidate_sha256+'\n凭据和证书须单独准备。确认保存？')) return;
                        var result=await pg.profile({type:'commit_import',upload:staged.upload,revision:p.revision,candidate:p.candidate_sha256});
                        pg.notice(result.notice || '文件已保存；核心尚未应用，下次启动生效；系统接管须另行确认。');
                    } finally { await pg.profile({type:'abort_import',upload:staged.upload}).catch(function(){}); }
                }), ' ',
                pg.button('校验网关与核心配置',function(){return pg.call('validate').then(function(){pg.notice('只读校验通过；未应用配置或改变系统接管。');});})]),
            E('p',{},'控制端点固定为 /var/run/passgo/control.sock；TUN 同时配置 IPv4、IPv6 和 DNS 接管。配置及证书路径均由核心验证。')]);
    },handleSaveApply:null,handleSave:null,handleReset:null
});
