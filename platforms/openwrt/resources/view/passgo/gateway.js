'use strict';
'require view';
'require poll';
'require network';
'require passgo as pg';

function suggestions(page) {
    function options(name, items, limit){
        var list=E('datalist',{id:'pg-hints-'+name});
        items.slice(0,limit).forEach(function(pair){
            list.appendChild(E('option',{value:pair[0],label:String(pair[1] || '').slice(0,80)}));
        });
        page.appendChild(list);
    }
    // Optional LuCI context; an unavailable hints service must not block editing.
    if(typeof network==='undefined')return;
    network.getHostHints?.().then(hosts=>{
        options('ip',hosts.getIPHints(),256);
        options('mac',hosts.getMACHints(),128);
    }).catch(()=>{});
}

// Each row contributes to exactly one UCI list. IP and MAC are independent matches.
function entries(settings, title, kinds, limit, compact, changed) {
    var rows=[], body=E(compact?'div':'tbody'), count=E('span',{'class':'pg-count',role:'status'});
    var empty=E('p',{'class':'pg-empty'},'暂无'+title);
    var feedback=E('small',{'class':'pg-error',role:'alert'});
    var add=E('button',{type:'button','class':'pg-action pg-plus',title:'添加'+title,
        click:function(){insert(kinds[0][0],'').focus();}},'添加'+title);
    function update(){
        add.disabled=rows.length>=limit*kinds.length;
        empty.hidden=rows.length>0;
        var totals=kinds.map(pair=>rows.filter(r=>r.key()===pair[0] && r.input.value.trim()).length);
        count.textContent=totals.reduce((n,v)=>n+v,0)+' 条';
        feedback.textContent=totals.some(n=>n>limit)?'每类最多 '+limit+' 项。':'';
        if(changed)changed(rows.map(r=>r.input.value.trim()).filter(Boolean));
    }
    function insert(key, value, batch=false){
        var type=kinds.length>1?pg.select(kinds,key):null;
        var input=E('input',{type:'text',value:value,spellcheck:'false',autocomplete:'off','aria-label':title+'地址'});
        function hint(){
            var mac=type && type.value.endsWith('_mac');
            input.placeholder=compact?'@lan 或 br-lan.20':mac?'00:11:22:33:44:55':'192.0.2.10 或 2001:db8::/64';
            if(type)input.setAttribute('list','pg-hints-'+(mac?'mac':'ip'));
        }
        if(type){type.setAttribute('aria-label',title+'类型');type.onchange=function(){hint();update();};}
        if(compact)input.setAttribute('aria-label','接管入口接口');
        hint();
        var row={input:input,key:()=>type?type.value:key};
        var remove=E('button',{type:'button','class':'pg-action pg-remove '+(compact?'pg-x':'pg-trash'),
            title:'移除'+title,'aria-label':'移除'+title,click:function(){
                var i=rows.indexOf(row);
                if(i<0)return;
                rows.splice(i,1);node.remove();update();
                (rows[Math.min(i,rows.length-1)]?.input || add).focus();
            }});
        var node=compact?E('div',{'class':'pg-entry'},[input,remove]):
            E('tr',{},(type?[E('td',{},type)]:[]).concat([E('td',{},input),E('td',{},remove)]));
        input.oninput=update;
        input.onpaste=function(e){
            var text=e.clipboardData?.getData('text/plain');
            if(!text || !/\s/.test(text.trim()))return;
            e.preventDefault();
            var parts=text.trim().split(/\s+/,limit+1), target=row.key();
            if(parts.length+rows.filter(r=>r!==row && r.key()===target && r.input.value.trim()).length>limit ||
               rows.length-1+parts.length>limit*kinds.length){feedback.textContent='每类最多 '+limit+' 项，本次未粘贴。';return;}
            input.value=parts.shift();parts.forEach(v=>insert(target,v,true));update();
        };
        rows.push(row);body.appendChild(node);
        if(!batch)update();
        return input;
    }
    kinds.forEach(function(pair){
        var values=settings[pair[0]] || [];
        if(!Array.isArray(values))throw new Error(title+'列表格式不正确，请核对 UCI 的 list 配置。');
        if(values.length>limit)throw new Error(title+'超出 '+limit+' 项，未截断配置。');
        values.forEach(v=>insert(pair[0],v,true));
    });
    if(!rows.length)insert(kinds[0][0],'',true);
    update();
    var header=E('div',{'class':'pg-list-head'},[E('h3',{},title),count,add]);
    var labels=(kinds.length>1?['匹配类型']:[]).concat(['地址或网段','操作']);
    var element=compact?E('div',{'class':'pg-interfaces'},[body,add,feedback]):
        E('div',{'class':'pg-entries'},[header,E('table',{'class':'pg-addresses','aria-label':title},[
            E('thead',{},E('tr',{},labels.map(s=>E('th',{scope:'col'},s)))),body]),empty,feedback]);
    return {element:element,pick:function(value){
        if(!value || rows.some(r=>r.input.value.trim()===value))return;
        var empty=rows.find(r=>!r.input.value.trim());
        if(empty){empty.input.value=value;update();}
        else if(!add.disabled)insert(kinds[0][0],value);
        else feedback.textContent='每类最多 '+limit+' 项。';
    },read:function(main){
        kinds.forEach(pair=>{main[pair[0]]=[];});
        rows.forEach(function(row){
            var value=row.input.value.trim();
            if(value)main[row.key()].push(value);
        });
        if(kinds.some(pair=>main[pair[0]].length>limit))throw new Error(title+'每类最多 '+limit+' 项。');
    }};
}

function ingress(settings, inventory) {
    var status=E('p',{'class':'pg-status-note',role:'status'});
    var choices=E('select',{'aria-label':'从已识别的入口添加','class':'pg-ingress-options'});
    var mode=pg.select([['auto','自动识别 LAN（推荐）'],['manual','指定逻辑网络或设备']],settings.interfaces?.length?'manual':'auto');
    mode.setAttribute('aria-label','LAN 接口选择');
    var labels=new Map(), values=[];
    var kindNames=new Map([['bridge','网桥'],['bridge-port','桥端口'],['vlan','VLAN'],['wifi','无线'],
        ['device','网络设备'],['point-to-point','点对点'],['tunnel','隧道'],['bond','链路聚合'],['static','静态地址']]);
    function describe() {
        if(!inventory){status.textContent='无法读取接口列表。草稿已保留，可以手动填写并重新核对。';return;}
        status.textContent=(mode.value==='auto'?inventory.automatic:values.map(value=>labels.get(value) || value+' · 未核对').join('，'))+
            (inventory.netifd===false?' · 暂时读不到逻辑网络。':'')+(inventory.zones===false?' · 暂时读不到防火墙分区。':'')+
            (inventory.truncated?' · 候选列表未全部展示，可按名称输入。':'');
    }
    var list=entries(settings,'接口',[['interfaces']],inventory?.limit || 128,true,rows=>{values=rows;describe();});
    function update(next) {
        inventory=next;labels.clear();choices.replaceChildren(E('option',{value:''},'从已识别的入口添加…'));
        var networks=E('optgroup',{label:'逻辑网络（跟随设备变更）'}), devices=E('optgroup',{label:'具体设备'});
        for(const item of next?.options || []) {
            var detail=item.device && item.device!==item.value?' → '+item.device:'';
            var link=item.ready?(item.carrier===false?' · 已启用，当前无载波':' · 已就绪'):' · 未就绪';
            var label=item.value+detail+' · '+(kindNames.get(item.kind) || item.kind)+link+
                (item.bridge?' · 属于网桥 '+item.bridge:'')+(item.uplink?' · 上联，请核对方向':'');
            labels.set(item.value,label);
            (item.value.startsWith('@')?networks:devices).appendChild(E('option',{value:item.value},label));
        }
        if(networks.children.length)choices.appendChild(networks);
        if(devices.children.length)choices.appendChild(devices);
        choices.disabled=!labels.size;
        describe();
    }
    var refresh=pg.button('刷新接口',async()=>update(await pg.call('interfaces').catch(()=>null)),'pg-action pg-refresh');
    choices.onchange=function(){list.pick(choices.value);choices.value='';};
    mode.onchange=function(){choices.hidden=list.element.hidden=mode.value==='auto';describe();};
    update(inventory);mode.onchange();
    return {
        elements:[pg.setting('LAN 接口',mode,'用 @lan、@guest 跟随逻辑网络，或填写具体设备名。多个入口可以混选。未全部就绪时可只保存。'),
            choices,list.element,status,refresh],
        read:function(main){
            if(mode.value==='auto'){main.interfaces=[];return;}
            list.read(main);
            if(!main.interfaces.length)throw new Error('请至少选择一个入口，或明确切换到自动识别 LAN。');
        }
    };
}

return view.extend({
    load:async function(){
        var [data,inventory]=await Promise.all([pg.call('gateway'),pg.call('interfaces').catch(()=>null)]);
        return Object.assign({},data,{inventory:inventory});
    },
    render:function(data){
        var settings=(data.values || {}).main || {}, fields={};
        function select(key,label,values,fallback,hint){
            var control=fields[key]=pg.select(values,settings[key] || fallback);
            control.id='pg-'+key;
            return pg.setting(label,control,hint);
        }
        var interfaces=ingress(settings,data.inventory);
        function devices(kind,title){return entries(settings,title,[[kind+'_ip','IP / 网段'],[kind+'_mac','MAC 地址']],128);}
        var include=devices('include','接管设备'), exclude=devices('exclude','排除设备');
        var bypass=entries(settings,'目的地址',[['bypass_destination']],128);
        var scope=fields.scope={value:settings.scope==='include'?'include':'all'};
        function setScope(value){scope.value=value;include.element.hidden=value==='all';}
        var modes=E('input',{type:'checkbox','aria-label':'仅接管指定设备',checked:scope.value==='include'?'':null,
            change:function(){setScope(modes.checked?'include':'all');}});
        setScope(scope.value);
        var dnsOptions=[['hijack','由 PassGo 统一解析（推荐）'],['original','使用设备原有 DNS']];
        var dns=[
            select('dns','DNS 处理方式',dnsOptions,'hijack','统一解析：处理选中设备的普通 DNS 查询；原有 DNS：保留设备设置，查询按流量规则处理。加密 DNS 不属于普通 53 端口查询。'),
            select('ipv6','IPv6 处理方式',[['capture','交给 PassGo 处理'],['block','拦截外网 IPv6'],['bypass','按原网络直连']],'capture','只影响选中设备。IPv6 仍需实际经过本路由器。')
        ];
        var recovery=select('failure','核心故障后',[['bypass','恢复原网络路径'],['block','阻止选中设备公网访问，保留 LAN 管理']],'bypass','主动停止始终恢复网络；未确认的接管变更在 90 秒后回滚到上次确认配置。');

        var gate=pg.writeGate();
        this.gate=gate;
        var confirmation=pg.confirmation(false,g=>gate.update(page,g));
        this.confirmation=confirmation;
        poll.add(confirmation.refresh,3);
        confirmation.refresh();
        this.fields=fields;
        this.draft=function(){
            var main={};
            Object.keys(fields).forEach(key=>{main[key]=fields[key].value;});
            [include,exclude,bypass].forEach(list=>list.read(main));
            interfaces.read(main);
            return JSON.stringify({values:{main:main}});
        };
        this.revision=data.revision;
        var page=pg.page('网关设置',null,[
            pg.section('局域网接管','接管经过本路由器并匹配设备范围的流量。',[
                ...interfaces.elements,
                pg.setting('仅接管指定设备',modes,'按 IP、网段或 MAC 地址匹配设备。排除列表始终生效。'),
                E('div',{'class':'pg-device-grid'},[include.element,exclude.element]),...dns]),
            pg.section('路由器本机',null,[
                pg.setting('本机代理入口',E('a',{'class':'pg-text-link',href:L.url('admin','services','passgo','profiles')},'配置入站与 TUN'),
                    '混合代理使用本机回环监听。局域网接管范围只针对转发设备。'),recovery]),
            pg.section('绕过设置','仅支持静态目的 IP 或网段。命中后不进入 TUN，不计核心上行预算或流量统计。',[bypass.element])
        ],confirmation.element,true);
        page.appendChild(E('div',{'class':'pg-actions'},[
            gate.button('保存并应用',()=>this.save(true),'cbi-button-apply pg-primary'),
            gate.button('只保存',()=>this.save(false),'cbi-button-save')
        ]));
        suggestions(page);
        return page;
    },
    save:async function(apply){
        if(this.saving) return;
        if(this.gate.blocked())throw new Error('当前接管尚未确认，请先确认或停止并恢复网络。');
        var fields=this.fields, revision=this.revision, draft=this.draft;
        var text=draft();
        this.saving=true;
        try {
            var plan=await pg.call('preview_gateway',[text,revision],['text','revision']);
            if(plan.revision!==revision || !/^[a-f0-9]{64}$/.test(plan.candidate || '') || typeof plan.preview!=='string' || !plan.preview) throw new Error('未取得候选网关计划，未提交。');
            if(this.gate.blocked() || this.fields!==fields || this.revision!==revision || draft()!==text) throw new Error('草稿已改变，请重新预览；未提交。');
            if(!window.confirm(plan.preview+'\n\n'+(apply?'保存并请求启动？启动后仍须确认接管。':'只保存配置，不改变当前接管？'))) return;
            var result=await pg.call('save_gateway',[text,String(apply),plan.candidate,revision],['text','apply','candidate','revision']);
            if(!/^[a-f0-9]{64}$/.test(result.revision || '')) throw new Error('未取得本次保存的版本，请重新读取核对，不要重复提交。');
            if(this.fields===fields && this.revision===revision) this.revision=result.revision;
            if(apply){this.confirmation.update({phase:'starting'});await this.confirmation.refresh();}
            pg.notice(result.code==='SAVED_RESTART_FAILED'?'配置文件已保存，但启动请求失败；请核对网关状态。':apply?'文件已保存并已请求启动；核验网络后请在 90 秒内确认。':'网关文件已保存；运行中的接管设置保持到下次应用。');
        } catch(e) {
            if(e.message==='GATEWAY_CONFLICT') throw new Error('网关配置已被其他编辑者更改；草稿保留，请核对后重新载入，未覆盖新版本。');
            if(e.message==='GATEWAY_PLAN_CHANGED') throw new Error('入口映射或接管方案已变化，未保存。请刷新接口后重新预览。');
            throw e;
        } finally { this.saving=false; }
    },
    handleSave:null,handleSaveApply:null,handleReset:null
});
