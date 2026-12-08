'use strict';
'require view';
'require ui';
'require dom';
'require passgo as pg';

// Core owns the tree schema, tri-state semantics, validation and CAS transaction.
return view.extend({
    load: function() { return null; },
    render: function() {
        var root=E('div'), kind='route', page=null, draft=null, profile=null, mode='rules', inputs={}, undo=[], redo=[], busy=false;
        var status=E('p',{'role':'status','aria-live':'polite'}), host=E('input',{value:'example.invalid',maxlength:253}), previewType=pg.select(['tcp','udp','A','AAAA'].map(function(v){return[v,v];}),'tcp');
        function call(action) {
            var text=JSON.stringify({version:1,action:action});
            if(new TextEncoder().encode(JSON.stringify({text:text})).length>65000) return Promise.reject(new Error('编辑消息超过 ubus 上限；请缩小单条规则或使用 CLI'));
            return pg.call('profile_editor',[text],['text']).then(function(r){if(r.version!==1)throw new Error('接口版本不兼容');return r;});
        }
        function work(fn) {
            if(busy)return Promise.resolve(); busy=true;
            var controls=Array.from(root.querySelectorAll('button,input,select,textarea')).map(function(c){var old=c.disabled;c.disabled=true;return[c,old];});
            status.textContent='正在校验…';
            return Promise.resolve().then(fn).catch(function(e){status.textContent='未提交：'+e.message+'。草稿保留。';}).finally(function(){busy=false;controls.forEach(function(c){c[0].disabled=c[1];});});
        }
        function button(label,fn,disabled) { return E('button',{'class':'cbi-button cbi-button-action',disabled:disabled?'':null,click:function(){return work(fn);}},label); }
        function load(offset) { return call({type:'rules',kind:kind,offset:offset||0}).then(function(r){page=r.rules;draft=null;undo=[];redo=[];draw();status.textContent='按显示顺序匹配；服务停止时保存，再由服务页应用。';}); }
        function readFields() {var values={};Object.keys(inputs).forEach(function(k){values[k]=inputs[k].type==='checkbox'?String(inputs[k].checked):inputs[k].value;});return values;}
        function fields(items) {
            inputs={};return (items||[]).map(function(f){
                var input=f.boolean?E('input',{type:'checkbox',checked:f.value==='true'?'':null}):E('textarea',{'class':'cbi-input-textarea',rows:['lines','numbers'].indexOf(f.input)>=0?3:1,maxlength:8192,style:'width:100%'},f.value);
                input.id='pg-rule-'+f.key;inputs[f.key]=input;
                return E('div',{'class':'cbi-value'},[E('label',{'for':input.id,'class':'cbi-value-title'},f.label),E('div',{'class':'cbi-value-field'},[input,E('small',{},f.hint || '')])]);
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
        function draw() {
            var content=[E('h2',{},'配置可视化编辑'),E('p',{},'最多 8 层、128 条件；同字段 OR，不同字段 AND，未知值取反仍未知。核心拒绝非法配置和过期版本；停止服务后保存。'),status];
            content.push(button('路由 / DNS 规则',function(){if(draft&&!window.confirm('放弃未保存草稿？'))return;mode='rules';return load();}),' ',button('DNS / TUN 设置',function(){if(draft&&!window.confirm('放弃未保存草稿？'))return;return call({type:'inspect'}).then(function(r){mode='network';profile=r.profile;draft=null;draw();});}));
            if(mode==='network' && profile){
                content=content.concat(fields(profile.fields));
                content.push(button('保存设置',function(){
                    var values=readFields(),remove=['dns','tun'].filter(function(s){return values[s+'.enabled']==='false'&&profile.fields.some(function(f){return f.key===s+'.enabled'&&f.value==='true';});});
                    if(remove.length&&!window.confirm('关闭 '+remove.join(', ')+' 会删除整段配置及其规则。确认保存？'))return;
                    return call({type:'save',revision:profile.revision,values:values,confirm_remove:remove}).then(function(r){profile=r.profile;draw();status.textContent='设置已保存；请在服务页应用。';});
                }));
            } else if(!draft){
                content.push(E('div',{},['规则类型 ',pg.select([['route','路由'],['dns','DNS']],kind)]));
                var select=content[content.length-1].querySelector('select');select.onchange=function(){var value=select.value;return work(function(){kind=value;return load();});};
                content.push(button('新建规则',function(){return call({type:'rule',kind:kind,index:null}).then(function(r){draft=r.rule;draw();});}));
                (page? page.items:[]).forEach(function(item){
                    content.push(E('div',{'class':'cbi-value'},[
                        button((item.index+1)+'. '+item.name,function(){return call({type:'rule',kind:kind,index:item.index}).then(function(r){draft=r.rule;undo=[];redo=[];draw();});}), ' ',
                        button('上移',function(){return call({type:'move_rule',kind:kind,revision:page.revision,from:item.index,to:item.index-1}).then(function(){return load(page.offset);});},item.index===0),' ',
                        button('下移',function(){return call({type:'move_rule',kind:kind,revision:page.revision,from:item.index,to:item.index+1}).then(function(){return load(page.offset);});},item.index+1>=page.total),' ',
                        button('删除',function(){if(!window.confirm('删除第 '+(item.index+1)+' 条规则？'))return;return call({type:'remove_rule',kind:kind,revision:page.revision,index:item.index}).then(function(){return load();});})
                    ]));
                });
                if(page)content.push(E('div',{},[button('上一页',function(){return load(Math.max(0,page.offset-32));},page.offset===0),' 当前 '+(page.total?page.offset+1:0)+'–'+(page.offset+page.items.length)+' / '+page.total+' 条'+(page.offset+page.items.length<page.total?'（后续见下一页）':'（已到末页）'),button('下一页',function(){return load(page.offset+32);},page.offset+32>=page.total)]));
            } else {
                content.push(E('h3',{},'条件树'));
                draft.rows.forEach(function(row){var selected=JSON.stringify(row.path)===JSON.stringify(draft.selection);content.push(E('div',{style:'margin-left:'+(row.depth*16)+'px'},button((selected?'● ':'○ ')+row.label,function(){return edit(null,row.path);})));});
                content=content.concat(fields(draft.fields));
                content.push(button('写入字段草稿',function(){return edit();}));
                ['all','any','not'].forEach(function(branch){content.push(E('div',{},[button('添加 '+branch.toUpperCase(),function(){return edit({type:'add',branch:branch});}),' ',button('包裹 '+branch.toUpperCase(),function(){return edit({type:'wrap',branch:branch});})]));});
                content.push(E('div',{},[button('复制条件',function(){return edit({type:'copy'});}),' ',button('删除条件',function(){return edit({type:'remove'});}),' ',button('条件上移',function(){return edit({type:'move',direction:-1});}),' ',button('条件下移',function(){return edit({type:'move',direction:1});})]));
                content.push(E('div',{},[
                    button('撤销',function(){redo.push(JSON.stringify(draft));draft=JSON.parse(undo.pop());draw();},!undo.length),' ',
                    button('重做',function(){undo.push(JSON.stringify(draft));draft=JSON.parse(redo.pop());draw();},!redo.length),' ',
                    button('保存规则',function(){return transform().then(function(d){return call({type:'put_rule',kind:kind,revision:d.revision,index:d.index,document:d.document});}).then(function(){return load();});}),' ',
                    button('返回列表',function(){if(window.confirm('放弃未保存草稿并返回？'))return load();})
                ]));
            }
            content.push(E('h3',{},'离线预览已保存配置'),E('p',{},'只使用给定元数据，不查询 DNS，不验证实际节点或出口。'),E('label',{},['域名或 IP（连接端口 443） ',host]),previewType,' ',button('解释匹配结果',function(){
                return call({type:'explain',host:host.value,port:443,network:previewType.value==='udp'?'udp':'tcp',query_type:['A','AAAA'].indexOf(previewType.value)>=0?previewType.value:null}).then(function(r){status.textContent=JSON.stringify(r.explanation);});
            }));
            dom.content(root,content);
        }
        draw();work(function(){return load();});return root;
    },handleSaveApply:null,handleSave:null,handleReset:null
});
