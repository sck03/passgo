'use strict';
'require view';
'require poll';
'require passgo as pg';
return view.extend({
    load:function(){return pg.status();},
    render:function(data){
        var output=E('div');
        function draw(value){
            var c=value.core || {}, rows=[E('tr',{'class':'tr'},['编号','节点','协议 / 承载','到节点 / 到目标','上传 / 下载','操作'].map(function(s){return E('th',{'class':'th'},s);}))];
            (c.flows || []).forEach(function(f){rows.push(E('tr',{'class':'tr'},[f.id,f.node,f.protocol+' / '+f.carrier,f.node_family+' / '+f.target_family,f.application_upload_bytes+' / '+f.application_download_bytes].map(function(s){return E('td',{'class':'td'},String(s));}).concat([E('td',{},pg.button('关闭',function(){return pg.call('close_flow',[String(f.id)],['id']);}))])));});
            while(output.firstChild)output.removeChild(output.firstChild);
            output.appendChild(E('table',{'class':'table'},rows));
            output.appendChild(E('h3',{},'最近原因码'));
            output.appendChild(E('pre',{},(c.events || []).map(function(e){return e.id+' · '+e.reason;}).join('\n') || '无事件'));
        }
        draw(data);poll.add(function(){if(document.hidden)return Promise.resolve();return pg.status().then(draw);},3);
        return E('div',{},[E('h2',{},'连接与诊断'),E('p',{},'默认不显示用户访问目标、域名和载荷。统计为本核心汇总，不推断设备身份。'),output,pg.button('更新核心规则',function(){return pg.call('update_rules').then(pg.confirmed);})]);
    },handleSaveApply:null,handleSave:null,handleReset:null
});
