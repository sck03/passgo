'use strict';
'require view';
'require ui';
'require passgo as pg';
return view.extend({
    load:function(){return pg.call('gateway');},
    render:function(data){
        var settings=(data.values || {}).main || {}, fields={}, rows=[];
        function group(title,description){rows.push(E('h3',{},title));if(description)rows.push(E('p',{},description));}
        function field(key,label,control,hint){fields[key]=control;rows.push(E('div',{'class':'cbi-value'},[E('label',{'class':'cbi-value-title',for:'pg-'+key},label),E('div',{'class':'cbi-value-field'},[control,hint?E('div',{'class':'cbi-value-description'},hint):''])]));control.id='pg-'+key;}
        function list(key,label,hint){var value=settings[key] || [];if(!Array.isArray(value))value=[value];field(key,label,E('textarea',{'class':'cbi-input-textarea',rows:3,spellcheck:'false'},value.join('\n')),hint || '每行一个条目；最多 128 项。');}
        function select(key,label,values,fallback,hint){field(key,label,pg.select(values,settings[key] || fallback),hint);}
        group('接管范围','只影响经所选接口进入的转发流量。排除设备优先；LAN 管理地址、私网、链路本地和组播默认保留。');
        list('interfaces','接管入口接口','填写实际设备名，例如 br-lan；最多 8 个。');
        select('scope','客户端范围',[['include','仅选中设备'],['all','所选接口全部设备']],'include');
        list('include_ip','选中 IP／网段');list('include_mac','选中设备 MAC','MAC 用于直连二层设备；跨路由器时请使用 IP／网段。');
        list('exclude_ip','排除 IP／网段');list('exclude_mac','排除设备 MAC');
        list('bypass_destination','内核直连例外 IP／网段','静态 IP/CIDR 命中后由 nftables 直接走系统路由，不进入 PassGo TUN/核心，因此不计核心上行预算或流量统计；仅对已选客户端生效。按需少量配置，并在应用确认后验证。');
        group('DNS 与 IPv6','网关设置不修改 DHCP 或 RA。旁路由模式下，请确认所选客户端的 IPv4 与 IPv6 路由都经过本机。');
        select('dns','客户端 DNS',[['hijack','接管选中设备的 TCP／UDP 53'],['preserve','保留客户端解析器']],'hijack','接管后由核心决定直连或代理解析。加密 DNS 不属于 53 端口劫持范围。');
        select('ipv6','IPv6 转发',[['capture','与 IPv4 一并接管'],['block','阻止选中设备的公网 IPv6'],['bypass','明确绕过 IPv6']],'capture');
        group('故障恢复');select('failure','核心故障后',[['bypass','恢复原网络路径'],['block','阻止选中设备公网访问，保留 LAN 管理']],'bypass','主动停止始终恢复网络。未确认的接管变更在 90 秒后恢复上次已确认配置。');
        this.fields=fields;this.revision=data.revision;return E('div',{},[E('h2',{},'网关与设备'),E('div',{},rows)]);
    },
    save:function(apply){
        var self=this, main={}, fields=this.fields;
        Object.keys(fields).forEach(function(key){var c=fields[key];main[key]=c.tagName==='TEXTAREA'?c.value.split(/\s+/).filter(Boolean):c.value;});
        return pg.call('save_gateway',[JSON.stringify({values:{main:main}}),String(apply),this.revision],['text','apply','revision']).then(function(){ui.addNotification(null,E('p',{},apply?'配置校验通过并已提交启动请求。请在运行概览检查实际状态，并在 90 秒内确认。':'网关配置已保存；运行中的接管设置保持到下次应用。'));return pg.call('gateway').then(function(next){self.revision=next.revision;});});
    },
    handleSave:function(){return this.save(false);},handleSaveApply:function(){return this.save(true);},handleReset:null
});
