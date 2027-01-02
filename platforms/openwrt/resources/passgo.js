'use strict';
'require rpc';
'require ui';
'require poll';
'require baseclass';
var reads = new Map();
function readStatus(name) {
    if(!reads.has(name)) {
        var request=method(name)().then(checked).finally(function(){if(reads.get(name)===request)reads.delete(name);});
        reads.set(name,request);
    }
    return reads.get(name);
}
var fieldId = 0;
function method(name, params) { return rpc.declare({ object: 'passgo', method: name, params: params || [], expect: {} }); }
function transition(g) {
    return ['pending','pending_unknown','expired'].includes(g?.confirmation) || ['preparing','starting','recovering','unknown'].includes(g?.phase) ||
        (g?.phase==='active' && g.confirmation!=='confirmed');
}
async function prepareProfileWrite(action) {
    function stopped(status) { return status.core?.running===false || (!status.core && ['uninitialized','stopped','blocked'].includes(status.gateway?.phase)); }
    try {
        var status=await method('summary')().then(checked);
        if(transition(status.gateway))throw new Error('接管尚未确认。请先确认或停止并恢复网络，草稿已保留。');
        if(stopped(status))return;
        if(action==='clear_fake_ip_cache')throw new Error('未确认核心已停止，已取消重置 Fake-IP 映射。');
        if(status.core?.running!==true)throw new Error('核心状态未能确认，未保存；请先核对运行状态。');
        if(!window.confirm('保存配置需要停止核心，现有连接会断开，系统接管将恢复。确认停止并保存？完成后请在运行状态重新启动并确认接管。'))throw new Error('已取消保存，核心继续运行，草稿保留。');
        await method('stop')().then(checked);
        reads.clear();
        if(!stopped(await method('summary')().then(checked)))throw new Error('尚未确认核心已停止，未保存；请核对运行状态。');
    } catch(error) { error.outcome='not_committed';throw error; }
}
async function fetchProfile(args, params) {
    var result=await method('fetch_profile',params).apply(null,args || []).then(checked);
    if(result.version===1)return result;
    var job=result.job,deadline=performance.now()+150000;
    if(!/^[a-f0-9]{32}$/.test(job || '') || result.running!==true)throw new Error('未取得下载任务回执，请查看运行日志。');
    while(performance.now()<deadline) {
        await new Promise(resolve=>setTimeout(resolve,1000));
        result=await method('fetch_profile_status',['job'])(job).then(checked);
        if(result.version===1)return result;
        if(result.job!==job || result.running!==true)throw new Error('下载任务已改变，未保存配置。');
    }
    throw new Error('下载结果尚未取得，原配置保留；请查看运行日志。');
}
function profileRequest(action, transfer) {
    var deadline=Date.now()+60000;
    function checkRead(){if(transfer?.signal?.aborted)throw new Error('读取已取消');}
    function read(a) {
        checkRead();
        if(Date.now()>deadline)return Promise.reject(new Error('配置读取超时'));
        var input=JSON.stringify({version:1,action:a});
        var writing=['put_rule','move_rule','remove_rule','save','commit_import','import_ca','clear_ca','clear_fake_ip_cache'].includes(a.type) || (a.type==='restore' && a.expected_revision);
        if(new TextEncoder().encode(JSON.stringify({text:input})).length>65536)return Promise.reject(new Error('配置改动超过 64 KiB，请分批保存'));
        return (writing?prepareProfileWrite(a.type):Promise.resolve()).then(function(){return method('profile_editor',['text'])(input);}).then(checked).then(function(r){
            if(r.version!==1)throw new Error('配置接口版本不兼容');
            if(writing && r.outcome!=='saved')throw new Error('保存回执缺失');
            return r;
        }).catch(function(e){
            if(writing && !e.outcome)
                throw new Error('写入结果未知，请只读核对，勿重复提交。');
            throw e;
        });
    }
    if(action.type==='backup') {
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
    if (!result || typeof result !== 'object' || Array.isArray(result)) {
        var invalid=new Error('管理接口回执无效，状态或操作结果尚未确认；请刷新核对，勿重复提交。');
        invalid.code='INVALID_RPC_REPLY';invalid.outcome='unknown';throw invalid;
    }
    var reasons={
        FAKE_IP_STORE_BUSY:'Fake-IP 文件正在使用，无法核对运行中的核心与配置。请保留原文件，刷新状态后核对。',
        FAKE_IP_STORE_INVALID:'Fake-IP 持久化文件或地址段校验失败，请核对 DNS 设置。',
        INVALID_GATEWAY_POLICY:'网关策略未通过校验，请检查接管接口、设备和 DNS。',
        LOG_PRUNE_FAILED:'日志清理失败，请核对存储与权限。',
        CONFIRMATION_REQUIRED:'请先确认本次网关配置，或停止并恢复上次配置。',
        STOP_UNCONFIRMED:'停止或恢复未完成，请核对运行状态后重试。',
        BUSY:'正在处理其他操作，未提交，请稍后重试。',
        STOP_BEFORE_IMPORT:'此操作需要先停止核心，请在运行状态停止后重试。',
        PROFILE_DOWNLOAD_OR_VALIDATION_FAILED:'完整配置下载或校验失败，原配置保留；请查看运行日志。'};
    if (result.ok === false || result.error) { var error=new Error((result.outcome==='not_committed'?'未提交：':result.outcome==='unknown'?'结果未知待核对：':'')+(result.message || reasons[result.code] || result.code || result.error));error.code=result.code;error.details=result;error.field=result.error_field;error.outcome=['BUSY','CONFIRMATION_REQUIRED'].includes(result.code)?'not_committed':result.outcome;throw error; }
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
    sameScope:function(a,b){
        return !!a?.instance && !!b && ['instance','generation','network_generation','running'].every(key=>a[key]===b[key]);
    },
    follow:function(element,needed,read){
        var busy=false;
        poll.add(async function(){
            if(busy || document.hidden || element.isConnected===false || element.closest?.('[hidden]') || !needed())return;
            busy=true;
            try {await read();} finally {busy=false;}
        },3);
    },
    configuration: function() {return readStatus('configuration');},
    dashboard: function() {return readStatus('dashboard');},
    stageImport: stageImport,
    profile: profileRequest,
    prepareProfileWrite: prepareProfileWrite,
    transition: transition,
    writeGate: function(initial) {
        var pg=this, locked=transition(initial);
        return {
            blocked:()=>locked,
            button:function(label,action,style,enabled){
                return pg.button(label,action,(style || 'cbi-button-action')+' pg-write',()=>!locked && (!enabled || enabled()));
            },
            update:function(page,g){
                var next=transition(g);
                if(next===locked)return;
                locked=next;
                page?.querySelectorAll?.('button.pg-write').forEach(b=>b.pgSync?.());
            }
        };
    },
    page: function(title, description, sections, tools, embeddedApproval, onGateway) {
        ensureStyles();
        var prefix='pg-view-'+(++fieldId)+'-', tabs=[], panels=[], mounted=[];
        function activate(index, focus) {
            tabs.forEach(function(tab,i){
                if(i===index && !mounted[i]){
                    var content=typeof sections[i].content==='function'?sections[i].content():sections[i].content;
                    panels[i].appendChild(E('div',{'class':'pg-section-content'},content));mounted[i]=true;
                }
                tab.setAttribute('aria-selected',String(i===index));
                tab.tabIndex=i===index ? 0 : -1;
                panels[i].hidden=i!==index;
            });
            if(focus)tabs[index].focus();
        }
        sections.forEach(function(section,i){
            var id=prefix+i;
            tabs.push(E('button',{type:'button',role:'tab',id:id,'aria-controls':id+'-panel',
                click:function(){activate(i,false);},
                keydown:function(e){
                    var n=tabs.length, next={ArrowLeft:(i+n-1)%n,ArrowRight:(i+1)%n,Home:0,End:n-1}[e.key];
                    if(Number.isInteger(next)){e.preventDefault();activate(next,true);}
                }
            },section.title));
            // Mount a section once and retain its controls and drafts across tab switches.
            var panel=E('section',{'class':'pg-section',id:id+'-panel',role:sections.length>1?'tabpanel':'region',
                'aria-labelledby':sections.length>1?id:null,'aria-label':sections.length===1?section.title:null,tabindex:0});
            if(section.description)panel.appendChild(E('p',{'class':'pg-section-description'},section.description));
            panels.push(panel);
        });
        var fragment=typeof window!=='undefined' && window.location ? window.location.hash.slice(1) : '';
        var initial=sections.findIndex(function(section){return section.key===fragment && fragment;});
        activate(initial<0?0:initial,false);
        var header=E('div',{'class':'pg-page-header'},[E('h2',{},title)]);
        if(tools)header.appendChild(tools);
        var page=E('div',{'class':'pg-page'},[header]);
        if(!embeddedApproval){
            var approval=this.confirmation(true, onGateway);
            page.appendChild(approval.element);
            poll.add(approval.refresh,5);
            approval.refresh();
        }
        if(description)page.appendChild(E('p',{'class':'pg-page-intro'},description));
        if(sections.length>1)page.appendChild(E('div',{'class':'pg-tabs',role:'tablist','aria-label':title},tabs));
        panels.forEach(function(panel){page.appendChild(panel);});
        return page;
    },
    section: function(title, description, content, key) {
        return {title:title,description:description,content:content,key:key};
    },
    field: function(label, control, hint) {
        if (!control.id) control.id = 'pg-control-' + (++fieldId);
        return E('div', {'class':'pg-field'}, [
            E('label', {'class':'pg-label',for:control.id},[label]),
            control,
            hint ? E('small', {'class':'pg-help'},[hint]) : ''
        ]);
    },
    setting: function(label, controls, hint) {
        var items = Array.isArray(controls) ? controls : [controls];
        var primary = items.find(function(item) { return item && ['SELECT','INPUT','TEXTAREA'].indexOf(item.tagName) >= 0; });
        if (primary && !primary.id) primary.id = 'pg-control-' + (++fieldId);
        return E('div', {'class':'pg-setting-row'}, [
            primary ? E('label', {'class':'pg-setting-label',for:primary.id},[label]) : E('div', {'class':'pg-setting-label'},[label]),
            E('div', {'class':'pg-setting-body'}, [E('div', {'class':'pg-inline-controls'},items), hint ? E('small', {'class':'pg-help'},[hint]) : ''])
        ]);
    },
    status: function() { return readStatus('status'); },
    summary: function() { return readStatus('summary'); },
    confirmation: function(compact, onGateway) {
        var pg=this, id=null, expires=0, busy=false, serial=0, timer;
        var note=E('span',{'role':'status'});
        function available(){return !!id && !busy && performance.now()<expires && !document.hidden;}
        var button=pg.button('确认本次网关配置',async function(){
            var submitted=id;
            if(!available() || !window.confirm('确认保留当前接管？请先核对设备连通性和管理入口。'))return;
            if(!available() || submitted!==id)return;
            busy=true;
            try {
                await pg.call('confirm',[submitted],['activation']);
                pg.notice('监督器已确认；网络路径须单独核验。');
            } finally {
                busy=false;reads.clear();update({});await refresh();
            }
        },'cbi-button-positive',available);
        var element=E('div',{'class':compact?'pg-approval pg-confirmation-banner':'pg-approval'},[note,button]);
        function countdown(){
            var left=Math.ceil((expires-performance.now())/1000);
            if(left<=0){update({confirmation:'expired'});return;}
            if(!document.hidden)note.textContent='待确认 · 剩余 '+left+' 秒';
            timer=setTimeout(countdown,Math.min(1000,Math.max(1,expires-performance.now())));
        }
        function update(g){
            ++serial;clearTimeout(timer);
            g=g || {};
            if(onGateway && (g.phase || g.confirmation))onGateway(g);
            id=g.phase==='active' && g.confirmation==='pending' && Number.isInteger(g.pending) && g.pending>0 && g.pending<=90 && /^[a-f0-9]{32}$/.test(g.activation || '') ? g.activation : null;
            expires=id?performance.now()+1000*g.pending:0;
            button.disabled=!available();
            button.hidden=!id;
            if(compact)element.hidden=!['pending','pending_unknown','expired'].includes(g.confirmation);
            if(id)timer=setTimeout(countdown,1000);
            var text=id?'待确认 · 剩余 '+g.pending+' 秒':({confirmed:'已确认',expired:'确认已过期',none:'无待确认变更',pending_unknown:'确认期限未知'})[g.confirmation] || '确认状态未知';
            if(note.textContent!==text)note.textContent=text;
            note.setAttribute('data-state',id?'pending':g.confirmation || 'unknown');
        }
        function refresh(){
            if(document.hidden || busy)return Promise.resolve();
            var ticket=++serial;
            return pg.summary().then(function(v){if(ticket===serial)update(v.gateway);},function(){if(ticket===serial)update({});});
        }
        update({});
        return {element:element,update:update,refresh:refresh};
    },
    call: function(name, args, params) {
        if(name==='fetch_profile')return fetchProfile(args,params);
        var operation=method(name, params).apply(null, args || []).then(checked);
        if(!['prune_logs','confirm','credentials','save_gateway','start','stop','apply','validate'].includes(name))return operation;
        return operation.then(function(result){
            if(result.ok!==true)throw new Error(name==='validate'?'未取得校验结果':'未取得操作回执，请只读核对，勿重复提交。');
            return result;
        }).finally(function(){reads.clear();});
    },
    button: function(label, action, style, enabled) {
        var busy=false;
        function available(){return !busy && (!enabled || enabled());}
        var element=E('button', { type:'button','class': 'cbi-button ' + (style || 'cbi-button-action'), 'click': function() {
            if(!available())return;
            busy=true;element.pgSync();
            return Promise.resolve().then(function(){if(!enabled || enabled()) return action();}).catch(function(error) { ui.addNotification(null, E('p', {}, [error.message]), 'error'); })
                .finally(function() { busy=false;element.pgSync(); });
        } }, [label]);
        element.pgSync=function(){element.disabled=!available();};
        element.pgSync();
        return element;
    },
    bytes: function(value) {
        if(!Number.isFinite(value) || value<0)return '状态未知';
        var units=['B','KiB','MiB','GiB','TiB','PiB'],i=0;
        while(value>=1024 && i<units.length-1){value/=1024;i++;}
        return Number(value.toFixed(i?1:0))+' '+units[i];
    },
    table: function(rows) {
        return E('table',{'class':'pg-data pg-facts'},rows.map(function(row){
            return E('tr',{},[E('th',{scope:'row'},[row[0]]),E('td',{},[String(row[1] ?? '—')])]);
        }));
    },
    grid: function(label,columns,rows,style) {
        var head=E('tr',{},columns.map(title=>E('th',{scope:'col'},title)));
        return E('table',{'class':'pg-data pg-grid '+(style || ''),'aria-label':label},[
            E('thead',{},head),E('tbody',{},rows.map(function(row){
                return E('tr',{},row.map((cell,i)=>E('td',{'data-label':columns[i]},[cell ?? '—'])));
            }))
        ]);
    },
    rateBytes:function(value, scale) {
        if(!Number.isSafeInteger(scale) || scale<1 || !/^[0-9]{1,19}(?:\.[0-9]{1,10})?$/.test(value))return null;
        var [whole,part='']=value.split('.');
        var bytes=BigInt(whole+part)*BigInt(scale), power=BigInt(10)**BigInt(part.length);
        if(bytes%power!==BigInt(0) || bytes/power>BigInt("9223372036854775807"))return null;
        return String(bytes/power);
    },
    expiry: function(code,fields){
        if(fields.cause==='cancelled' || ['cancel','cancelled'].includes(fields.stage))return '请求已取消。';
        if(fields.stage==='recovery')return '连接恢复期限已过。';
        if(['probe','url-test'].includes(fields.stage))return '探测期限已过。';
        if(code==='OPEN_EXPIRED' || ['open','target-open','direct-connect','node-connect','handshake'].includes(fields.stage))
            return '建立连接的期限已过。';
        return '请求期限已过。';
    },
    select: function(values, current) {
        return E('select', {'class':'cbi-input-select'}, values.map(function(v) {
            return E('option', {value:v[0],selected:v[0]===current?'':null,disabled:v[2]?'':null,title:v[2] || null}, [v[1]]);
        }));
    },
    strategyKey: function(value) {
        return ['manual','fallback','urltest','auto'].includes(value)?value:'';
    },
    selection: function(value, labels) {
        var names={DIRECT_RULE:'规则直连',RULE_PIN:'规则指定',PINNED:'手动固定',ELIGIBLE_ORDER:'合格候选顺序',INSUFFICIENT_SAMPLES:'样本不足，保留顺序',
            PASSIVE_BOOTSTRAP:'用新连接积累业务样本',STABILITY_HOLD:'未超过切换容差',SLOW_TRANSFER:'优先避开持续低速路径',
            HTTP_DELAY_TOLERANCE:'HTTP 延迟及容差',OPEN_LATENCY:'开流延迟',FIRST_BYTE_P95:'首响应 p95',APPLICATION_GOODPUT:'应用有效速率',UDP_SEQUENCE_COVERAGE:'UDP 序列覆盖率'};
        Object.assign(names,labels || {});
        return String(value || '未知').replace(/node:/g,'节点 ').replace(/path:/g,'协议 ').replace(/;/g,'；').replace(/[A-Z_]+/g,function(key){return names[key] || key;});
    },
    mutate: function(name, args, params, snapshot) {
        if (!snapshot || !snapshot.instance || !Number.isSafeInteger(snapshot.generation) || snapshot.generation<1) return Promise.reject(new Error('核心状态未知，请刷新后重试。'));
        return this.call(name, (args || []).concat([snapshot.instance, String(snapshot.generation)]), (params || []).concat(['instance','generation'])).then(function(next) {
            var core=name==='test_node'?next.snapshot:next;
            if(!core || core.instance!==snapshot.instance || !Number.isSafeInteger(core.generation) || core.generation<snapshot.generation)
                throw new Error('回执缺失或实例已变化，请只读核对，勿重复提交。');
            return next;
        }).finally(function(){reads.clear();});
    },
    confirmed: function() { ui.addNotification(null, E('p', {'role':'status'}, '核心已应用；系统接管状态请在概览中单独核对。')); },
    notice: function(text) { ui.addNotification(null, E('p', {'role':'status','aria-live':'polite'}, [text])); }
});
