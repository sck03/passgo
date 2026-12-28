'use strict';
'require baseclass';
'require passgo as pg';

// Check from the visible browser on demand or while the panel is open. Never execute provider scripts.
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
        var active=null,hidden=false,expanded=false,automatic=false,settle=0;
        var addressSchedule={due:0,interval:300000},siteSchedule={due:0,interval:60000};
        function schedule(state,group){
            var success=group.some(c=>c.result && !c.result.error);
            state.failures=success?0:Math.min(3,(state.failures || 0)+1);
            if(success)state.last={at:performance.now(),time:new Date().toLocaleTimeString()};
            state.due=performance.now()+state.interval*(2**state.failures)*(1+Math.random()*0.1);
        }
        function summarize(){
            function count(group){return group.filter(c=>c.result?.ms).length+'/2';}
            function last(state){
                return state.last?state.last.time+(performance.now()-state.last.at>=2*state.interval?'（已过期）':''):'尚无';
            }
            var next='国内 '+count(web.slice(0,2))+' · 国外 '+count(web.slice(2))+' · 网站上次成功 '+last(siteSchedule)+
                (hidden?' · IP 查询暂停':' · IP 上次成功 '+last(addressSchedule));
            if(summary.textContent!==next)summary.textContent=next;
        }
        function cancel(){
            var job=active;active=null;
            if(job){
                job.forEach(controller=>controller.abort());
                cards.forEach(c=>{if(!c.result)c.put('idle','—','已暂停');});
                summary.textContent='检测已暂停';
            }
            checkButton.disabled=false;
        }
        function detach(){
            expanded=false;
            document.removeEventListener('visibilitychange',tick);
            cancel();
        }
        function tick(){
            if(element.isConnected===false){detach();return;}
            if(!expanded || document.hidden){if(document.hidden)cancel();return;}
            if(active)return;
            if(siteSchedule.last || addressSchedule.last)summarize();
            if(!automatic || performance.now()<settle)return;
            var now=performance.now();
            if(now>=siteSchedule.due || (!hidden && now>=addressSchedule.due))
                return run(!hidden && now>=addressSchedule.due,now>=siteSchedule.due);
        }
        function toggle(event){
            expanded=event.currentTarget.open;
            if(!expanded){detach();return;}
            document.addEventListener('visibilitychange',tick);
            settle=0;
            return tick();
        }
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
            cancel();
            settle=performance.now()+1500;
            for(var state of [addressSchedule,siteSchedule]){state.due=0;state.failures=0;state.last=null;}
            cards.forEach(c=>{c.result=null;c.put('idle','—','待检查');});
            summary.textContent='运行状态已变化，请重新检查';
        }
        async function run(includeIp=true,includeWeb=true){
            if(active || document.hidden || element.isConnected===false)return;
            includeIp=includeIp && !hidden;
            checkButton.disabled=true;
            var job=active=new Set();
            summary.textContent='检查中…';
            (includeIp?ips:[]).concat(includeWeb?web:[]).forEach(c=>{c.result=null;c.put('pending','…','等待检查');});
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
            var tasks=[];
            if(includeIp)tasks.push(pair(ips,lookup,0),pair(ips,lookup,1));
            if(includeWeb)tasks.push(pair(web,visit,0),pair(web,visit,1));
            await Promise.all(tasks);
            if(active!==job)return;
            active=null;checkButton.disabled=false;
            if(includeIp)schedule(addressSchedule,ips);
            if(includeWeb)schedule(siteSchedule,web);
            summarize();
            checkButton.textContent='重新检查';
        }
        var checkButton=pg.button('开始检查',run,'pg-action pg-refresh pg-primary',()=>!active);
        var privacy=pg.button('隐藏 IP',function(){
            cancel();hidden=!hidden;addressSchedule.due=0;privacy.textContent=hidden?'显示 IP':'隐藏 IP';display();
            if(siteSchedule.last || addressSchedule.last)summarize();
        },'pg-action');
        var auto=pg.button('开启自动刷新',function(){
            automatic=!automatic;
            auto.textContent=automatic?'暂停自动刷新':'开启自动刷新';
            if(automatic)return tick();
            cancel();
        },'pg-action');
        function group(name,items,tools){
            return E('div',{'class':'pg-check-group'},[
                E('div',{'class':'pg-check-head'},[E('h3',{},name),tools]),
                E('div',{'class':'pg-check-grid'},items.map(c=>c.node))
            ]);
        }
        var element=E('div',{'class':'pg-checks'},[
            E('div',{'class':'pg-check-panels'},[group('IP 地址',ips,privacy),group('访问检查',web,checkButton)]),
            E('div',{'class':'pg-check-head'},[E('span',{},'检查来源 · 当前浏览器'),summary,auto]),
            E('p',{'class':'pg-help'},'默认手动检查。开启自动刷新后，网站图标约每分钟、出口 IP 约每 5 分钟刷新。隐藏 IP 暂停地址查询，收起或切至后台暂停检测。结果仅反映本浏览器的访问情况。')
        ]);
        return {invalidate:invalidate,toggle:toggle,tick:tick,element:element};
    }
});
