'use strict';
'require rpc';
'require ui';
'require baseclass';
var status = rpc.declare({ object: 'passgo', method: 'status', expect: {} });
var statusRequest;
function method(name, params) { return rpc.declare({ object: 'passgo', method: name, params: params || [], expect: {} }); }
function checked(result) {
    if (result.ok === false || result.error) throw new Error(result.code || result.error);
    return result;
}
return baseclass.extend({
    status: function() {
        if (!statusRequest) statusRequest = status().then(checked).finally(function() { statusRequest = null; });
        return statusRequest;
    },
    call: function(name, args, params) { return method(name, params).apply(null, args || []).then(checked); },
    button: function(label, action, style, enabled) {
        var element=E('button', { 'class': 'cbi-button ' + (style || 'cbi-button-action'), 'click': function(ev) {
            var button = ev.currentTarget; button.disabled = true;
            return Promise.resolve().then(function(){if(!enabled || enabled()) return action();}).catch(function(error) { ui.addNotification(null, E('p', {}, error.message), 'error'); })
                .finally(function() { button.disabled = enabled ? !enabled() : false; });
        } }, label);
        element.disabled=enabled ? !enabled() : false;
        return element;
    },
    table: function(rows) { return E('table', { 'class': 'table' }, rows.map(function(r) { return E('tr', { 'class':'tr' }, [E('th', {'class':'th'}, r[0]), E('td', {'class':'td'}, String(r[1] == null ? '—' : r[1]))]); })); },
    select: function(values, current) { return E('select', {'class':'cbi-input-select'}, values.map(function(v) { return E('option', {value:v[0], selected:v[0] === current ? '' : null}, v[1]); })); },
    strategyKey: function(value) {
        value = String(value || '').toLowerCase();
        return value === 'selector' ? 'manual' : value === 'url-test' ? 'urltest' : value;
    },
    selection: function(value, labels) {
        var names={DIRECT_RULE:'规则直连',RULE_PIN:'规则指定',PINNED:'手动固定',ELIGIBLE_ORDER:'合格候选顺序',INSUFFICIENT_SAMPLES:'样本不足，保留顺序',STABILITY_HOLD:'容差或保持期内保留',HTTP_DELAY_TOLERANCE:'HTTP 延迟及容差',OPEN_LATENCY:'开流延迟',FIRST_BYTE_P95:'首响应 p95',APPLICATION_GOODPUT:'应用有效速率',UDP_SEQUENCE_COVERAGE:'UDP 序列覆盖率'};
        Object.assign(names,labels || {});
        return String(value || '未知').replace(/node:/g,'节点 ').replace(/path:/g,'协议 ').replace(/;/g,'；').replace(/[A-Z_]+/g,function(key){return names[key] || key;});
    },
    mutate: function(name, args, params, snapshot) {
        if (!snapshot || !snapshot.instance || !snapshot.generation) return Promise.reject(new Error('核心状态未知，请刷新后重试。'));
        return this.call(name, (args || []).concat([snapshot.instance, String(snapshot.generation)]), (params || []).concat(['instance','generation']));
    },
    confirmed: function() { ui.addNotification(null, E('p', {}, '核心已确认此操作。')); }
});
