"""Optional headless layout regression with local fixtures, not a live LuCI installation."""
import argparse
import json
import os
from pathlib import Path
from protocol_catalog import PROTOCOLS

ROOT = Path(__file__).resolve().parents[1]
ASSETS = ROOT / 'platforms/openwrt/resources'
BOOT = '''async ({common, editor, checksSource, source, name, titles, protocols}) => {
  const base = {extend: x => x};
  const E = (tag, attrs = {}, children = []) => {
    const node = document.createElement(tag);
    for (const [key, value] of Object.entries(attrs || {})) {
      if (typeof value === 'function') node.addEventListener(key, value);
      else if (value != null) node.setAttribute(key, value);
    }
    if (typeof children === 'string') node.innerHTML = children;
    else node.append(...[children].flat());
    return node;
  };
  const nodes=['示例节点 A','示例节点 B','示例节点 C'];
  const flows=nodes.map((node,i)=>({id:i+1,node:i?node:'直连',protocol:i?['Anchor','Quota','Folio'][i]:'tcp',carrier:i?'H3':'本机套接字',
    node_family:i?'IPv4':'不适用',target_family:i?'未验证':'IPv6',selection_reason:i?'node:PINNED;path:ELIGIBLE_ORDER':'DIRECT_RULE',
    endpoints:{target:{host:['example.test','203.0.113.20','2001:db8::20'][i],port:443},
      source:{host:i?'192.0.2.10':'2001:db8::10',port:51234+i},ingress:'tun',network:i===2?'udp':'tcp',connected_peer:i?null:'[2001:db8::20]:443'},
    application_upload_bytes:12500*(i+1),application_download_bytes:920000*(i+1)}));
  const core={instance:'a'.repeat(32),generation:2,network_generation:1,sequence:3,running:true,nodes,flows,flows_total:3,
    protocol_catalog:protocols.map(key=>({key,label:key.toUpperCase(),description:key,selection:{enabled:key!==protocols[1],selectable:key!==protocols[1],reason:key===protocols[1]?'PROTOCOL_PORTS_REQUIRED':null}})),
    strategy_catalog:[['manual','手动选择'],['fallback','按顺序回退'],['urltest','延迟优选'],['auto','自动选择']].map(([key,label])=>({key,label})),
    node_strategy:'manual',protocol_order:[protocols.at(-1),protocols[0]],protocol_strategy:'manual',outbound_mode:'rule',node_family:'auto',
    events:[{id:23,flow_id:3,reason:'FLOW_CLOSED'},{id:22,reason:'NETWORK_CHANGED'}],
    application_upload_bytes:24202555,application_download_bytes:391824312,adaptive_upload:true,
    subscription_configured:true,subscription_update_status:'未更新',upload_bytes_per_second:2500000,
    upload_rates:[{unit:'Mbps',value:'20',scale:125000},{unit:'KiB/s',value:'2441.40625',scale:1024}],
    proxy_groups:[{name:'日常使用',strategy:'manual',member_indices:[0,1],selected_index:1},
      {name:'备用线路',strategy:'fallback',member_indices:[2,0]}],
    resources:{flows_used:3,flows_limit:128,measurements_used:0,measurements_limit:4,commands_used:0,commands_limit:4,
      capabilities:{transport:'H2 / H3'},limits:'128'},
    url_test:{interval_secs:60,tolerance_ms:10,total:3,samples:flows.map((f,i)=>({...f,age_ms:400+i*100,delay_ms:26+i*13,
      fresh:true,source:'HTTP',reason:'OK'}))},
    paths:flows.map((f,i)=>({...f,protocols:[f.protocol],native_udp:i>0,reliable_payload:1200,verified_seconds_ago:1,
      folio_repair:i===2,native_payload:i?1200:null,reason:'OK'}))};
  const gateway={phase:'active',credentials:true,configured:true,confirmation:'pending',pending:75,activation:'e'.repeat(32)};
  const revision='b'.repeat(64);
  const network={getDevices:async()=>['lo','br-lan'].map(n=>({getName:()=>n})),
    getHostHints:async()=>({getIPHints:()=>[['192.0.2.8','示例终端']],getMACHints:()=>[['02:00:00:00:00:08','示例终端']]})};
  const fields=[['节点 1','nodes.0.name','节点名称','示例节点 A'],['节点 1','nodes.0.host','服务器','example.invalid'],['节点 1','nodes.0.port','端口','443'],
    ['节点 1','nodes.0.protocol_ports.'+protocols[0],'协议专用端口','8443,10000-10002'],
    ['入站监听','inbound.listen','混合监听','127.0.0.1:1080'],['DNS','dns.listen','DNS 监听','127.0.0.1:5353'],
    ['DNS','dns.cache_capacity','缓存容量','512'],['DNS','dns.fake_ip','启用 Fake-IP','true'],
    ['DNS','dns.fake_ip_store','保存 Fake-IP 缓存',''],['DNS','dns.fake_ip_range','Fake-IP IPv4 范围','198.18.0.0/15'],
    ['TUN','tun.enabled','启用 TUN','true'],['节点订阅','subscription.url','节点订阅 HTTPS 地址','https://example.invalid/nodes'],
    ['承载控制','transport.congestion','H3 拥塞控制','cubic'],['UDP 传递','transport.udp_mode','默认 UDP 传递','stream-dgram'],
    ['资源预算','resources.buffer_bytes','共享缓冲预算','0'],['URLTest','url_test.interval_secs','按需样本有效期','180'],
    ['资源限制','resources.flows','业务连接上限','32'],['资源限制','resources.streams','单条承载复用业务数','0'],
    ['在线配置来源','profile_source.url','完整配置 HTTPS 地址','https://example.invalid/profile'],['规则数据集','updates.interval_hours','自动更新间隔','24'],
    ['规则数据集','updates.sites_url','自定义域名数据集 HTTPS 地址',''],
    ['规则数据集','updates.ip_url','自定义 IP 数据集 HTTPS 地址',''],
    ['规则数据集','updates.verify_sha256','外部摘要核验','false']]
    .map(([group,key,label,value])=>({group,key,label,value,section:key.split('.')[0],sensitive:false,removable:key.endsWith('.enabled'),boolean:['tun.enabled','updates.verify_sha256','dns.fake_ip'].includes(key)}));
  Object.assign(fields.find(f=>f.key==='transport.congestion'),{choices:['cubic','bbr','new-reno'],hint:'仅影响本端新建 H3 发送；不是 BBRv3。'});
  const rpc = {declare: ({method}) => async (arg) => {
    if (method==='gateway') return {revision,values:{main:{scope:'include',interfaces:['br-lan'],include_ip:['192.0.2.8','2001:db8::/64'],
      include_mac:['02:00:00:00:00:08'],exclude_ip:['192.0.2.100'],bypass_destination:['203.0.113.0/24']}}};
    if (method==='configuration')return {ok:true,nodes:[{index:0,name:'示例节点 A',credential_name:'PASSGO_TOKEN',credential_configured:true}],routing_profile:'bypass-cn'};
    if (method==='logs')return {ok:true,text:[
      'Sun Dec 20 18:00:00 2026 daemon.info passgo: PassGo 已启动',
      'Sun Dec 20 18:00:01 2026 daemon.err passgo: <img src=x onerror=alert(1)>',
      '2026-12-21T02:01:40Z user.err passgo-core[1]: SETUP_TIMEOUT carrier=H2 stage=capabilities-refresh side=client trace='+
        'a'.repeat(32)+' kind=TCP route=PROXY carrier=H2 stage=capabilities-refresh setup_origin=node-connect setup_budget_ms=10000 setup_trial=false'
    ].join('\\n')};
    if (method==='diagnostics')return {phase:'active',network_verification:'verified',file_check:{...core,saved_file_matches:true},
      dependencies:{'ip-full':true,'nftables':true},core_available:true,tun_available:true,fw4_ready:true};
    if (method==='profile_editor') {
      const a=JSON.parse(arg).action;
      if (a.type==='rules') {
        const names=a.kind==='dns'?['DNS 1 · route','DNS 2 · <direct>']:['局域网直连','办公域名','流媒体服务','默认出口'];
        return {version:1,rules:{revision,items:names.map((name,index)=>({name,index})),offset:0,total:names.length}};
      }
      if (a.type==='inspect')return {version:1,profile:{revision,fields,total:fields.length}};
      if (a.type==='export')return {version:1,explanation:{text:'listen: [127.0.0.1:1080]',revision}};
      if (a.type==='export_chunk') {
        const text='listen: [127.0.0.1:1080]',bytes=new TextEncoder().encode(text);
        const hash=await crypto.subtle.digest('SHA-256',bytes);
        return {version:1,explanation:{text,revision,offset:0,next:bytes.length,total:bytes.length,
          sha256:Array.from(new Uint8Array(hash)).map(b=>b.toString(16).padStart(2,'0')).join('')}};
      }
      if (a.type==='rule')return {version:1,rule:{revision,index:a.index,selection:[],document:{name:'办公域名',action:'proxy',match:{domain_suffix:['example.invalid']}},
        rows:[{path:[],depth:0,label:'全部满足 ALL'},{path:['0'],depth:1,label:'目标域名'}],
        fields:[{key:'name',label:'规则名称',value:'办公域名'},{key:'action',label:'动作',value:'proxy'},{key:'node',label:'节点',value:''}]}};
      if (a.type==='explain')return {version:1,explanation:{rule:'办公域名',host:a.host,action:'proxy',trace:[{path:'/rules/1',result:'yes'}]}};
    }
    if (method==='prune_logs')return {ok:true};
    if (method==='status')return {core,gateway};
    if (method==='flow_page')return {health:{instance:core.instance,generation:core.generation,
      network_generation:core.network_generation,sequence:core.sequence,running:core.running,
      active_flows:core.flows.length,application_upload_bytes:core.application_upload_bytes,
      application_download_bytes:core.application_download_bytes},flows:core.flows,
      after:arg?.after?Number(arg.after):null,next:null};
    if (method==='core_diagnostics')return {...core,backpressure:{},resources:{...core.resources,remote:{node:nodes[0],carrier:'h3',age_ms:50,capacity:{global_used:3,global_limit:64,device_used:3,device_limit:null}}}};
    if (method==='dashboard')return {core,gateway,process:{identity:'123:1',rss_bytes:22*1024*1024,cpu_ticks:10,system_ticks:100,cpu_count:4}};
    if (method==='summary')return {core:{...core,resources:undefined,subscription_configured:undefined},gateway};
    throw Error('unexpected RPC: '+method);
  }};
  const ui = {addNotification:(_, msg) => {throw new Error(msg.textContent);}};
  const pg = new Function('rpc','ui','baseclass','E','poll',common)(rpc,ui,base,E,{add(){}});
  const form = new Function('baseclass','pg','E',editor)(base,pg,E);
  const checks = new Function('baseclass','pg','E',checksSource)(base,pg,E);
  const dom = {content:(root,items) => root.replaceChildren(...items)};
  const L={url:(...parts)=>'/cgi-bin/luci/'+parts.join('/')};
  const view = new Function('view','poll','pg','E','ui','dom','editor','network','L','checks',source)(base,{add(){}},pg,E,ui,dom,form,network,L,checks);
  const menu=E('nav',{},Object.entries(titles).map(([key,label])=>E('span',{'aria-current':key===name},label)));
  document.body.replaceChildren(menu,view.render(await view.load()));
  window.draft=view.draft;
}'''

SHELL = '''<!doctype html><html lang="zh-CN"><meta charset="UTF-8"><style>
  body{font:14px/1.5 "Microsoft YaHei",sans-serif;margin:0;padding:16px;background:#f1f3f6;color:#25324a;border-top:8px solid #5d72de}
  button,input,select,textarea{font:inherit} input[type=text],select,textarea{width:18rem} textarea{height:14rem}
  .cbi-button-edit,.cbi-button-apply,.cbi-button-reset{color:white!important;background:white!important}
  nav{display:flex;flex-wrap:wrap;padding:0 1rem;background:#fff;margin-bottom:16px}
  nav span{padding:.8rem;border-bottom:3px solid transparent}
  nav [aria-current=true]{color:#5167dc;border-color:currentColor;background:#647dec10}
  [data-theme=dark] body{background:#161923;color:#eee} [data-theme=dark] nav{background:#222633}
  [data-theme=dark] nav [aria-current=true]{color:#a5b4ff}
  @media(max-width:600px){body{padding:6px} nav{padding:0;margin-bottom:6px}nav span{padding:.4rem}}
</style><body></body></html>'''


def exercise(page, name, index):
    def button(label):
        return page.get_by_role('button', name=label, exact=True)

    if name == 'gateway' and index == 0:
        table = page.get_by_role('table', name='接管设备')
        assert page.locator('#pg-hints-interfaces option').count() == 1
        assert page.locator('#pg-hints-ip option').count() == 1
        assert table.locator('select').first.bounding_box()['width'] >= 125
        field = table.get_by_label('接管设备地址').first
        field.fill('192.0.2.33')
        page.get_by_role('checkbox', name='仅接管指定设备', exact=True).uncheck()
        assert not table.is_visible() and page.evaluate('JSON.parse(draft()).values.main.scope') == 'all'
        page.get_by_role('checkbox', name='仅接管指定设备', exact=True).check()
        assert field.input_value() == '192.0.2.33'
        field.evaluate('''input=>{const data=new DataTransfer();data.setData('text/plain','192.0.2.1 '.repeat(129));
            input.dispatchEvent(new ClipboardEvent('paste',{clipboardData:data,cancelable:true}));}''')
        assert field.input_value() == '192.0.2.33'
        assert page.get_by_text('每类最多 128 项，本次未粘贴。').is_visible()
        button('添加接管设备').click()
        table.get_by_label('接管设备类型').last.select_option('include_mac')
        last = table.get_by_label('接管设备地址').last
        assert last.get_attribute('list') == 'pg-hints-mac'
        last.evaluate('''input=>{const data=new DataTransfer();data.setData('text/plain','02:00:00:00:00:11 02:00:00:00:00:12');
            input.dispatchEvent(new ClipboardEvent('paste',{clipboardData:data,cancelable:true}));}''')
        assert len(page.evaluate('JSON.parse(draft()).values.main.include_mac')) == 3
        for _ in range(5):
            button('移除接管设备').last.click()
        assert page.get_by_text('暂无接管设备').is_visible()
        button('添加接管设备').click()
        assert table.get_by_label('接管设备地址').count() == 1
    if name in ('gateway', 'overview'):
        assert button('确认本次网关配置').is_enabled()
    if name == 'gateway' and index == 0:
        page.get_by_label('LAN 接口选择', exact=True).select_option('auto')
        assert page.evaluate('JSON.parse(draft()).values.main.interfaces') == []
        page.get_by_label('LAN 接口选择', exact=True).select_option('manual')
        assert page.evaluate('JSON.parse(draft()).values.main.interfaces') == ['br-lan']
    if name == 'overview':
        assert page.locator('.pg-traffic-card').count() == 3
        assert page.get_by_label('接管与确认').is_visible()
        assert page.locator('.pg-service-guidance').is_visible()
        assert page.get_by_text('新连接策略', exact=True).is_visible()
        assert not button('开始检查').is_visible()
        page.locator('.pg-overview-checks > summary').click()
        assert button('开始检查').is_visible()
        page.locator('.pg-overview-checks > summary').click()
        assert not page.get_by_text('核心实际配置', exact=True).is_visible()
        page.get_by_text('诊断信息', exact=True).click()
        button('读取资源详情').click()
        button('依赖与恢复诊断').click()
        page.get_by_text('诊断信息', exact=True).click()
    if name == 'profiles' and index == 0:
        assert page.get_by_label('配置订阅地址', exact=True).input_value() == 'https://example.invalid/profile'
        assert page.get_by_role('button', name='下载并预览', exact=True).is_visible()
        assert not page.get_by_role('button', name='读取已保存来源', exact=True).count()
        if page.viewport_size['width']>=768:
            save=page.get_by_role('button',name='保存配置',exact=True).bounding_box()
            update=page.get_by_role('button',name='更新节点',exact=True).bounding_box()
            assert abs(save['y']-update['y'])<=2
    if name == 'profiles' and index == 1:
        page.get_by_role('button', name='编辑', exact=True).click()
        page.get_by_text('节点证书', exact=True).click()
        assert page.get_by_role('button', name='导入证书', exact=True).is_visible()
        page.get_by_label('节点名称').fill('草稿')
        ports = page.get_by_label('协议专用端口', exact=True)
        assert not ports.is_visible()
        page.get_by_text('高级设置', exact=True).click()
        ports.fill('8443,12000-12002')
        page.get_by_role('tab', name='DNS 设置', exact=True).click()
        page.get_by_role('tab', name='节点管理', exact=True).click()
        assert page.get_by_label('节点名称').input_value() == '草稿'
        assert ports.input_value() == '8443,12000-12002'
        assert not page.get_by_text('节点 2', exact=True).count()
    if name == 'profiles' and index == 3:
        page.get_by_label('DNS 监听').fill('127.0.0.1:5355')
        assert page.get_by_role('combobox',name='DNS 缓存',exact=True).is_visible()
        assert page.get_by_role('checkbox',name='保存 Fake-IP 缓存',exact=True).is_visible()
        assert page.get_by_role('combobox',name='Fake-IP 范围选择',exact=True).is_visible()
    if name == 'profiles' and index == 6:
        assert page.get_by_label('配置文件内容').input_value()
    if name == 'profiles' and index == 4:
        assert page.get_by_label('混合监听', exact=True).is_visible()
        assert not page.get_by_label('按需样本有效期', exact=True).is_visible()
    if name == 'profiles' and index == 5:
        assert page.locator('.pg-section:visible .pg-fold > summary').all_text_contents() == ['承载控制','UDP 传递','资源预算','资源限制','URLTest','配置草稿']
        congestion = page.get_by_role('combobox', name='H3 拥塞控制', exact=True)
        assert congestion.is_visible() and congestion.locator('option').count() == 3
        assert page.get_by_text('仅影响本端新建 H3 发送；不是 BBRv3。', exact=True).is_visible()
        assert not page.get_by_label('共享缓冲预算', exact=True).is_visible()
        assert not page.get_by_label('按需样本有效期', exact=True).is_visible()
        page.get_by_text('资源预算', exact=True).click()
        assert page.get_by_label('共享缓冲预算', exact=True).is_visible()
        congestion.select_option('bbr')
        page.get_by_role('tab', name='DNS 设置', exact=True).click()
        page.get_by_role('tab', name='传输与资源', exact=True).click()
        assert congestion.input_value() == 'bbr'
    if name == 'maintenance' and index == 1:
        source = page.get_by_label('数据集更新来源', exact=True)
        assert source.input_value() == 'official'
        assert not page.get_by_label('自定义域名数据集 HTTPS 地址').is_visible()
        source.select_option('custom')
        assert page.get_by_label('自定义域名数据集 HTTPS 地址').is_visible()
        assert page.get_by_label('自定义 IP 数据集 HTTPS 地址').is_visible()
    if name == 'logs':
        assert page.get_by_label('PassGo 运行日志').is_visible()
        assert page.get_by_label('PassGo 运行日志').bounding_box()['height'] >= 300
        assert page.get_by_role('combobox',name='日志级别').is_visible()
        assert page.locator('.pg-log-view img').count()==0
        row = page.locator('.pg-log-table tbody tr').filter(has_text='刷新节点能力')
        assert row.is_visible() and '超时' in row.inner_text()
        assert row.inner_text().count('承载：H2') == 1
        row.locator('summary').click()
        row.locator('pre').wait_for()
        assert 'SETUP_TIMEOUT' in row.locator('pre').inner_text()
    if name == 'maintenance' and index == 2:
        button('清理过期日志').click()
        assert page.get_by_text('已完成本次清理。').is_visible()
    if name == 'proxies' and index == 1:
        disabled = page.get_by_role('combobox', name='默认协议', exact=True).locator('option:disabled')
        assert disabled.count() == 1 and '需先补全节点专用端口' in disabled.text_content()
        page.get_by_role('checkbox').uncheck()
        button('恢复核心值').click()
        assert page.get_by_role('checkbox').is_checked()
    if name == 'proxies' and index == 2:
        probe = page.get_by_role('combobox', name='测速协议')
        assert probe.locator('option').evaluate_all('opts=>opts.map(o=>o.value)') == [PROTOCOLS[-1], PROTOCOLS[0]]
    if name == 'connections' and index == 0:
        assert not button('更新核心规则').count()
        assert page.get_by_text('example.test:443', exact=True).is_visible()
        assert page.get_by_text('[2001:db8::10]:51234', exact=True).is_visible()
        page.locator('summary:visible').first.click()
        assert page.get_by_role('searchbox').count() == 0
    if name == 'rules':
        if index == 0:
            assert button('上移').first.is_disabled()
            page.get_by_label('规则类型').select_option('dns')
            assert button('DNS 1 · route').is_visible()
            assert button('DNS 2 · <direct>').inner_text() == 'DNS 2 · <direct>'
            page.get_by_label('规则类型').select_option('route')
            button('办公域名').click()
            page.get_by_label('规则名称').fill('草稿')
            assert page.get_by_role('combobox',name='处理方式',exact=True).is_visible()
            assert page.get_by_label('匹配内容',exact=True).is_visible()
        else:
            button('解释匹配结果').click()
            page.locator('summary:visible').click()
            assert page.get_by_text('匹配', exact=True).is_visible()


def check(page, context):
    assert page.locator('.pg-section:visible').count() == 1, context
    assert page.locator('[role=tab][aria-selected=true]').count() == (1 if page.get_by_role('tab').count() else 0), context
    assert page.get_by_role('searchbox').count() == 0, context
    overflow = page.evaluate('''() => Array.from(document.querySelectorAll('.pg-page, button, [role=tabpanel], table, td'))
        .filter(n=>n.clientWidth && n.scrollWidth > n.clientWidth+2).map(n=>[n.className,n.textContent.slice(0,18)])''')
    assert not overflow, (context, overflow)
    assert page.evaluate('document.documentElement.scrollWidth - innerWidth') <= 1, context


def main():
    from playwright.sync_api import sync_playwright

    tmp = ROOT / '.local/tmp'
    tmp.mkdir(parents=True, exist_ok=True)
    os.environ.update(TEMP=str(tmp), TMP=str(tmp), TMPDIR=str(tmp))
    menu = json.loads((ASSETS.parent / 'menu.json').read_text(encoding='utf-8'))
    views = {m['action']['path'].split('/')[-1]:m['title'] for m in menu.values() if m['action']['type'] == 'view'}
    top = {path.rsplit('/',1)[-1]:item['title'] for path,item in menu.items() if path.count('/') == 3}
    assert list(top) == ['overview','proxies','profiles','gateway','rules','maintenance']
    counts = dict(overview=1, gateway=3, proxies=3, profiles=7, rules=2, connections=2, logs=1, maintenance=4)
    assert views.keys() == counts.keys()
    parser = argparse.ArgumentParser()
    parser.add_argument('--screenshots', action='store_true')
    preview = parser.parse_args().screenshots
    output = ROOT / '.local/reports/luci-preview'
    if preview:
        output.mkdir(parents=True, exist_ok=True)
    origin = 'https://fixture.invalid/'
    assets = {origin+'luci-static/resources/'+path.relative_to(ASSETS).as_posix():path
              for path in [ASSETS/'passgo.css', *(ASSETS/'passgo-icons').glob('*.svg')]}
    loaded, errors = set(), []

    def serve(route):
        url = route.request.url
        if url == origin:
            return route.fulfill(content_type='text/html; charset=UTF-8', body=SHELL)
        if url not in assets:
            errors.append(url)
            return route.abort()
        asset = assets[url]
        loaded.add(asset.name)
        route.fulfill(path=asset, content_type='text/css' if asset.suffix == '.css' else 'image/svg+xml')

    with sync_playwright() as p:
        browser = p.chromium.launch()
        page = browser.new_page()
        page.set_default_timeout(4000)
        page.route('**/*', serve)
        page.on('pageerror', lambda error: errors.append(str(error)))
        page.on('dialog', lambda dialog: dialog.accept())
        for width, theme in [(1280,'light'), (768,'light'), (360,'light'), (360,'dark'), (1280,'dark')]:
            page.set_viewport_size({'width':width, 'height':800})
            page.emulate_media(color_scheme=theme)
            for name in views:
                page.goto(origin)
                page.evaluate('theme=>document.documentElement.dataset.theme=theme', theme)
                page.evaluate(BOOT, dict(name=name,titles=top,protocols=PROTOCOLS,common=(ASSETS/'passgo.js').read_text(encoding='utf-8'),
                    editor=(ASSETS/'passgo_editor.js').read_text(encoding='utf-8'),
                    checksSource=(ASSETS/'passgo_checks.js').read_text(encoding='utf-8'),
                    source=(ASSETS/'view/passgo'/f'{name}.js').read_text(encoding='utf-8')))
                page.wait_for_function('document.querySelector("#passgo-ui-styles").sheet !== null')
                tabs = page.get_by_role('tab')
                assert tabs.count() == (counts[name] if counts[name]>1 else 0)
                if tabs.count():
                    tabs.first.press('ArrowLeft')
                    assert tabs.last.get_attribute('aria-selected') == 'true'
                    tabs.last.press('Home')
                    assert tabs.first.get_attribute('aria-selected') == 'true'
                for index in range(counts[name]):
                    if tabs.count():
                        tabs.nth(index).click()
                    context = (name, index, width, theme)
                    check(page, context)
                    capture = preview and (width == 1280 and theme == 'light' or width == 360 and theme == 'dark')
                    if capture and not index and name != 'profiles':
                        page.evaluate('document.activeElement.blur()')
                        page.mouse.move(0, 0)
                        page.screenshot(path=output/f'{name}-{width}.png', full_page=True)
                    exercise(page, name, index)
                    check(page, context)
                    if capture and (name, index) in [('profiles',0),('rules',0),('proxies',2)]:
                        page.evaluate('document.activeElement.blur()')
                        page.mouse.move(0, 0)
                        page.screenshot(path=output/f'{name}-{index}-{width}.png', full_page=True)
                if tabs.count():
                    tabs.first.click()
                if name=='profiles':
                    tabs.nth(1).click()
                    assert page.get_by_label('节点名称').input_value() == '草稿'
                if name=='rules':
                    assert page.get_by_label('规则名称').input_value() == '草稿'
                assert not errors, errors
        assert 'passgo.css' in loaded and loaded <= {path.name for path in assets.values()}
        browser.close()
    print(f'LuCI Chromium: {len(views)} views, {sum(counts.values())} sections, {sum(n for n in counts.values() if n > 1)} tabs, 5 size/theme combinations; keyboard, drafts, tables and local assets passed')


if __name__ == '__main__':
    main()
