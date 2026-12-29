"""Guard common native control actions and explicit diagnostic fields on all four UIs."""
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

for name, directory in SURFACES.items():
    text = '\n'.join(path.read_text(encoding='utf-8') for path in directory.rglob('*')
        if path.suffix in {'.rs', '.kt', '.swift', '.js'})
    for key in ACTIONS:
        typed = ''.join(part.title() for part in key.split('_'))
        assert key in text or typed in text, (name, 'control action', key)
    for key in FIELDS:
        assert key in text, (name, 'diagnostic field', key)
    if name.startswith('Desktop'):
        # Rust UI links the shared rate codec directly.
        assert 'passgo_control::rate::parse' in text and 'rate::UNITS' in text
    else:
        assert 'upload_rates' in text, (name, 'missing core rate units')
print(f'Checked source references for {len(ACTIONS)} actions and {len(FIELDS)} fields across {len(SURFACES)} frontends')
