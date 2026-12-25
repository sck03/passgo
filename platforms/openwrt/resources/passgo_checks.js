'use strict';
'require baseclass';
'require passgo as pg';

// Only contact these services on an explicit click. Never execute provider scripts.
var providers=[
    ['DNSPod','https://ip.ddnspod.com/',text=>[text]],
    ['IPIP.NET','https://myip.ipip.net/',function(text){
        var m=/IP\s*[:：]\s*([^\s]+)\s+来自于\s*[:：]\s*(.*)/i.exec(text);
        return m?[m[1],m[2]]:[];
    }],
    ['IP.SB','https://api.ip.sb/geoip',function(text){
        var data=JSON.parse(text);
        return [data.ip,data.country,data.region,data.city,data.isp || data.organization];
    }],
    ['IPIFY','https://api.ipify.org/?format=json',text=>[JSON.parse(text).ip]]
];
var sites=[['百度搜索','www.baidu.com'],['网易云音乐','music.163.com'],['GitHub','github.com'],['YouTube','www.youtube.com']];

function address(value){
    if(typeof value!=='string' || value.length>45)return null;
    if(/^(?:\d{1,3}\.){3}\d{1,3}$/.test(value) && value.split('.').every(n=>String(Number(n))===n && Number(n)<=255))return value;
    if(/^[\da-f:]+$/i.test(value) && value.includes(':')){
        try{return new URL('https://['+value+']/').hostname.slice(1,-1);}catch(_){}
    }
    return null;
}
async function lookup(provider,signal){
    var response=await fetch(provider[1],{signal:signal,mode:'cors',redirect:'error',credentials:'omit',cache:'no-store',referrerPolicy:'no-referrer'});
    if(!response.ok){response.body?.cancel().catch(()=>{});return {error:'HTTP '+response.status};}
    var reader=response.body.getReader(),decoder=new TextDecoder(),text='',size=0;
    while(true){
        var part=await reader.read();
        if(part.done)break;
        if((size+=part.value.byteLength)>8192){reader.cancel().catch(()=>{});return {error:'响应过大'};}
        text+=decoder.decode(part.value,{stream:true});
    }
    try {
        var [raw,...place]=provider[2]((text+decoder.decode()).trim()),ip=address(raw);
        if(!ip)return {error:'地址格式无效'};
        var info=place.filter(v=>typeof v==='string' && v).map(v=>v.replace(/\s+/g,' ').trim());
        return {ip:ip,detail:Array.from(new Set(info)).join(' · ').slice(0,100)};
    } catch(_){return {error:'响应格式无效'};}
}
function visit(site,signal){
    // An opaque fetch response cannot distinguish an HTTP error from a usable resource.
    return new Promise(function(resolve){
        var img=new Image(),start=performance.now();
        function finish(result){
            img.onload=img.onerror=null;
            signal.removeEventListener('abort',abort);
            if(signal.aborted)img.removeAttribute('src');
            resolve(result);
        }
        function abort(){finish({error:'已取消'});}
        signal.addEventListener('abort',abort);
        img.referrerPolicy='no-referrer';
        img.onload=()=>finish({ms:Math.max(1,Math.round(performance.now()-start))});
        img.onerror=()=>finish({error:'图标加载失败'});
        img.src='https://'+site[1]+'/favicon.ico?pg='+Date.now();
    });
}
return baseclass.extend({
    create:function(){
        var active=null,hidden=false,finished=false;
        var summary=E('span',{'class':'pg-count',role:'status'},'尚未检查');
        function card(item,index,group){
            var value=E('strong',{},'—'),detail=E('small',{},'待检查');
            var title=E('div',{'class':'pg-check-name'},[item[0]]);
            if(group===sites)title.appendChild(E('span',{},index<2?'国内':'国外'));
            var node=E('div',{'class':'pg-check-card'},[title,value,detail]);
            return {item:item,node:node,put:function(state,label,note){
                node.setAttribute('data-state',state);value.textContent=label;detail.textContent=note;
            }};
        }
        var ips=providers.map(card),web=sites.map(card),cards=ips.concat(web);
        function display(){
            ips.forEach(function(c){
                var ip=c.result?.ip;
                if(!ip)return;
                var source=ips.find(x=>x.result?.ip===ip && x.result.detail);
                var family=ip.includes(':')?'IPv6':'IPv4';
                c.put('ip',hidden?'••••••••':ip,hidden?'地址与归属地已隐藏':source?.result.detail || family);
            });
        }
        function invalidate(){
            if(!active && !finished)return;
            if(active)active.forEach(controller=>controller.abort());
            active=null;finished=false;
            cards.forEach(c=>{c.result=null;c.put('idle','—','待检查');});
            summary.textContent='运行状态已变化，请重新检查';
        }
        async function run(){
            if(active)return;
            var job=active=new Set();
            finished=false;summary.textContent='检查中…';
            cards.forEach(c=>{c.result=null;c.put('pending','…','等待检查');});
            async function measure(c,check){
                if(active!==job)return;
                var controller=new AbortController(),timeout=setTimeout(()=>controller.abort(),8000);
                job.add(controller);c.put('pending','…','检查中');
                var result;
                try {result=await check(c.item,controller.signal);}
                catch(_){result={error:'网络或浏览器限制'};}
                finally {clearTimeout(timeout);job.delete(controller);}
                if(active!==job)return;
                if(controller.signal.aborted)result={error:'8 秒超时'};
                c.result=result;
                if(result.error)c.put('error',check===lookup?'查询失败':'未能确认',result.error);
                else if(result.ip)display();
                else c.put('ok',result.ms+' ms','可访问');
            }
            // Two workers per group so a slow lookup cannot block website checks.
            async function pair(group,check,start){
                await measure(group[start],check);
                await measure(group[start+2],check);
            }
            await Promise.all([pair(ips,lookup,0),pair(ips,lookup,1),pair(web,visit,0),pair(web,visit,1)]);
            if(active!==job)return;
            active=null;finished=true;
            function count(group){return group.filter(c=>c.result?.ms).length+'/2';}
            summary.textContent='国内 '+count(web.slice(0,2))+' · 国外 '+count(web.slice(2))+' · '+new Date().toLocaleTimeString();
            checkButton.textContent='重新检查';
        }
        var checkButton=pg.button('开始检查',run,'pg-action pg-refresh pg-primary',()=>!active);
        var privacy=pg.button('隐藏 IP',function(){
            hidden=!hidden;privacy.textContent=hidden?'显示 IP':'隐藏 IP';display();
        },'pg-action');
        function group(name,items,tools){
            return E('div',{'class':'pg-check-group'},[
                E('div',{'class':'pg-check-head'},[E('h3',{},name),tools]),
                E('div',{'class':'pg-check-grid'},items.map(c=>c.node))
            ]);
        }
        return {invalidate:invalidate,element:E('div',{'class':'pg-checks'},[
            E('div',{'class':'pg-check-panels'},[group('IP 地址',ips,privacy),group('访问检查',web,checkButton)]),
            E('div',{'class':'pg-check-head'},[E('span',{},'检查来源 · 当前浏览器'),summary]),
            E('p',{'class':'pg-help'},'点击后查询出口 IP 并计时加载网站图标。结果取决于本机网关和代理，不能代表旁路由自身或视频播放质量。')
        ])};
    }
});
