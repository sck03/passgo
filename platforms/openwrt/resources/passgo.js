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
    button: function(label, action, style) {
        return E('button', { 'class': 'cbi-button ' + (style || 'cbi-button-action'), 'click': function(ev) {
            var button = ev.currentTarget; button.disabled = true;
            return Promise.resolve().then(action).catch(function(error) { ui.addNotification(null, E('p', {}, error.message), 'error'); })
                .finally(function() { button.disabled = false; });
        } }, label);
    },
    table: function(rows) { return E('table', { 'class': 'table' }, rows.map(function(r) { return E('tr', { 'class':'tr' }, [E('th', {'class':'th'}, r[0]), E('td', {'class':'td'}, String(r[1] == null ? '—' : r[1]))]); })); },
    select: function(values, current) { return E('select', {'class':'cbi-input-select'}, values.map(function(v) { return E('option', {value:v[0], selected:v[0] === current ? '' : null}, v[1]); })); },
    strategyKey: function(value) {
        value = String(value || '').toLowerCase();
        return value === 'selector' ? 'manual' : value === 'url-test' ? 'urltest' : value;
    },
    mutate: function(name, args, params, snapshot) {
        if (!snapshot || !snapshot.instance || !snapshot.generation) return Promise.reject(new Error('核心状态未知，请刷新后重试。'));
        return this.call(name, (args || []).concat([snapshot.instance, String(snapshot.generation)]), (params || []).concat(['instance','generation']));
    },
    confirmed: function() { ui.addNotification(null, E('p', {}, '核心已确认此操作。')); }
});
