'use strict';
'require view';
'require ui';
'require passgo as pg';
return view.extend({
    load:function(){return pg.call('gateway');},
    render:function(data){
        var settings=(data.values || {}).main || {}, fields={};
        function field(key,label,control,hint,wide){
            fields[key]=control;
            control.id='pg-'+key;
            return pg.field(label,control,hint,wide);
        }
        function list(key,label,hint,wide){
            var value=settings[key] || [];
            if(!Array.isArray(value))value=[value];
            return field(key,label,E('textarea',{'class':'cbi-input-textarea pg-control',rows:3,spellcheck:'false'},value.join('\n')),hint || '每行一个条目；最多 128 项。',wide);
        }
        function select(key,label,values,fallback,hint){
            var control=pg.select(values,settings[key] || fallback);
            control.className+=' pg-control';
            return field(key,label,control,hint,false);
        }

        var clients=[
            list('interfaces','接管入口接口','填写实际设备名，例如 br-lan；最多 8 个。',true),
            select('scope','客户端范围',[['include','仅选中设备'],['all','所选接口全部设备']],'include','“仅选中设备”按下方 IP／网段或 MAC 匹配。'),
            list('include_ip','选中 IP／网段','仅“仅选中设备”模式生效；每行一个 IP 或 CIDR。'),
            list('include_mac','选中设备 MAC','仅“仅选中设备”模式生效。MAC 用于直连二层设备；跨路由器请使用 IP／网段。')
        ];
        var excludes=[
            list('exclude_ip','排除 IP／网段','匹配设备优先于接管范围；每行一个 IP 或 CIDR。'),
            list('exclude_mac','排除设备 MAC','用于从已选范围中排除二层设备。')
        ];
        var bypass=list('bypass_destination','内核直连例外 IP／网段','仅静态 IP/CIDR。命中后由 nftables 按系统路由直连，不进入 TUN/核心；不计核心上行预算或流量统计，也不支持域名规则卸载。',true);
        var dns=[
            select('dns','客户端 DNS',[['hijack','接管选中设备的 TCP／UDP 53'],['original','保留原解析器，按普通流量路由'],['preserve','兼容：网关不改写，TUN 仍接管']],'hijack','保留原解析器不会绕过拒绝或 IPv6 阻断。加密 DNS 不属于 53 端口接管范围。'),
            select('ipv6','IPv6 转发',[['capture','与 IPv4 一并接管'],['block','阻止选中设备的公网 IPv6'],['bypass','明确绕过 IPv6']],'capture','旁路由模式下还需确认客户端的 IPv6 路由实际经过本机。')
        ];
        var recovery=select('failure','核心故障后',[['bypass','恢复原网络路径'],['block','阻止选中设备公网访问，保留 LAN 管理']],'bypass','主动停止始终恢复网络；未确认的接管变更在 90 秒后回滚到上次确认配置。');

        this.fields=fields;
        this.revision=data.revision;
        return pg.page('网关与设备','只管理经所选 LAN 接口进入的转发流量；设备范围、DNS 和 IPv6 设置不会自动修改 DHCP 或 RA。',[
            pg.section('入口与客户端','先选接口，再确定整段接管或按设备接管。LAN 管理地址、私网、链路本地和组播默认保留。',pg.grid(clients)),
            pg.section('排除设备','排除项优先级高于包含范围；保留值便于稍后切换接管范围。',pg.grid(excludes)),
            pg.section('内核直连例外','供少量、明确的静态目的地址使用；它与规则页中的核心 DIRECT 是不同路径。',bypass),
            pg.section('DNS 与 IPv6','仅覆盖本机实际接管到的客户端流量。',pg.grid(dns)),
            pg.section('故障恢复','选择核心意外退出时的安全策略；更改需在运行概览中继续确认。',recovery)
        ]);
    },
    save:async function(apply){
        if(this.saving) return;
        var fields=this.fields, revision=this.revision;
        function draft(){
            var main={};
            Object.keys(fields).forEach(function(key){var c=fields[key];main[key]=c.tagName==='TEXTAREA'?c.value.split(/\s+/).filter(Boolean):c.value;});
            return JSON.stringify({values:{main:main}});
        }
        var text=draft();
        this.saving=true;
        try {
            var plan=await pg.call('preview_gateway',[text,revision],['text','revision']);
            if(plan.revision!==revision || typeof plan.preview!=='string' || !plan.preview) throw new Error('未取得候选网关计划，未提交。');
            if(this.fields!==fields || this.revision!==revision || draft()!==text) throw new Error('草稿已改变，请重新预览；未提交。');
            if(!window.confirm(plan.preview+'\n\n'+(apply?'保存并请求启动？启动后仍须确认接管。':'只保存配置，不改变当前接管？'))) return;
            var result=await pg.call('save_gateway',[text,String(apply),revision],['text','apply','revision']);
            if(!/^[a-f0-9]{64}$/.test(result.revision || '')) throw new Error('未取得本次保存的版本，请重新读取核对，不要重复提交。');
            if(this.fields===fields && this.revision===revision) this.revision=result.revision;
            pg.notice(result.code==='SAVED_RESTART_FAILED'?'配置文件已保存，但启动请求失败；请核对网关状态。':apply?'文件已保存并已请求启动。请在运行概览检查实际状态，并在 90 秒内确认。':'网关文件已保存；运行中的接管设置保持到下次应用。');
        } catch(e) {
            if(e.message==='GATEWAY_CONFLICT') throw new Error('网关配置已被其他编辑者更改；草稿保留，请核对后重新载入，未覆盖新版本。');
            throw e;
        } finally { this.saving=false; }
    },
    handleSave:function(){return this.save(false);},handleSaveApply:function(){return this.save(true);},handleReset:null
});
