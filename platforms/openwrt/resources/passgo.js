'use strict';
'require rpc';
'require ui';
'require baseclass';
var status = rpc.declare({ object: 'passgo', method: 'status', expect: {} });
var statusRequest;
var fieldId = 0;
function method(name, params) { return rpc.declare({ object: 'passgo', method: name, params: params || [], expect: {} }); }
function profileRequest(action, transfer) {
    var deadline=Date.now()+60000;
    function checkRead(){if(transfer?.signal?.aborted)throw new Error('读取已取消');}
    function read(a) {
        checkRead();
        if(Date.now()>deadline)return Promise.reject(new Error('配置读取超时'));
        var input=JSON.stringify({version:1,action:a});
        if(new TextEncoder().encode(JSON.stringify({text:input})).length>65536)return Promise.reject(new Error('配置改动超过 64 KiB，请分批保存'));
        return method('profile_editor',['text'])(input).then(checked).then(function(r){if(r.version!==1)throw new Error('配置接口版本不兼容');return r;});
    }
    if(action.type==='export') {
        var text='',size=0,revision=null,digest=null,total=null,pages=0;
        function chunk() {return read({type:'export_chunk',revision:revision,offset:size}).then(function(r){
            checkRead();
            var p=r.explanation;
            if(!p || typeof p.text!=='string' || p.text.length>8192)throw new Error('配置分块无效');
            var end=size+new TextEncoder().encode(p.text).length;
            if(end-size>8192)throw new Error('配置分块无效');
            if(++pages>256 || !Number.isInteger(p.total) || p.total<1 || p.total>1048576 || !/^[a-f0-9]{64}$/.test(p.sha256) || !/^[a-f0-9]{64}$/.test(p.revision) || (total!==null && total!==p.total) || p.offset!==size || p.next!==end || end<=size || end>p.total || (revision!==null && revision!==p.revision) || (digest!==null && digest!==p.sha256))throw new Error('配置分块无效');
            revision=p.revision;digest=p.sha256;total=p.total;size=end;text+=p.text;
            if(transfer?.progress)transfer.progress(size,total);
            checkRead();
            if(size<total)return chunk();
            p.text=text;
            if(typeof crypto!=='undefined' && crypto.subtle)return crypto.subtle.digest('SHA-256',new TextEncoder().encode(text)).then(function(hash){
                var actual=Array.from(new Uint8Array(hash)).map(function(b){return b.toString(16).padStart(2,'0');}).join('');
                checkRead();if(actual!==digest)throw new Error('配置备份摘要不匹配');return r;
            });
            return r;
        });}
        return chunk();
    }
    return read(action).then(function(r){
        var p=r.profile;if(!p)return r;
        var total=p.total==null?p.fields.length:p.total;
        function page(){
            if(total<p.fields.length || total>1024)throw new Error('配置分页无效');
            if(p.fields.length===total)return r;
            return read({type:'inspect_page',revision:p.revision,offset:p.fields.length}).then(function(n){
                var v=n.profile;if(!v || v.revision!==p.revision || v.total!==total || v.offset!==p.fields.length || !v.fields.length || v.fields.length>total-p.fields.length)throw new Error('配置分页无效');
                p.fields=p.fields.concat(v.fields);return page();
            });
        }
        return Promise.resolve().then(page).catch(function(e){
            if(['save','import_ca','clear_ca'].indexOf(action.type)>=0)throw new Error('保存已确认，但读取新配置未完成；请重新读取，勿重复保存：'+e.message);
            throw e;
        });
    });
}
function checked(result) {
    if (result.ok === false || result.error) { var error=new Error((result.outcome==='not_committed'?'未提交：':result.outcome==='unknown'?'结果未知待核对：':'')+(result.code || result.error));error.field=result.error_field;error.outcome=result.outcome;throw error; }
    return result;
}
async function stageImport(text) {
    var encoder=new TextEncoder(),total=encoder.encode(text).length,offset=0,position=0,upload=null;
    if(total===0 || total>1048576)throw new Error('配置必须在 1 MiB 以内');
    try {
        while(position<text.length) {
            var end=Math.min(position+2048,text.length);
            if(end<text.length && text.charCodeAt(end-1)>=0xd800 && text.charCodeAt(end-1)<=0xdbff)end--;
            var chunk=text.slice(position,end),next=offset+encoder.encode(chunk).length;
            var reply=await profileRequest({type:'import_chunk',upload:upload,offset:offset,total:total,text:chunk});
            var result=reply.explanation;
            if(!result || typeof result.upload!=='string' || !/^[a-f0-9]{32}$/.test(result.upload) || (upload && upload!==result.upload) || result.next!==next || result.total!==total)throw new Error('上传确认无效，请重新读取状态');
            upload=result.upload; offset=next; position=end;
            if(offset===total) {
                if(!result.preview || !result.preview.candidate_sha256 || !result.preview.revision)throw new Error('缺少完整配置预览');
                return {upload:upload,preview:result.preview};
            }
        }
    } catch(error) {
        if(upload)await profileRequest({type:'abort_import',upload:upload}).catch(function(){});
        throw error;
    }
}
function ensureStyles() {
    if (typeof document === 'undefined' || !document.head || !document.createElement) return;
    if (document.getElementById && document.getElementById('passgo-ui-styles')) return;
    var link = document.createElement('link');
    link.id = 'passgo-ui-styles';
    link.rel = 'stylesheet';
    link.href = typeof L !== 'undefined' && L.resource ? L.resource('passgo.css') : '/luci-static/resources/passgo.css';
    document.head.appendChild(link);
}
return baseclass.extend({
    stageImport: stageImport,
    profile: profileRequest,
    page: function(title, description, sections) {
        ensureStyles();
        return E('div', {'class':'pg-page'}, [
            E('header', {'class':'pg-page-header'}, [E('h2',{},title), description ? E('p',{'class':'pg-page-intro'},description) : '']),
            E('div', {'class':'pg-page-content'}, sections || [])
        ]);
    },
    section: function(title, description, content) {
        return E('section', {'class':'pg-section'}, [
            E('header', {'class':'pg-section-header'}, [E('h3',{},title), description ? E('p',{'class':'pg-section-description'},description) : '']),
            E('div', {'class':'pg-section-content'}, content || [])
        ]);
    },
    grid: function(items, className) {
        return E('div', {'class':'pg-grid' + (className ? ' ' + className : '')}, items || []);
    },
    field: function(label, control, hint, wide) {
        if (!control.id) control.id = 'pg-control-' + (++fieldId);
        return E('div', {'class':'pg-field' + (wide ? ' pg-field-wide' : '')}, [
            E('label', {'class':'pg-label',for:control.id},label),
            control,
            hint ? E('small', {'class':'pg-help'},hint) : ''
        ]);
    },
    setting: function(label, controls, hint) {
        var items = Array.isArray(controls) ? controls : [controls];
        var primary = items.find(function(item) { return item && ['SELECT','INPUT','TEXTAREA'].indexOf(item.tagName) >= 0; });
        if (primary && !primary.id) primary.id = 'pg-control-' + (++fieldId);
        return E('div', {'class':'pg-setting-row'}, [
            primary ? E('label', {'class':'pg-setting-label',for:primary.id},label) : E('div', {'class':'pg-setting-label'},label),
            E('div', {'class':'pg-setting-body'}, [E('div', {'class':'pg-inline-controls'},items), hint ? E('small', {'class':'pg-help'},hint) : ''])
        ]);
    },
    status: function() {
        if (!statusRequest) {
            var request = status().then(checked).finally(function() {
                if (statusRequest === request) statusRequest = null;
            });
            statusRequest = request;
        }
        return statusRequest;
    },
    call: function(name, args, params) { return method(name, params).apply(null, args || []).then(checked); },
    button: function(label, action, style, enabled) {
        var element=E('button', { 'class': 'cbi-button ' + (style || 'cbi-button-action'), 'click': function(ev) {
            var button = ev.currentTarget; button.disabled = true;
            return Promise.resolve().then(function(){if(!enabled || enabled()) return action();}).catch(function(error) { ui.addNotification(null, E('p', {}, error.message), 'error'); })
                .finally(function() { button.disabled = enabled ? !enabled() : false; });
        } }, label);
        element.disabled=enabled ? !enabled() : false;
        return element;
    },
    table: function(rows) { return E('table', { 'class': 'table' }, rows.map(function(r) { return E('tr', { 'class':'tr' }, [E('th', {'class':'th'}, r[0]), E('td', {'class':'td'}, String(r[1] == null ? '—' : r[1]))]); })); },
    select: function(values, current) { return E('select', {'class':'cbi-input-select'}, values.map(function(v) { return E('option', {value:v[0], selected:v[0] === current ? '' : null}, v[1]); })); },
    strategyKey: function(value) {
        value = String(value || '').toLowerCase();
        return value === 'selector' ? 'manual' : value === 'url-test' ? 'urltest' : value;
    },
    selection: function(value, labels) {
        var names={DIRECT_RULE:'规则直连',RULE_PIN:'规则指定',PINNED:'手动固定',ELIGIBLE_ORDER:'合格候选顺序',INSUFFICIENT_SAMPLES:'样本不足，保留顺序',STABILITY_HOLD:'容差或保持期内保留',HTTP_DELAY_TOLERANCE:'HTTP 延迟及容差',OPEN_LATENCY:'开流延迟',FIRST_BYTE_P95:'首响应 p95',APPLICATION_GOODPUT:'应用有效速率',UDP_SEQUENCE_COVERAGE:'UDP 序列覆盖率'};
        Object.assign(names,labels || {});
        return String(value || '未知').replace(/node:/g,'节点 ').replace(/path:/g,'协议 ').replace(/;/g,'；').replace(/[A-Z_]+/g,function(key){return names[key] || key;});
    },
    mutate: function(name, args, params, snapshot) {
        if (!snapshot || !snapshot.instance || !snapshot.generation) return Promise.reject(new Error('核心状态未知，请刷新后重试。'));
        return this.call(name, (args || []).concat([snapshot.instance, String(snapshot.generation)]), (params || []).concat(['instance','generation'])).then(function(next) {
            statusRequest = null;
            return next;
        });
    },
    confirmed: function() { ui.addNotification(null, E('p', {'role':'status'}, '核心已应用；系统接管状态请在概览中单独核对。')); },
    notice: function(text) { ui.addNotification(null, E('p', {'role':'status','aria-live':'polite'}, text)); }
});
