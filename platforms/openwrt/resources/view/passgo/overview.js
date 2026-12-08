'use strict';
'require view';
'require poll';
'require passgo as pg';
return view.extend({
    load: function() { return pg.status().catch(function(){return {};}); },
    render: function(data) {
        var content = E('div'), diagnostics=E('div'), cells=[], lastConfirmed='尚未确认';
        function draw(value) {
            var c=value.core || {}, g=value.gateway || {};
            if(value.core) lastConfirmed=new Date().toLocaleTimeString();
            var rows=[
                ['核心状态', value.core ? (c.running ? '运行中' : '已停止') : '状态未知'], ['网关接管', g.phase || '状态未知'],
                ['最近核心确认', lastConfirmed],
                ['文件 / 核心 / 系统接管', (g.configured?'文件已保存':'文件未保存')+' / 核心代数 '+(c.generation||'未知待核对')+' / '+(g.phase||'未知待核对')],
                ['包入口拒绝分类', JSON.stringify(c.resources && c.resources.udp_ingress && c.resources.udp_ingress.packet_rejections || {})],
                ['待确认时间', g.pending ? g.pending + ' 秒，超时恢复上次确认配置' : '无待确认变更'],
                ['核心配置 / 凭据', (g.configured ? '已导入' : '未导入') + ' / ' + (g.credentials ? '已保存' : '未保存')],
                ['出站模式', c.outbound_mode], ['节点 / 协议策略', (c.node_strategy || '—') + ' / ' + (c.protocol_strategy || '—')],
                ['到节点地址族', c.node_family], ['活动连接', (c.flows || []).length],
                ['协商上限', c.resources ? c.resources.limits : '未知'],
                ['实现范围', c.resources && c.resources.capabilities ? Object.keys(c.resources.capabilities).sort().map(function(k){return c.resources.capabilities[k];}).join('\n') : '未知'],
                ['本机 UDP 入口丢弃', c.resources && c.resources.udp_ingress ? c.resources.udp_ingress.packets+' 包 / '+c.resources.udp_ingress.bytes+' B；队列满 '+c.resources.udp_ingress.queue_full+'，队列关闭 '+c.resources.udp_ingress.queue_closed+'，关联上限 '+c.resources.udp_ingress.flow_limit+'，DNS 名额 '+c.resources.udp_ingress.dns_limit : '未知'],
                ['资源占用', c.resources ? '业务 '+c.resources.flows_used+'/'+c.resources.flows_limit+'（含建连），测速 '+c.resources.measurements_used+'/'+c.resources.measurements_limit+'，配置操作 '+c.resources.commands_used+'/'+c.resources.commands_limit : '未知'],
                ['订阅更新', c.subscription_configured ? (c.subscription_update_status || '已配置') : '未配置'],
                ['应用上传 / 下载', (c.application_upload_bytes || 0) + ' / ' + (c.application_download_bytes || 0) + ' B'],
                ['共享上行限额', c.upload_bytes_per_second == null ? '—' : c.upload_bytes_per_second + ' B/s'],
                ['FakeIP 映射', c.fake_ip ? (c.fake_ip.used==null?'未知':c.fake_ip.used)+' / '+c.fake_ip.capacity+' · '+c.fake_ip.state : '未启用或未知']
            ];
            if(!cells.length) content.appendChild(E('table',{'class':'table'},rows.map(function(r){var cell=E('td',{'class':'td'});cells.push(cell);return E('tr',{'class':'tr'},[E('th',{'class':'th'},r[0]),cell]);})));
            rows.forEach(function(r,i){var text=String(r[1]==null?'—':r[1]);if(cells[i].textContent!==text)cells[i].textContent=text;});
        }
        function dom(node, nodes) { while(node.firstChild) node.removeChild(node.firstChild); nodes.forEach(function(n){node.appendChild(n);}); }
        draw(data);
        poll.add(function() { if (document.hidden) return Promise.resolve(); return pg.status().then(draw).catch(function(){draw({});}); }, 3);
        return E('div', {}, [E('h2', {}, 'PassGo · 运行概览'), E('p', {}, '旁路由只处理经所选接口、符合设备范围的流量。路由器自身出站保持系统网络路径。'), content,
            E('div', {'class':'cbi-page-actions'}, [pg.button('依赖与恢复诊断',function(){return pg.call('diagnostics').then(function(d){dom(diagnostics,[pg.table(Object.keys(d.dependencies || {}).map(function(k){return[k,d.dependencies[k]?'已安装':'缺少'];}).concat([['拥有状态',d.phase],['核心可执行',d.core_available],['TUN 设备',d.tun_available],['fw4 就绪',d.fw4_ready],['本实例转发规则（应为 2）',d.owned_forward_rules],['捕获表归属确认',d.capture_owned],['双栈策略路由规则',d.policy_rules_intact],['回滚待确认',d.rollback_pending],['最近恢复原因',d.last_recovery_reason || 'NONE'],['作用范围',d.capture_scope]]))]);});}), diagnostics, ' ', pg.button('启动', function(){return pg.call('start');}), ' ', pg.button('停止并恢复网络', function(){return pg.call('stop');}), ' ', pg.button('确认本次网关配置', function(){return pg.call('confirm').then(pg.confirmed);}, 'cbi-button-positive')])]);
    }, handleSaveApply:null, handleSave:null, handleReset:null
});
