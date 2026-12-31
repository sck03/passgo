'use strict';
'require view';
'require dom';
'require passgo as pg';

// Core owns the tree schema, tri-state semantics, validation and CAS transaction.
return view.extend({
    load: function() {return Promise.allSettled([pg.profile({type:'rules',kind:'route',offset:0}),pg.configuration(),pg.status()]).then(function(values){
        var result=values[0].status==='fulfilled'?values[0].value:{rules:null};result.options=values[1].status==='fulfilled'?values[1].value:{};
        result.identity=values[2].status==='fulfilled'?values[2].value.core?.resources?.capabilities?.process_identity:null;
        return result;
    });},
    render: function(data) {
        var root=E('div'), kind='route', page=data?.rules || null, draft=null, inputs={}, undo=[], redo=[], busy=false;
        var simple=false,simpleFields={},matcher,matchValue;
        var matchers=[['domain_suffix','域名及子域名'],['domain','完整域名'],['domain_keyword','域名关键词'],['ip_cidr','IP 网段'],['port','端口'],['rule_set','规则分类']];
        var nodeOptions=[['','自动选择']].concat((data?.options?.nodes || []).map(n=>[n.name,n.name]));
        var status=E('span',{'class':'pg-count',role:'status'}), result=E('div',{role:'status'});
        var host=E('input',{value:'example.invalid',maxlength:253}), previewType=pg.select(['tcp','udp','A','AAAA'].map(function(v){return[v,v];}),'tcp');
        var port=E('input',{type:'number',min:1,max:65535,value:'443','aria-label':'连接端口'});
        var portRow=pg.setting('连接端口',port,'1–65535');
        var locked=false,writes=[];
        var call=pg.profile;
        function work(fn) {
            if(busy)return Promise.resolve(); busy=true;
            var controls=Array.from(root.querySelectorAll('button,input,select,textarea')).map(function(c){var old=c.disabled;c.disabled=true;return[c,old];});
            var previous=status.textContent;
            status.textContent='处理中…';
            return Promise.resolve().then(fn).catch(function(e){status.textContent=e.message+(draft?'。草稿保留。':'');}).finally(function(){
                if(status.textContent==='处理中…')status.textContent=previous;
                busy=false;controls.forEach(function(c){c[0].disabled=c[1];});syncWrites();
            });
        }
        function syncWrites(){ writes.forEach(([control,disabled])=>{control.disabled=locked || !!disabled;}); }
        function button(label,fn,disabled,icon,write) {
            var control=E('button',{type:'button','class':'pg-action '+(icon || ''),title:label,'aria-label':label,
                disabled:disabled?'':null,click:function(){if(!write || !locked)return work(fn);}},icon?.includes('pg-icon-only')?[]:[label]);
            if(write)writes.push([control,disabled]);
            return control;
        }
        function present(rule,selection,edit){
            return call({type:'draft',kind:rule.kind,revision:rule.revision,index:rule.index,
                document:rule.document,selection:selection,edit:edit || null}).then(r=>r.rule);
        }
        async function saveDraft(){
            var current=simple ? await prepareSimple() : draft;
            var rule={kind:current.kind,index:current.index,document:current.document,selection:current.selection};
            var saved=await call({type:'save_rule_draft',revision:current.revision,rule:rule,values:simple?{}:readFields()});
            if(saved.outcome!=='draft_saved')throw new Error('未确认草稿已保存');
            status.textContent=saved.notice;
        }
        async function restoreDraft(){
            var saved=(await call({type:'read_rule_draft'})).explanation;
            if(saved?.state!=='available')throw new Error('没有可恢复的规则草稿（有效期 24 小时）。');
            if(saved.stale || !saved.rule)throw new Error('配置版本已改变，未覆盖当前表单。');
            var rule=await present({...saved.rule,revision:saved.revision},saved.rule.selection);
            if(!window.confirm('恢复到表单？不会自动保存配置或启动核心。'))return;
            if(kind!==rule.kind)page=null;
            kind=rule.kind;draft=rule;simple=false;undo=[];redo=[];draw();
            Object.entries(saved.values || {}).forEach(([key,value])=>{
                var input=inputs[key];if(!input)return;
                if(input.type==='checkbox')input.checked=value==='true';else input.value=value;
            });
            status.textContent='已恢复规则草稿，尚未提交。';
        }
        async function clearDraft(){
            if(!window.confirm('清除此配置的磁盘规则草稿？'))return;
            var reply=await call({type:'clear_rule_draft'});
            if(reply.outcome!=='draft_cleared')throw new Error('清理未确认');
            status.textContent=reply.notice;
        }
        function load(offset) { return call({type:'rules',kind:kind,offset:offset||0}).then(function(r){page=r.rules;draft=null;simple=false;undo=[];redo=[];draw();status.textContent='按顺序匹配，保存后下次启动生效。';}); }
        function readFields() {var values={};Object.keys(inputs).forEach(function(k){values[k]=inputs[k].type==='checkbox'?String(inputs[k].checked):inputs[k].value;});return values;}
        function fields(items) {
            inputs={};var ordinary=[],advanced=[];(items||[]).forEach(function(f){
                var input=f.boolean?E('input',{type:'checkbox',checked:f.value==='true'?'':null}):E('textarea',{rows:['lines','numbers'].includes(f.input)?3:1,maxlength:8192},[f.value]);
                var choices={action:[['proxy','代理'],['direct','直连'],['reject','拦截']],node:nodeOptions,
                    protocol:[['','自动选择']].concat((data.protocol_catalog || []).map(p=>[p.key,p.label])),
                    resolver:[['route','按规则'],['proxy','代理解析'],['direct','直连解析'],['reject','拒绝解析']],answer:[['','按默认设置'],['real-ip','真实 IP'],['fake-ip','Fake-IP']]};
                if(choices[f.key]){var values=choices[f.key].slice();if(f.value && !values.some(v=>v[0]===f.value))values.push([f.value,f.value]);input=pg.select(values,f.value);}
                else if(!f.boolean && !['lines','numbers'].includes(f.input))input=E('input',{type:f.input==='number'?'number':'text',value:f.value,maxlength:8192});
                input.id='pg-rule-'+f.key;inputs[f.key]=input;
                var label=({action:'处理方式',node:'指定节点',protocol:'代理协议',resolver:'DNS 解析方式',answer:'DNS 返回方式'})[f.key] || f.label;
                var common=(draft.selection.length?['domain','domain_suffix','ip_cidr','port','rule_set']:['name','action','node','resolver','answer']).includes(f.key);
                (common?ordinary:advanced).push(pg.setting(label,input,common?null:f.hint));
            });
            if(advanced.length)ordinary.push(E('details',{'class':'pg-fold'},[E('summary',{},'更多选项'),...advanced]));
            return ordinary;
        }
        function transform(edit,selection) {
            if(!draft)return Promise.reject(new Error('请选择规则'));
            var old=draft, current=draft, values=readFields(), changed={};
            old.fields.forEach(function(f){if(values[f.key]!==f.value)changed[f.key]=values[f.key];});
            function update(e,s){return present(current,s,e).then(r=>{current=r;});}
            var task=Object.keys(changed).length?update({type:'fields',values:changed},current.selection):Promise.resolve();
            return task.then(function(){if(edit||selection)return update(edit,selection||current.selection);}).then(function(){
                if(JSON.stringify(current.document)!==JSON.stringify(old.document)){if(undo.length===16)undo.shift();undo.push(JSON.stringify(old));redo=[];}
                draft=current;return current;
            });
        }
        function edit(action,selection){return transform(action,selection).then(function(){draw();status.textContent='草稿已更新，尚未保存。';});}
        function openRule(index){
            return call({type:'rule',kind:kind,index:index}).then(function(r){
                if(index!=null && r.rule.revision!==page.revision)throw new Error('列表已变化，请重新读取');
                draft=r.rule;undo=[];redo=[];status.textContent=index==null?'新建规则':'正在编辑第 '+(index+1)+' 条';
                var condition=draft.document.match;
                simple=kind==='route' && condition && Object.keys(condition).length===1 && matchers.some(v=>v[0]===Object.keys(condition)[0]);
                draw();
            });
        }
        function list(){
            var select=pg.select([['route','路由规则'],['dns','DNS 规则']],kind);
            select.setAttribute('aria-label','规则类型');
            select.onchange=function(){var value=select.value;return work(async function(){
                var old=kind;kind=value;
                try{await load();}catch(e){kind=select.value=old;throw e;}
            });};
            var content=[E('div',{'class':'pg-toolbar pg-rule-tools'},[select,status,
                button('重新读取',()=>load(),false,'pg-refresh'),button('新建规则',()=>openRule(null),false,'pg-plus'),button('恢复磁盘草稿',restoreDraft),button('清除磁盘草稿',clearDraft)])];
            if(!page)return content;
            if(!page.total)return content.concat(E('p',{'class':'pg-empty'},'暂无规则'));
            var rows=page.items.map(function(item){
                function move(delta){
                    return call({type:'move_rule',kind:kind,revision:page.revision,from:item.index,to:item.index+delta})
                        .then(()=>load(Math.floor((item.index+delta)/32)*32));
                }
                return [String(item.index+1),button(item.name,()=>openRule(item.index),false,'pg-link'),
                    E('div',{'class':'pg-row-tools'},[
                        button('上移',()=>move(-1),item.index===0,'pg-up pg-icon-only',true),
                        button('下移',()=>move(1),item.index+1>=page.total,'pg-down pg-icon-only',true),
                        button('删除',function(){
                            if(!window.confirm('删除第 '+(item.index+1)+' 条规则？'))return;
                            return call({type:'remove_rule',kind:kind,revision:page.revision,index:item.index})
                                .then(()=>load(page.items.length>1?page.offset:Math.max(0,page.offset-32)));
                        },false,'pg-trash pg-danger pg-icon-only',true)])];
            });
            content.push(pg.grid('有序规则',['顺序','规则名称','操作'],rows,'pg-rules'));
            content.push(E('div',{'class':'pg-actions pg-pager'},[
                button('上一页',()=>load(Math.max(0,page.offset-32)),page.offset===0,'pg-prev pg-icon-only'),
                E('span',{},(page.offset+1)+'–'+(page.offset+rows.length)+' / '+page.total+' 条'),
                button('下一页',()=>load(page.offset+32),page.offset+32>=page.total,'pg-next pg-icon-only')]));
            return content;
        }
        function editor(){
            if(simple)return simpleEditor();
            var branch=pg.select([['all','同时满足'],['any','满足其中一项'],['not','不满足']],'all');
            branch.setAttribute('aria-label','逻辑条件');
            var tree=E('div',{'class':'pg-tree'},draft.rows.map(function(row){
                var node=button(row.label,()=>edit(null,row.path),false,'pg-link');
                node.setAttribute('aria-pressed',String(JSON.stringify(row.path)===JSON.stringify(draft.selection)));
                return E('div',{style:'padding-inline-start:'+Math.min(40,row.depth*6)+'%'},node);
            }));
            var conditions=E('div',{},[E('h3',{},'条件树'),tree,E('div',{'class':'pg-row-tools'},[
                button('条件上移',()=>edit({type:'move',direction:-1}),false,'pg-up pg-icon-only'),
                button('条件下移',()=>edit({type:'move',direction:1}),false,'pg-down pg-icon-only'),
                button('复制条件',()=>edit({type:'copy'}),false,'pg-copy pg-icon-only'),
                button('删除条件',()=>edit({type:'remove'}),false,'pg-trash pg-danger pg-icon-only')]),
                E('div',{'class':'pg-actions'},[branch,button('添加',()=>edit({type:'add',branch:branch.value}),false,'pg-plus'),
                    button('包裹',()=>edit({type:'wrap',branch:branch.value}))])]);
            var form=E('div',{},[E('h3',{},'条件字段')].concat(fields(draft.fields),
                E('div',{'class':'pg-actions'},button('写入字段草稿',()=>edit(),false,'pg-check'))));
            return [E('div',{'class':'pg-toolbar'},[
                button('返回列表',function(){if(window.confirm('放弃未保存草稿并返回？'))return load(page?.offset);},false,'pg-back'),status,
                button('撤销',function(){redo.push(JSON.stringify(draft));draft=JSON.parse(undo.pop());draw();},!undo.length,'pg-undo pg-icon-only'),
                button('重做',function(){undo.push(JSON.stringify(draft));draft=JSON.parse(redo.pop());draw();},!redo.length,'pg-redo pg-icon-only'),
                button('保存磁盘草稿',saveDraft),button('保存规则',saveRule,false,'pg-save pg-primary',true)
            ]),E('div',{'class':'pg-rule-editor'},[conditions,form])];
        }
        async function prepareSimple(){
            var old=draft,values={};Object.keys(simpleFields).forEach(k=>values[k]=simpleFields[k].value);
            var current=await present(old,[],{type:'fields',values:values});
            var match={};matchers.forEach(v=>match[v[0]]=v[0]===matcher.value?matchValue.value:'');
            return present(current,['match'],{type:'fields',values:match});
        }
        function saveRule(){return (simple?prepareSimple():transform()).then(d=>call({type:'put_rule',kind:kind,revision:d.revision,index:d.index,document:d.document})).then(()=>load(page?.offset));}
        function simpleEditor(){
            simpleFields={};var rows=draft.fields.filter(f=>['name','action','node'].includes(f.key)).map(function(f){
                var choices=f.key==='action'?[['proxy','代理'],['direct','直连'],['reject','拦截']]:f.key==='node'?nodeOptions.slice():null;
                if(choices && f.value && !choices.some(v=>v[0]===f.value))choices.push([f.value,f.value]);
                var input=choices?pg.select(choices,f.value):E('input',{type:'text',value:f.value,maxlength:128});simpleFields[f.key]=input;
                return pg.setting(({name:'规则名称',action:'处理方式',node:'指定节点'})[f.key],input);
            });
            var key=Object.keys(draft.document.match)[0];matcher=pg.select(matchers,key);
            var value=draft.document.match[key];matchValue=E('textarea',{rows:4,maxlength:8192,'aria-label':'匹配内容'},Array.isArray(value)?value.join('\n'):String(value || ''));
            rows.push(pg.setting('匹配类型',matcher),pg.setting('匹配内容',matchValue,'每行一项；同类型的任意一项匹配即可。'));
            return [E('div',{'class':'pg-toolbar'},[button('返回列表',function(){if(window.confirm('放弃未保存的修改并返回列表？'))return load(page?.offset);},false,'pg-back'),status,
                button('保存磁盘草稿',saveDraft),button('保存规则',saveRule,false,'pg-save pg-primary',true)]),...rows,
                button('高级条件',async function(){var current=await prepareSimple();
                    draft=await present(current,[]);simple=false;draw();})];
        }
        function draw(){writes=[];dom.content(root,draft?editor():list());syncWrites();}
        var preview=pg.button('解释匹配结果',async function(){
            result.replaceChildren();
            var target=host.value.trim(),type=previewType.value,source=port.value,dns=['A','AAAA'].includes(type);
            if(!target)throw new Error('请填写域名或 IP');
            if(!dns && (!/^[0-9]{1,5}$/.test(source) || Number(source)<1 || Number(source)>65535))throw new Error('端口应为 1–65535');
            var r=await call({type:'explain',host:target,port:dns?53:Number(source),network:type==='udp'?'udp':'tcp',query_type:dns?type:null});
            if(host.value.trim()!==target || previewType.value!==type || port.value!==source)return;
            var p=r.explanation, rows=[['匹配目标',p.host],['命中规则',p.rule],['出站动作',p.action],['指定节点',p.node_pin ?? '自动'],['指定协议',p.protocol_pin ?? '自动']];
            if(p.dns)rows.push(['DNS 应答',p.dns.answer],['解析路径',p.dns.resolver]);
            result.replaceChildren(pg.table(rows),E('details',{'class':'pg-fold'},[
                E('summary',{},p.trace_truncated?'匹配路径（部分）':'匹配路径'),
                pg.grid('匹配路径',['条件','结果'],(p.trace || []).map(t=>[t.path,({yes:'匹配',no:'未匹配'})[t.result] || t.result])),
                E('small',{'class':'pg-help'},[p.note || ''])]));
        },'pg-action pg-search pg-primary');
        host.oninput=port.oninput=previewType.onchange=()=>{portRow.hidden=['A','AAAA'].includes(previewType.value);result.replaceChildren();};
        draw();if(!page)work(function(){return load();});
        return pg.page('规则管理',null,[
            pg.section('规则管理',null,[E('p',{'class':'pg-status-note'},'进程规则可编辑。'+(data?.identity || '当前核心的进程识别能力待确认。')),root]),
            pg.section('离线预览','仅匹配已保存配置，不查询 DNS，不连接实际出口。',[
                pg.setting('域名或 IP',host),portRow,pg.setting('匹配类型',[previewType,preview]),result])
        ],null,false,g=>{locked=pg.transition(g);syncWrites();});
    },handleSaveApply:null,handleSave:null,handleReset:null
});
