'use strict';
'require view';
'require poll';
'require passgo as pg';
return view.extend({
    load: function() { return pg.status(); },
    render: function(data) {
        var content = E('div'), diagnostics=E('div');
        function draw(value) {
            var c=value.core || {}, g=value.gateway || {};
            dom(content, [pg.table([
                ['核心状态', value.core ? (c.running ? '运行中' : '已停止') : '状态未知'], ['网关接管', g.phase || 'stopped'],
                ['待确认时间', g.pending ? g.pending + ' 秒，超时恢复上次确认配置' : '无待确认变更'],
                ['核心配置 / 凭据', (g.configured ? '已导入' : '未导入') + ' / ' + (g.credentials ? '已保存' : '未保存')],
                ['出站模式', c.outbound_mode], ['节点 / 协议策略', (c.node_strategy || '—') + ' / ' + (c.protocol_strategy || '—')],
                ['到节点地址族', c.node_family], ['活动连接', (c.flows || []).length],
                ['订阅更新', c.subscription_configured ? (c.subscription_update_status || '已配置') : '未配置'],
                ['应用上传 / 下载', (c.application_upload_bytes || 0) + ' / ' + (c.application_download_bytes || 0) + ' B'],
                ['共享上行限额', c.upload_bytes_per_second == null ? '—' : c.upload_bytes_per_second + ' B/s']
            ])]);
        }
        function dom(node, nodes) { while(node.firstChild) node.removeChild(node.firstChild); nodes.forEach(function(n){node.appendChild(n);}); }
        draw(data);
        poll.add(function() { if (document.hidden) return Promise.resolve(); return pg.status().then(draw); }, 3);
        return E('div', {}, [E('h2', {}, 'PassGo · 运行概览'), E('p', {}, '旁路由只处理经所选接口、符合设备范围的流量。路由器自身出站保持系统网络路径。'), content,
            E('div', {'class':'cbi-page-actions'}, [pg.button('依赖与恢复诊断',function(){return pg.call('diagnostics').then(function(d){dom(diagnostics,[pg.table(Object.keys(d.dependencies || {}).map(function(k){return[k,d.dependencies[k]?'已安装':'缺少'];}).concat([['拥有状态',d.phase],['回滚待确认',d.rollback_pending],['作用范围',d.capture_scope]]))]);});}), diagnostics, ' ', pg.button('启动', function(){return pg.call('start');}), ' ', pg.button('停止并恢复网络', function(){return pg.call('stop');}), ' ', pg.button('确认本次网关配置', function(){return pg.call('confirm').then(pg.confirmed);}, 'cbi-button-positive')])]);
    }, handleSaveApply:null, handleSave:null, handleReset:null
});
