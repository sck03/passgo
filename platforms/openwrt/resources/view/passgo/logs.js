'use strict';
'require view';
'require poll';
'require passgo as pg';
return view.extend({
    load:function(){return pg.call('logs').catch(function(){return {text:''};});},
    render:function(data){
        var output=E('textarea',{rows:24,readonly:'',spellcheck:'false','class':'pg-control pg-log','aria-label':'PassGo 运行日志'},data.text || '暂无运行日志。');
        var status=E('p',{'class':'pg-log-status',role:'status'});
        var pending=false;
        async function refresh(){
            if(pending || document.hidden)return;
            pending=true;
            try {var value=await pg.call('logs');output.value=value.text || '暂无运行日志。';status.textContent='更新时间：'+new Date().toLocaleTimeString();}
            catch(error){status.textContent='日志读取失败：'+error.message;}
            finally{pending=false;}
        }
        poll.add(refresh,5);
        return pg.page('运行日志',null,[pg.section('运行日志','仅显示 PassGo 的最近日志，认证令牌会隐藏。',[
            E('div',{'class':'pg-actions'},[
                pg.button('刷新日志',refresh,'cbi-button cbi-button-neutral'),
                pg.button('滚动到底部',function(){output.scrollTop=output.scrollHeight;},'cbi-button cbi-button-neutral')
            ]),status,output
        ])]);
    },handleSave:null,handleSaveApply:null,handleReset:null
});
