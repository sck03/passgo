'use strict';
'require view';
'require ui';
'require passgo as pg';
function request(action){return pg.profile(action);}
return view.extend({
    load:function(){return request({type:'inspect'});},
    render:function(data){
        var profile=data.profile, inputs={}, output=E('div'), message=E('p',{'role':'status','aria-live':'polite','aria-atomic':'true'}), history=E('div');
        var pending=false;
        function capture(){var values={};profile.fields.forEach(function(f){values[f.key]=f.boolean?String(inputs[f.key].checked):inputs[f.key].value;});return JSON.stringify(values);}
        function draw(next){
            profile=next;message.textContent='字段 1–'+next.fields.length+' / '+next.total+'，完整分页已读取。';inputs={};while(output.firstChild)output.removeChild(output.firstChild);
            var groups={};(profile.fields || []).forEach(function(f){
                if(!groups[f.group]){groups[f.group]=E('details',{},[E('summary',{},f.group)]);output.appendChild(groups[f.group]);}
                var control=f.boolean?E('input',{type:'checkbox',checked:f.value==='true'?'':null}):E('input',{type:'text',value:f.value,maxlength:8192,'class':'cbi-input-text'});
                if(f.input==='lines')control=E('textarea',{rows:4,maxlength:8192},f.value);
                control.id='pg-field-'+f.key;inputs[f.key]=control;
                groups[f.group].appendChild(E('div',{'class':'cbi-value'},[E('label',{for:control.id,'class':'cbi-value-title'},f.label),E('div',{'class':'cbi-value-field'},[control,E('small',{},f.hint || '')])]));
            });
        }
        function showHistory(){return request({type:'history'}).then(function(r){
            while(history.firstChild)history.removeChild(history.firstChild);
            (r.explanation || []).forEach(function(item){history.appendChild(pg.button('预览历史 '+item.revision.slice(0,12),function(){return request({type:'restore',revision:item.revision}).then(function(p){
                var info=p.explanation;if(info.valid===false){message.textContent=info.impact.note;return;}if(!window.confirm(info.impact.note+'\n凭据不随历史恢复。确认恢复？'))return;
                return request({type:'restore',revision:item.revision,expected_revision:info.revision}).then(function(){return request({type:'inspect'});}).then(function(r){draw(r.profile);message.textContent='历史配置已恢复，下次启动生效。';});
            });}));});
        });}
        draw(profile);
        return E('div',{},[E('h2',{},'节点与网络配置'),E('p',{},'停止后台核心后保存；节点、凭据引用、TLS 信任与测试 URL 由核心校验。最多保留八份私有历史，恢复不包含凭据。'),message,output,
            pg.button('保存配置',function(){
                if(pending)return;
                var submitted=capture();pending=true;
                var values={},removed=[];profile.fields.forEach(function(f){var value=f.boolean?String(inputs[f.key].checked):inputs[f.key].value;if(value!==f.value)values[f.key]=value;if(f.key.endsWith('.enabled') && f.value==='true' && values[f.key]==='false')removed.push(f.key.split('.')[0]);});
                if(removed.length && !window.confirm('停用将删除配置段 '+removed.join(', ')+'。确认？')){pending=false;return;}
                var action={type:'save',revision:profile.revision,values:values,confirm_remove:removed};
                return request(Object.assign({},action,{type:'preview'})).then(function(r){
                    if(capture()!==submitted){message.textContent='预览期间草稿已改变，保留当前字段和焦点；请重新预览。';return;}
                    var p=r.explanation,changes=p.changes.map(function(c){return c.label+': '+c.before+' → '+c.after;}).join('\n');
                    if(p.valid===false){message.textContent=p.impact;if(p.error_field && inputs[p.error_field]){var field=inputs[p.error_field];field.closest('details').open=true;field.focus();field.setAttribute('aria-invalid','true');}return;}
                    if(!window.confirm('来源：当前本地配置 + 字段草稿\n'+p.impact+'\n'+changes))return;
                    return request(action).then(function(saved){
                        if(capture()===submitted){draw(saved.profile);message.textContent=saved.notice || '文件已保存；核心尚未应用；系统接管须另行确认。下次启动生效。';}
                        else message.textContent='文件已保存；提交期间的新草稿和焦点已保留。请只读核对差异后重新读取，勿重复覆盖。';
                    });
                }).finally(function(){pending=false;});
            }),pg.button('只读核对，保留草稿',function(){if(pending)return;pending=true;return request({type:'verify',revision:profile.revision}).then(function(r){message.textContent=r.explanation.note;}).finally(function(){pending=false;});}),pg.button('重新读取',function(){
                if(pending || !window.confirm('放弃当前草稿并读取已保存配置？'))return;
                var before=capture();pending=true;
                return request({type:'inspect'}).then(function(r){if(capture()===before)draw(r.profile);else message.textContent='读取期间草稿已改变，保留字段和焦点；可只读核对。';}).finally(function(){pending=false;});
            }),pg.button('配置历史',function(){if(!pending)return showHistory();}),history]);
    },handleSaveApply:null,handleSave:null,handleReset:null
});
