'use strict';
'require view';
'require dom';
'require passgo as pg';

// Core owns the tree schema, tri-state semantics, validation and CAS transaction.
return view.extend({
    load: function() { return pg.profile({type:'rules',kind:'route',offset:0}).catch(function(){return null;}); },
    render: function(data) {
        var root=E('div'), kind='route', page=data?.rules || null, draft=null, inputs={}, undo=[], redo=[], busy=false;
        var status=E('span',{'class':'pg-count',role:'status'}), result=E('div',{role:'status'});
        var host=E('input',{value:'example.invalid',maxlength:253}), previewType=pg.select(['tcp','udp','A','AAAA'].map(function(v){return[v,v];}),'tcp');
        var call=pg.profile;
        function work(fn) {
            if(busy)return Promise.resolve(); busy=true;
            var controls=Array.from(root.querySelectorAll('button,input,select,textarea')).map(function(c){var old=c.disabled;c.disabled=true;return[c,old];});
            var previous=status.textContent;
            status.textContent='处理中…';
            return Promise.resolve().then(fn).catch(function(e){status.textContent=e.message+(draft?'。草稿保留。':'');}).finally(function(){
                if(status.textContent==='处理中…')status.textContent=previous;
                busy=false;controls.forEach(function(c){c[0].disabled=c[1];});
            });
        }
        function button(label,fn,disabled,icon) {
            return E('button',{type:'button','class':'pg-action '+(icon || ''),title:label,'aria-label':label,
                disabled:disabled?'':null,click:function(){return work(fn);}},icon?.includes('pg-icon-only')?[]:[label]);
        }
        function load(offset) { return call({type:'rules',kind:kind,offset:offset||0}).then(function(r){page=r.rules;draft=null;undo=[];redo=[];draw();status.textContent='按顺序匹配，保存后下次启动生效。';}); }
        function readFields() {var values={};Object.keys(inputs).forEach(function(k){values[k]=inputs[k].type==='checkbox'?String(inputs[k].checked):inputs[k].value;});return values;}
        function fields(items) {
            inputs={};return (items||[]).map(function(f){
                var input=f.boolean?E('input',{type:'checkbox',checked:f.value==='true'?'':null}):E('textarea',{rows:['lines','numbers'].includes(f.input)?3:1,maxlength:8192},[f.value]);
                input.id='pg-rule-'+f.key;inputs[f.key]=input;
                return pg.setting(f.label,input,f.hint);
            });
        }
        function transform(edit,selection) {
            if(!draft)return Promise.reject(new Error('请选择规则'));
            var old=draft, current=draft, values=readFields(), changed={};
            old.fields.forEach(function(f){if(values[f.key]!==f.value)changed[f.key]=values[f.key];});
            function present(e,s){return call({type:'draft',kind:kind,document:current.document,selection:s,edit:e||null}).then(function(r){current=r.rule;current.revision=old.revision;current.index=old.index;});}
            var task=Object.keys(changed).length?present({type:'fields',values:changed},current.selection):Promise.resolve();
            return task.then(function(){if(edit||selection)return present(edit,selection||current.selection);}).then(function(){
                if(JSON.stringify(current.document)!==JSON.stringify(old.document)){if(undo.length===16)undo.shift();undo.push(JSON.stringify(old));redo=[];}
                draft=current;return current;
            });
        }
        function edit(action,selection){return transform(action,selection).then(function(){draw();status.textContent='草稿已更新，尚未保存。';});}
        function openRule(index){
            return call({type:'rule',kind:kind,index:index}).then(function(r){
                if(index!=null && r.rule.revision!==page.revision)throw new Error('列表已变化，请重新读取');
                draft=r.rule;undo=[];redo=[];draw();status.textContent=index==null?'新建规则':'正在编辑第 '+(index+1)+' 条';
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
                button('重新读取',()=>load(),false,'pg-refresh'),button('新建规则',()=>openRule(null),false,'pg-plus')])];
            if(!page)return content;
            if(!page.total)return content.concat(E('p',{'class':'pg-empty'},'暂无规则'));
            var rows=page.items.map(function(item){
                function move(delta){
                    return call({type:'move_rule',kind:kind,revision:page.revision,from:item.index,to:item.index+delta})
                        .then(()=>load(Math.floor((item.index+delta)/32)*32));
                }
                return [String(item.index+1),button(item.name,()=>openRule(item.index),false,'pg-link'),
                    E('div',{'class':'pg-row-tools'},[
                        button('上移',()=>move(-1),item.index===0,'pg-up pg-icon-only'),
                        button('下移',()=>move(1),item.index+1>=page.total,'pg-down pg-icon-only'),
                        button('删除',function(){
                            if(!window.confirm('删除第 '+(item.index+1)+' 条规则？'))return;
                            return call({type:'remove_rule',kind:kind,revision:page.revision,index:item.index})
                                .then(()=>load(page.items.length>1?page.offset:Math.max(0,page.offset-32)));
                        },false,'pg-trash pg-danger pg-icon-only')])];
            });
            content.push(pg.grid('有序规则',['顺序','规则名称','操作'],rows,'pg-rules'));
            content.push(E('div',{'class':'pg-actions pg-pager'},[
                button('上一页',()=>load(Math.max(0,page.offset-32)),page.offset===0,'pg-prev pg-icon-only'),
                E('span',{},(page.offset+1)+'–'+(page.offset+rows.length)+' / '+page.total+' 条'),
                button('下一页',()=>load(page.offset+32),page.offset+32>=page.total,'pg-next pg-icon-only')]));
            return content;
        }
        function editor(){
            var branch=pg.select([['all','全部满足 ALL'],['any','任一满足 ANY'],['not','取反 NOT']],'all');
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
                button('保存规则',()=>transform().then(d=>call({type:'put_rule',kind:kind,revision:d.revision,index:d.index,document:d.document})).then(()=>load(page?.offset)),false,'pg-save pg-primary')
            ]),E('div',{'class':'pg-rule-editor'},[conditions,form])];
        }
        function draw(){dom.content(root,draft?editor():list());}
        var preview=pg.button('解释匹配结果',async function(){
            result.replaceChildren();
            var target=host.value,type=previewType.value;
            var r=await call({type:'explain',host:target,port:443,network:type==='udp'?'udp':'tcp',query_type:['A','AAAA'].includes(type)?type:null});
            if(host.value!==target || previewType.value!==type)return;
            var p=r.explanation, rows=[['匹配目标',p.host],['命中规则',p.rule],['出站动作',p.action],['指定节点',p.node_pin],['指定协议',p.protocol_pin]];
            if(p.dns)rows.push(['DNS 应答',p.dns.answer],['解析路径',p.dns.resolver]);
            result.replaceChildren(pg.table(rows),E('details',{'class':'pg-fold'},[
                E('summary',{},p.trace_truncated?'匹配路径（部分）':'匹配路径'),
                pg.grid('匹配路径',['条件','结果'],(p.trace || []).map(t=>[t.path,({yes:'匹配',no:'未匹配'})[t.result] || t.result])),
                E('small',{'class':'pg-help'},[p.note || ''])]));
        },'pg-action pg-search pg-primary');
        host.oninput=previewType.onchange=()=>result.replaceChildren();
        draw();if(!page)work(function(){return load();});
        return pg.page('规则设置',null,[
            pg.section('规则管理',null,root),
            pg.section('离线预览','仅匹配已保存配置，不查询 DNS，不连接实际出口。',[
                pg.setting('域名或 IP',host,'连接端口 443'),pg.setting('匹配类型',[previewType,preview]),result])
        ]);
    },handleSaveApply:null,handleSave:null,handleReset:null
});
