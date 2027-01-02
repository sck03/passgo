"""Static wiring guard; native/DOM behavior tests remain separate acceptance evidence."""
from pathlib import Path
import re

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
          'network_generation', 'bytes_per_second', 'mtu', 'protocol_catalog', 'selectable',
          'PROTOCOL_PORTS_REQUIRED', 'process_identity', 'fair_share_dropped', 'stale_dropped',
          'byte_dropped', 'fair_dropped', 'closed_dropped', 'repair_dropped', 'need_bytes',
          'application_upload_rate', 'application_download_rate', 'udp_ingress',
          'packet_rejections', 'device_pending_used', 'device_pending_limit', 'retention_suppressed')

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
version = re.search(r'pub const VERSION: u16 = (\d+);', contract)
require(version is not None, 'control', 'version declaration')
for relative, declaration in (
        ('apps/android/app/src/main/java/org/passgo/app/CoreControl.kt', r'const val VERSION = (\d+)'),
        ('apps/apple/App/CoreControl.swift', r'static let version = (\d+)'),
        ('platforms/openwrt/observe.c', r'#define CONTROL_VERSION "(\d+)"'),
        ('scripts/test_openwrt_observe.py', r'(?m)^CONTROL_VERSION = (\d+)$'),
        ('scripts/test_openwrt_kernel.py', r'(?m)^CONTROL_VERSION = (\d+)$'),
        ('scripts/test_daemon_restart.py', r'(?m)^CONTROL_VERSION = (\d+)$')):
    embedded = re.search(declaration, (ROOT / relative).read_text(encoding='utf-8'))
    require(embedded is not None and embedded[1] == version[1], relative, 'current control version')
page_size = re.search(r'pub const FLOW_ENDPOINT_PAGE_SIZE: usize = (\d+);', contract)
require(page_size is not None, 'control', 'bounded endpoint pages')
for relative, declaration in (
        ('apps/android/app/src/main/java/org/passgo/app/ConnectionPage.kt', r'const val PAGE_SIZE = (\d+)'),
        ('apps/apple/App/ConnectionPage.swift', r'static let pageSize = (\d+)'),
        (ENDPOINT_VIEWS['LuCI'], r'page\.flows\.length\s*>\s*(\d+)')):
    bound = re.search(declaration, (ROOT / relative).read_text(encoding='utf-8'))
    require(bound is not None and bound[1] == page_size[1], relative, 'endpoint page bound')
for name, relative in ENDPOINT_VIEWS.items():
    view = (ROOT / relative).read_text(encoding='utf-8')
    for field in ('endpoints', 'target', 'source', 'connected_peer'):
        require(field in view, name, relative, 'rendered endpoint', field)

print(f'Static source wiring checked: {len(ACTIONS)} actions, {len(FIELDS)} fields, '
      f'{len(ENDPOINT_VIEWS)} endpoint views. Run platform behavior checks separately.')
