"""Static wiring guard; native/DOM behavior tests remain separate acceptance evidence."""
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SURFACES = {
    'Desktop (Windows/macOS/Linux)': ROOT / 'apps/desktop/src',
    'Android': ROOT / 'apps/android/app/src/main/java',
    'Apple': ROOT / 'apps/apple/App',
    'LuCI': ROOT / 'platforms/openwrt/resources',
}
ACTIONS = ('adaptive_upload', 'release_memory', 'clear_dns_cache', 'diagnostics', 'flow_page',
           'test_node', 'close_flow', 'update_rules', 'update_subscription', 'explain', 'import_ca', 'clear_ca',
           'save_draft', 'read_draft', 'save_rule_draft', 'read_rule_draft')
FIELDS = ('sampled_at', 'resident_bytes', 'download_carrier', 'download_family', 'download_quality',
          'node_strategy', 'protocol_strategy', 'protocol_order', 'proxy_groups', 'url_test',
          'selection_policy', 'outbound_mode', 'strategy_catalog', 'query_type', 'trace_truncated',
          'network_generation', 'bytes_per_second', 'mtu')

# Keep these at the rendering boundary: a codec or an unused helper mentioning
# a field elsewhere must not satisfy the endpoint adaptation check.
ENDPOINT_VIEWS = {
    'Desktop': 'apps/desktop/src/ui/connections.rs',
    'Android': 'apps/android/app/src/main/java/org/passgo/app/ClientPages.kt',
    'Apple': 'apps/apple/App/PassGoApp.swift',
    'LuCI': 'platforms/openwrt/resources/view/passgo/connections.js',
}


def require(condition, *context):
    if not condition:
        raise SystemExit('Control surface wiring missing: ' + ' / '.join(context))

for name, directory in SURFACES.items():
    text = '\n'.join(path.read_text(encoding='utf-8') for path in directory.rglob('*')
        if path.suffix in {'.rs', '.kt', '.swift', '.js'})
    for key in ACTIONS:
        typed = ''.join(part.title() for part in key.split('_'))
        require(key in text or typed in text, name, 'control action', key)
    for key in FIELDS:
        require(key in text, name, 'diagnostic field', key)
    if name.startswith('Desktop'):
        # Rust UI links the shared rate codec directly.
        require('passgo_control::rate::parse' in text and 'rate::UNITS' in text,
                name, 'shared rate codec')
    else:
        require('upload_rates' in text, name, 'core rate units')

contract = (ROOT / 'crates/control/src/lib.rs').read_text(encoding='utf-8')
require('FLOW_ENDPOINT_PAGE_SIZE: usize = 8;' in contract, 'control', 'bounded endpoint pages')
for name, relative in ENDPOINT_VIEWS.items():
    view = (ROOT / relative).read_text(encoding='utf-8')
    for field in ('endpoints', 'target', 'source', 'connected_peer'):
        require(field in view, name, relative, 'rendered endpoint', field)

print(f'Static source wiring checked: {len(ACTIONS)} actions, {len(FIELDS)} fields, '
      f'{len(ENDPOINT_VIEWS)} endpoint views. Run platform behavior checks separately.')
