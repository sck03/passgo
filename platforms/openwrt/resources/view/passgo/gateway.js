'use strict';
'require view';
'require form';
'require uci';
'require ui';
'require passgo as pg';
return view.extend({
    load:function(){return uci.load('passgo');},
    render:function(){
        var m=new form.Map('passgo','网关与设备','用于多人共享的主路由或旁路由。只影响符合下列范围的转发流量；LAN 管理地址、私网、链路本地和组播默认保留。');
        var s=m.section(form.NamedSection,'main','passgo');
        s.tab('scope','接管范围'); s.tab('dns','DNS 与 IPv6'); s.tab('recovery','故障恢复');
        var o=s.taboption('scope',form.DynamicList,'interfaces','接管入口接口','填写实际设备名，例如 br-lan；最多 8 个。'); o.rmempty=false;
        o.validate=function(_,v){return !v || /^[A-Za-z0-9_.-]{1,15}$/.test(v) || '接口名称无效';};
        o=s.taboption('scope',form.ListValue,'scope','客户端范围'); o.value('include','仅选中设备'); o.value('all','所选接口全部设备'); o.default='include';
        [['include_ip','选中 IP／网段'],['exclude_ip','排除 IP／网段']].forEach(function(row){
            var f=s.taboption('scope',form.DynamicList,row[0],row[1]); f.datatype='ipaddr';
            if(row[0]==='include_ip') f.depends('scope','include');
        });
        [['include_mac','选中设备 MAC'],['exclude_mac','排除设备 MAC']].forEach(function(row){
            var f=s.taboption('scope',form.DynamicList,row[0],row[1],'MAC 对应直连二层设备；跨其他路由器时请使用 IP／网段。'); f.datatype='macaddr';
            if(row[0]==='include_mac') f.depends('scope','include');
        });
        o=s.taboption('scope',form.DynamicList,'bypass_destination','额外绕过目标 IP／网段'); o.datatype='ipaddr';
        o=s.taboption('dns',form.ListValue,'dns','客户端 DNS'); o.value('hijack','接管选中设备的 TCP／UDP 53'); o.value('preserve','保留客户端解析器'); o.default='hijack';
        o.description='接管后由核心 DNS 规则决定直连或代理解析。加密 DNS 不属于 53 端口劫持范围。';
        o=s.taboption('dns',form.ListValue,'ipv6','IPv6 转发'); o.value('capture','与 IPv4 一并接管'); o.value('block','阻止选中设备的公网 IPv6'); o.value('bypass','明确绕过 IPv6'); o.default='capture';
        o=s.taboption('recovery',form.ListValue,'failure','核心故障后'); o.value('bypass','恢复原网络路径'); o.value('block','阻止选中设备公网访问，保留 LAN 管理'); o.default='bypass';
        o.description='主动停止始终恢复网络。修改接管范围后有 90 秒确认时间；未确认会恢复上次已确认配置。';
        this.map=m; return m.render();
    },
    handleSave:function(){return this.map.save();},
    handleSaveApply:function(){return this.map.save().then(function(){return uci.save();}).then(function(){return uci.apply();}).then(function(){return pg.call('apply');}).then(function(){ui.addNotification(null,E('p',{},'启动请求已提交，请前往运行概览检查实际状态，并在 90 秒内确认。'));});}
});
