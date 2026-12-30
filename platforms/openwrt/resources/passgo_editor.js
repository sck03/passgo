'use strict';
'require baseclass';
'require passgo as pg';
function request(action){return pg.profile(action);}
var labels={
    'dns.cache_capacity':'DNS 缓存容量（条）','dns.direct_resolver':'直连 DNS','dns.proxy_resolver':'代理 DNS',
    'dns.real_ip_domains':'Fake-IP 过滤域名','dns.real_ip_suffixes':'Fake-IP 过滤域名后缀',
    'dns.fake_ip_store':'Fake-IP 缓存文件','dns.fake_ip':'启用 Fake-IP','tun.name':'TUN 接口名称',
    'tun.dns_hijack':'启用 DNS 接管'
};
var hints={
    'dns.cache_capacity':'缓存成功解析的 DNS 结果，减少重复查询。0 表示关闭，最多 512 条；按 DNS 有效期过期。',
    'dns.real_ip_domains':'每行一个完整域名。这些域名返回真实 IP，不使用 Fake-IP。',
    'dns.real_ip_suffixes':'每行一个域名后缀，例如 lan、local；该后缀及其子域名返回真实 IP。',
    'dns.fake_ip_store':'推荐开启。完整配置模板默认保存映射，重启后继续使用；关闭后终端可能需要重新解析域名。',
    'nodes.name':'节点名称','nodes.host':'服务器地址','nodes.port':'服务器端口',
    'nodes.server_name':'TLS 域名','nodes.bootstrap_resolver':'引导 DNS','nodes.token_env':'凭据标识',
    'nodes.ca_file':'服务器公开证书文件','nodes.ca_pem':'服务器公开证书（自签时）'
};
function displayFields(fields) {
    var result=[],parts=new Map();
    fields.forEach(function(f){
        var match=/^(dns\.real_ip_(?:domains|suffixes))(?:\.(\d+))?$/.exec(f.key);
        if(!match){result.push(f);return;}
        if(!parts.has(match[1])){
            var logical=Object.assign({},f,{key:match[1],label:labels[match[1]],parts:[]});
            parts.set(match[1],logical);result.push(logical);
        }
        parts.get(match[1]).parts.push(f);
    });
    return result;
}
function splitLines(value, count) {
    var chunks=[''],encode=new TextEncoder();
    value.split(/\r?\n/).forEach(function(line){
        var current=chunks[chunks.length-1];
        if(current && encode.encode(current+'\n'+line).length>4096){chunks.push('');current='';}
        chunks[chunks.length-1]=current?current+'\n'+line:line;
    });
    if(chunks.length>count)throw new Error('列表过长，请分批添加并保存；当前内容已保留。');
    while(chunks.length<count)chunks.push('');
    return chunks;
}
var editorId=0;
return baseclass.extend({
    load:function(){return request({type:'inspect'});},
    render:function(data,visibleSection,options){
        options=options || {};
        var profile=data.profile, inputs={},prefix='pg-editor-'+(++editorId)+'-', output=E('div'), message=E('p',{'class':'pg-status-note',role:'status'}), history=E('div',{'class':'pg-actions'});
        var draft={},selected=null,nodeTable=E('div');
        var gate=options.gate || pg.writeGate(), byKey=new Map();
        var pending=false, sections=[];
        var sourceKeys=['updates.source_url','updates.sites_url','updates.ip_url','updates.sites_sha256','updates.ip_sha256','updates.verify_sha256'];
        var sourceMode=pg.select([['official','官方默认地址更新'],['custom','自定义地址更新']],
            profile.fields.some(f=>sourceKeys.slice(0,3).includes(f.key) && f.value)?'custom':'official');
        sourceMode.setAttribute('aria-label','数据集更新来源');
        var customSources={};
        function sources(){
            if(!options.datasets)return;
            sections.forEach(function(s){s.items.forEach(function(item){
                if(sourceKeys.includes(item.key))item.row.hidden=sourceMode.value==='official';
            });});
        }
        sourceMode.onchange=function(){
            sourceKeys.forEach(function(key){
                var input=inputs[key];if(!input)return;
                if(sourceMode.value==='official'){
                    customSources[key]=valueOf(byKey.get(key));
                    if(input.type==='checkbox')input.checked=false;else input.value='';
                } else if(customSources[key]!=null){
                    if(input.type==='checkbox')input.checked=customSources[key]==='true';else input.value=customSources[key];
                }
            });sources();
        };
        function visibility(){
            sections.forEach(function(s){
                s.panel.hidden=!s.items.length || !!visibleSection && !visibleSection(s.name);
            });
            sources();
        }
        function valueOf(f){var input=inputs[f.key];return input?f.boolean?String(input.checked):input.value:(draft[f.key] ?? f.value);}
        function capture(){var values={};profile.fields.forEach(function(f){var value=valueOf(f);if(value!==f.value)values[f.key]=value;});return JSON.stringify(values);}
        function dirty(){return profile.fields.some(f=>valueOf(f)!==f.value);}
        function accept(next){
            draft={};draw(next);
            options.saved?.(next,form);
        }
        function localField(f){
            return f && !f.sensitive && f.key!=='tun.wintun_dll' && (!visibleSection || visibleSection(f.section));
        }
        async function disk(action){
            if(pending)return;
            var before=capture(), values=JSON.parse(before);
            pending=true;
            try {
                if(action==='read_draft'){
                    var saved=(await request({type:action})).explanation;
                    if(saved?.state!=='available'){message.textContent='暂无可恢复的配置草稿。';return;}
                    if(saved.stale || saved.revision!==profile.revision){message.textContent='草稿版本已过期，请核对当前配置。';return;}
                    if(before!==capture() || dirty()){message.textContent='当前有未保存的编辑，请先处理后恢复草稿。';return;}
                    var entries=Object.entries(saved.values || {}).filter(([key])=>localField(byKey.get(key)));
                    if(!entries.length){message.textContent='草稿中没有本组字段。';return;}
                    draft=Object.fromEntries(entries);
                    if(options.nodes)selected=Number(entries[0][0].split('.')[1]);
                    if(options.datasets && sourceKeys.some(key=>draft[key]))sourceMode.value='custom';
                    draw(profile);message.textContent='已恢复本组字段，请检查后保存。';
                    return;
                }
                var save=action==='save_draft';
                if(save){
                    Object.keys(values).forEach(key=>{if(!localField(byKey.get(key)))delete values[key];});
                    if(!Object.keys(values).length){message.textContent='没有可暂存的非敏感改动。';return;}
                }
                if(!window.confirm(save?'仅暂存本组非敏感改动，将替换设备上已有的配置草稿。继续？':'清除设备上的配置草稿？当前输入和规则草稿保持不变。'))return;
                var response=await request(save?{type:action,revision:profile.revision,values:values}:{type:action});
                if(response.outcome!==(save?'draft_saved':'draft_cleared'))throw new Error('未取得草稿回执。');
                message.textContent=save?'本组非敏感改动已暂存，未应用。':'配置草稿已清除。';
                if(before!==capture())message.textContent+=' 之后的输入仍在编辑中。';
            } finally {pending=false;}
        }
        async function certificate(node,file){
            if(pending || gate.blocked())return;
            if(dirty()){message.textContent='请先处理节点改动，再更换证书。';return;}
            var revision=profile.revision,action={type:'clear_ca',node:node,revision:revision};
            var note='清除节点 '+node+' 的自定义 CA，改用系统信任链？';
            pending=true;
            try {
                if(file){
                    if(!file.size || file.size>16384)throw new Error('公开证书大小须为 1 B 至 16 KiB。');
                    var bytes=new Uint8Array(await file.arrayBuffer());
                    var hex=Array.from(bytes,n=>n.toString(16).padStart(2,'0')).join('');
                    var hash=(await request({type:'preview_ca',certificate:hex})).explanation?.sha256;
                    if(!/^[a-f0-9]{64}$/.test(hash || ''))throw new Error('证书摘要无效。');
                    action.type='import_ca';action.certificate=hex;
                    note='为节点 '+node+' 导入自定义 CA？请核对文件 SHA-256：\n'+hash;
                }
                if(gate.blocked() || dirty() || profile.revision!==revision){message.textContent='节点或接管状态已改变，未提交证书。';return;}
                if(!window.confirm(note))return;
                var saved=await request(action);
                if(dirty()){message.textContent='证书操作已确认；保留新编辑，请核对后重新加载。';return;}
                accept(saved.profile);message.textContent='证书配置已保存，下次启动生效。';
            } finally {pending=false;}
        }
        function certificateFields(){
            var node=byKey.get('nodes.'+selected+'.name')?.value;
            if(!node)return;
            var file=E('input',{type:'file',accept:'.pem,.crt,.cer,.der','aria-label':'节点公开证书'});
            output.appendChild(E('details',{'class':'pg-fold'},[
                E('summary',{},'节点证书'),pg.setting('选择公开证书',file,'仅 PEM 或 DER，最大 16 KiB。请通过可信渠道核对文件摘要。'),
                E('div',{'class':'pg-actions'},[
                    gate.button('导入证书',function(){if(!file.files?.[0])throw new Error('请选择证书。');return certificate(node,file.files[0]);}),
                    gate.button('清除证书',()=>certificate(node),'cbi-button-remove')
                ])
            ]));
        }
        function editNode(index){draft=JSON.parse(capture());selected=index;draw(profile);}
        function nodes(){
            if(!options.nodes)return;
            nodeTable.replaceChildren();
            var names=profile.fields.filter(f=>/^nodes\.\d+\.name$/.test(f.key));
            var current=names.filter(f=>f.value),blank=names.find(f=>!f.value);
            var rows=current.map(function(f,index){
                var number=Number(f.key.split('.')[1]),key='nodes.'+number+'.';
                function saved(name){return byKey.get(key+name)?.value || '';}
                var credential=options.credentials?.find(n=>n.index===number);
                return [f.value,saved('host'),saved('port'),credential?.credential_configured===true?'已配置':credential?.credential_configured===false?'待配置':'状态未知',
                    E('div',{'class':'pg-row-actions'},[
                        pg.button('编辑',()=>editNode(number),'cbi-button cbi-button-edit'),
                        gate.button('删除',function(){
                            draft=JSON.parse(capture());draft[key+'remove']='true';return save();
                        },'cbi-button cbi-button-remove',()=>current.length>1)
                    ])];
            });
            nodeTable.appendChild(pg.grid('节点列表',['名称','服务器地址','端口','认证信息','操作'],rows));
            nodeTable.appendChild(E('div',{'class':'pg-actions'},[
                pg.button('添加节点',()=>editNode(Number(blank.key.split('.')[1])),'cbi-button cbi-button-add',()=>!!blank),
                pg.button('关闭编辑',function(){draft=JSON.parse(capture());selected=null;draw(profile);},'cbi-button cbi-button-neutral',()=>selected!==null)
            ]));
        }
        function draw(next){
            profile=next;message.textContent='';inputs={};output.replaceChildren();
            byKey=new Map(profile.fields.map(f=>[f.key,f]));
            nodes();
            var groups=new Map();sections=[];
            var fields=displayFields(profile.fields || []);
            if(options.sectionOrder){
                var rank=new Map(options.sectionOrder.map((section,index)=>[section,index]));
                fields.sort((a,b)=>(rank.get(a.section) ?? rank.size)-(rank.get(b.section) ?? rank.size));
            }
            fields.forEach(function(f){
                if(visibleSection && !visibleSection(f.section))return;
                if(f.key==='tun.wintun_dll')return;
                if(options.nodes && /^nodes\./.test(f.key)){
                    if(Number(f.key.split('.')[1])!==selected || /\.(remove|move_to)$/.test(f.key))return;
                }
                var advanced=options.advancedSections?.includes(f.section) || options.nodes && (
                    ['bootstrap_resolver','server_name','token_env','ca_file','ca_pem'].includes(f.key.split('.').at(-1)) || /^nodes\.\d+\.protocol_ports\./.test(f.key));
                var groupName=advanced?f.group+' · 高级设置':f.group;
                if(!groups.has(groupName)){
                    var title=f.group==='DNS 例外'?'Fake-IP 设置':f.group;
                    if(options.nodes)title=advanced?'高级设置':'编辑节点';
                    var panel=E('details',{'class':'pg-fold'},[E('summary',{},[title])]),section={name:f.section,panel:panel,items:[]};
                    panel.open=!advanced && (visibleSection?visibleSection(f.section):!groups.size);
                    groups.set(groupName,section);sections.push(section);output.appendChild(panel);
                }
                var value=f.parts?f.parts.map(valueOf).filter(Boolean).join('\n'):valueOf(f);
                var control=f.boolean?E('input',{type:'checkbox',checked:value==='true'?'':null}):E('input',{type:f.input==='number'?'number':f.input==='password'?'password':'text',value:value,maxlength:8192,'class':'cbi-input-text',autocomplete:f.input==='password'?'new-password':null});
                if(f.input==='lines')control=E('textarea',{rows:4,maxlength:f.parts?f.parts.length*8192:8192},[value]);
                if(f.choices?.length)control=pg.select(f.choices.map(choice=>[choice,choice]),value);
                if(f.key==='dns.cache_capacity'){
                    var choices=[['0','关闭'],['256','开启（推荐）']];
                    if(!['0','256'].includes(value))choices.push([value,'开启（当前 '+value+' 项）']);
                    control=pg.select(choices,value);
                }
                if(f.key==='dns.fake_ip_store')control=E('input',{type:'checkbox',checked:value?'':null});
                var rangeInput,rangeChoice;
                if(f.key==='dns.fake_ip_range'){
                    rangeInput=E('input',{type:'text',value:value || '198.18.0.0/15','aria-label':'自定义 Fake-IP IPv4 范围',placeholder:'198.18.0.0/16'});
                    rangeChoice=pg.select([['198.18.0.0/15','默认范围（推荐）'],['198.18.0.0/16','198.18.0.0/16'],['custom','自定义范围']],
                        ['198.18.0.0/15','198.18.0.0/16'].includes(rangeInput.value)?rangeInput.value:'custom');
                    rangeChoice.setAttribute('aria-label','Fake-IP 范围选择');
                    rangeChoice.onchange=function(){rangeInput.hidden=rangeChoice.value!=='custom';};rangeChoice.onchange();
                    control=E('div',{'class':'pg-inline-controls'},[rangeChoice,rangeInput]);
                }
                control.id=prefix+f.key;inputs[f.key]=control;
                if(rangeInput){let input=rangeInput,choice=rangeChoice;inputs[f.key]={dom:input,get value(){return choice.value==='custom'?input.value:choice.value;}};}
                if(f.key==='dns.fake_ip_store'){
                    let toggle=control,location=value || 'fakeip.db';
                    inputs[f.key]={dom:toggle,get value(){return toggle.checked?location:'';}};
                }
                if(f.parts)f.parts.forEach(function(part,index){
                    inputs[part.key]={dom:control,get value(){return splitLines(control.value,f.parts.length)[index];}};
                });
                var label=labels[f.key] || f.label.replace(/ · \d+$/,'');
                if(f.key==='dns.fake_ip_store')label='保存 Fake-IP 缓存';
                if(f.key==='dns.cache_capacity')label='DNS 缓存';
                if(options.nodes)label=hints['nodes.'+f.key.split('.').at(-1)] || label;
                var help=hints[f.key] || f.hint || (options.nodes && ['ca_pem','ca_file','token_env'].includes(f.key.split('.').at(-1))?'高级配置；一般通过订阅自动设置。':null);
                var row=pg.setting(label,control,help), group=groups.get(groupName);
                group.items.push({row:row,key:f.key});
                group.panel.appendChild(row);
            });
            if(options.nodes)certificateFields();
            if(options.cacheRows){
                for(const [groupName,rows] of Object.entries(options.cacheRows)){
                    var group=groups.get(groupName);
                    if(group)rows().forEach(row=>group.panel.appendChild(row));
                }
            }
            visibility();
        }
        async function restore(revision){
            if(pending)return;
            pending=true;
            var before=capture(), committed=false;
            try {
                var info=(await request({type:'restore',revision:revision})).explanation;
                if(info.valid===false){message.textContent=info.impact.note;return;}
                if(capture()!==before || profile.revision!==info.revision){message.textContent='草稿或文件已变化，未恢复。请核对后重新预览。';return;}
                if(!window.confirm(info.impact.note+'\n配置内认证信息会恢复，独立凭据库保持当前内容。确认替换文件和当前草稿？'))return;
                await request({type:'restore',revision:revision,expected_revision:info.revision});
                committed=true;
                var result=await request({type:'inspect'});
                if(capture()!==before){message.textContent='历史已恢复；保留新草稿，请只读核对差异。';return;}
                accept(result.profile);message.textContent='历史配置已恢复，下次启动生效。';
            } catch(error){
                if(committed)message.textContent='历史已恢复，但回读失败。请只读核对，勿重复恢复。';
                else throw error;
            } finally {pending=false;}
        }
        function showHistory(){return request({type:'history'}).then(function(r){
            while(history.firstChild)history.removeChild(history.firstChild);
            (r.explanation || []).forEach(item=>history.appendChild(pg.button('预览历史 '+item.revision.slice(0,12),()=>restore(item.revision))));
            if(!history.firstChild)message.textContent='暂无配置历史。';
        });}
        draw(profile);
        function save(){
                if(pending)return;
                var submitted=capture();pending=true;
            var values=JSON.parse(submitted),removed=profile.fields.filter(f=>f.removable && f.value==='true' && values[f.key]==='false').map(f=>f.section);
            if(!Object.keys(values).length){pending=false;message.textContent='配置没有改动。';return;}
                if(removed.length && !window.confirm('停用将删除配置段 '+removed.join(', ')+'。确认？')){pending=false;return;}
                var action={type:'save',revision:profile.revision,values:values,confirm_remove:removed};
                return request(Object.assign({},action,{type:'preview'})).then(function(r){
                    if(capture()!==submitted){message.textContent='预览期间草稿已改变，保留当前字段和焦点；请重新预览。';return;}
                    var p=r.explanation,changes=p.changes.map(function(c){return c.label+': '+c.before+' → '+c.after;}).join('\n');
                    if(p.valid===false){message.textContent=p.impact;if(p.error_field && inputs[p.error_field]){var field=inputs[p.error_field].dom || inputs[p.error_field];field.closest('.pg-setting-row').hidden=false;field.closest('details').open=true;field.focus();field.setAttribute('aria-invalid','true');}return;}
                    if(!window.confirm('来源：当前本地配置 + 字段草稿\n'+p.impact+'\n'+changes))return;
                    return request(action).then(function(saved){
                        if(capture()===submitted){accept(saved.profile);message.textContent=saved.notice || '配置已保存，下次启动生效。';}
                        else message.textContent='文件已保存；提交期间的新草稿和焦点已保留。请只读核对差异后重新读取，勿重复覆盖。';
                    });
                }).finally(function(){pending=false;});
            }
        var saveButton=gate.button('保存配置',save,'cbi-button cbi-button-save pg-primary');
        var form=E('div',{'class':'pg-form'},[message,options.datasets?pg.setting('更新来源',sourceMode):'',nodeTable,output,E('div',{'class':'pg-actions'},[
            saveButton,...(options.actions || []),pg.button('检查配置',function(){if(pending)return;pending=true;return request({type:'verify',revision:profile.revision}).then(function(r){message.textContent=r.explanation.note;}).finally(function(){pending=false;});},'cbi-button cbi-button-apply'),pg.button('重置',function(){
                if(pending || !window.confirm('放弃当前草稿并读取已保存配置？'))return;
                var before=capture();pending=true;
                return request({type:'inspect'}).then(function(r){if(capture()===before){draft={};draw(r.profile);}else message.textContent='读取期间草稿已改变，保留字段和焦点；可只读核对。';}).finally(function(){pending=false;});
        },'cbi-button cbi-button-reset'),pg.button('配置备份',function(){if(!pending)return showHistory();},'cbi-button cbi-button-neutral')]),history,
            E('details',{'class':'pg-fold'},[E('summary',{},'配置草稿'),E('div',{'class':'pg-actions'},[
                pg.button('暂存本组',()=>disk('save_draft')),pg.button('恢复本组',()=>disk('read_draft')),
                pg.button('清除配置草稿',()=>disk('clear_draft'),'cbi-button-remove')
            ])])]);
        form.pgDirty=dirty;
        form.pgRefresh=function(next){if(!pending && !dirty())draw(next);else message.textContent='其他分组已更新文件，当前草稿保留，请核对版本。';};
        form.pgRevision=function(){return profile.revision;};
        return form;
    }
});
