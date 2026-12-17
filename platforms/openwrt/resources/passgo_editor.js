'use strict';
'require baseclass';
'require passgo as pg';
function request(action){return pg.profile(action);}
var editorId=0;
return baseclass.extend({
    load:function(){return request({type:'inspect'});},
    render:function(data,visibleGroup){
        var profile=data.profile, inputs={},prefix='pg-editor-'+(++editorId)+'-', output=E('div'), message=E('p',{'class':'pg-status-note',role:'status'}), history=E('div',{'class':'pg-actions'});
        var count=E('span',{'class':'pg-count',role:'status'});
        var pending=false, filter=E('input',{type:'search',placeholder:'搜索字段、节点或分组','aria-label':'搜索配置字段'}), sections=[];
        function search(){
            var term=filter.value.trim().toLowerCase(), total=0;
            sections.forEach(function(s){
                var visible=0;
                s.items.forEach(function(item){
                    item.row.hidden=!!term && !item.text.includes(term);
                    if(!item.row.hidden)visible++;
                });
                s.count.textContent=String(visible);
                s.panel.hidden=!visible || !!visibleGroup && !visibleGroup(s.name);
                if(!s.panel.hidden)total+=visible;
                if(term && visible){
                    if(s.beforeSearch==null)s.beforeSearch=s.panel.open;
                    s.panel.open=true;
                } else if(!term && s.beforeSearch!=null){s.panel.open=s.beforeSearch;s.beforeSearch=null;}
            });
            count.textContent=total?'显示 '+total+' / '+profile.fields.length+' 个字段':'无匹配字段';
        }
        filter.oninput=search;
        function valueOf(f){var input=inputs[f.key];return input?f.boolean?String(input.checked):input.value:f.value;}
        function capture(){var values={};profile.fields.forEach(function(f){values[f.key]=valueOf(f);});return JSON.stringify(values);}
        function draw(next){
            profile=next;message.textContent='';inputs={};output.replaceChildren();
            var groups=new Map();sections=[];(profile.fields || []).forEach(function(f){
                if(visibleGroup && !visibleGroup(f.group))return;
                if(!groups.has(f.group)){
                    var badge=E('span',{'class':'pg-count'});
                    var panel=E('details',{'class':'pg-fold'},[E('summary',{},[f.group,badge])]),section={name:f.group,panel:panel,items:[],count:badge};
                    panel.open=visibleGroup?visibleGroup(f.group):!groups.size;
                    groups.set(f.group,section);sections.push(section);output.appendChild(panel);
                }
                var control=f.boolean?E('input',{type:'checkbox',checked:f.value==='true'?'':null}):E('input',{type:f.input==='number'?'number':'text',value:f.value,maxlength:8192,'class':'cbi-input-text'});
                if(f.input==='lines')control=E('textarea',{rows:4,maxlength:8192},[f.value]);
                control.id=prefix+f.key;inputs[f.key]=control;
                var row=pg.setting(f.label,control,f.hint), group=groups.get(f.group);
                group.items.push({row:row,text:[f.group,f.label,f.key].join(' ').toLowerCase()});
                group.panel.appendChild(row);
            });
            search();
        }
        async function restore(revision){
            if(pending)return;
            pending=true;
            var before=capture(), committed=false;
            try {
                var info=(await request({type:'restore',revision:revision})).explanation;
                if(info.valid===false){message.textContent=info.impact.note;return;}
                if(capture()!==before || profile.revision!==info.revision){message.textContent='草稿或文件已变化，未恢复。请核对后重新预览。';return;}
                if(!window.confirm(info.impact.note+'\n凭据不随历史恢复。确认用历史版本替换文件和当前草稿？'))return;
                await request({type:'restore',revision:revision,expected_revision:info.revision});
                committed=true;
                var result=await request({type:'inspect'});
                if(capture()!==before){message.textContent='历史已恢复；保留新草稿，请只读核对差异。';return;}
                draw(result.profile);message.textContent='历史配置已恢复，下次启动生效。';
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
        var toggle=pg.button('展开 / 折叠',function(){
            var open=sections.some(s=>!s.panel.hidden && !s.panel.open);
            sections.forEach(s=>{if(!s.panel.hidden)s.panel.open=open;});
        },'pg-action pg-fold-all');
        return E('div',{'class':'pg-form'},[E('div',{'class':'pg-toolbar'},[filter,count,toggle]),message,output,E('div',{'class':'pg-actions'},[
            pg.button('保存配置',function(){
                if(pending)return;
                var submitted=capture();pending=true;
                var values={},removed=[];profile.fields.forEach(function(f){var value=valueOf(f);if(value!==f.value)values[f.key]=value;if(f.key.endsWith('.enabled') && f.value==='true' && values[f.key]==='false')removed.push(f.key.split('.')[0]);});
                if(removed.length && !window.confirm('停用将删除配置段 '+removed.join(', ')+'。确认？')){pending=false;return;}
                var action={type:'save',revision:profile.revision,values:values,confirm_remove:removed};
                return request(Object.assign({},action,{type:'preview'})).then(function(r){
                    if(capture()!==submitted){message.textContent='预览期间草稿已改变，保留当前字段和焦点；请重新预览。';return;}
                    var p=r.explanation,changes=p.changes.map(function(c){return c.label+': '+c.before+' → '+c.after;}).join('\n');
                    if(p.valid===false){message.textContent=p.impact;if(p.error_field && inputs[p.error_field]){filter.value='';search();var field=inputs[p.error_field];field.closest('details').open=true;field.focus();field.setAttribute('aria-invalid','true');}return;}
                    if(!window.confirm('来源：当前本地配置 + 字段草稿\n'+p.impact+'\n'+changes))return;
                    return request(action).then(function(saved){
                        if(capture()===submitted){draw(saved.profile);message.textContent=saved.notice || '文件已保存；核心尚未应用；系统接管须另行确认。下次启动生效。';}
                        else message.textContent='文件已保存；提交期间的新草稿和焦点已保留。请只读核对差异后重新读取，勿重复覆盖。';
                    });
                }).finally(function(){pending=false;});
            },'pg-action pg-save pg-primary'),pg.button('只读核对，保留草稿',function(){if(pending)return;pending=true;return request({type:'verify',revision:profile.revision}).then(function(r){message.textContent=r.explanation.note;}).finally(function(){pending=false;});},'pg-action pg-check'),pg.button('重新读取',function(){
                if(pending || !window.confirm('放弃当前草稿并读取已保存配置？'))return;
                var before=capture();pending=true;
                return request({type:'inspect'}).then(function(r){if(capture()===before)draw(r.profile);else message.textContent='读取期间草稿已改变，保留字段和焦点；可只读核对。';}).finally(function(){pending=false;});
            },'pg-action pg-refresh'),pg.button('配置历史',function(){if(!pending)return showHistory();},'pg-action pg-history')]),history]);
    }
});
