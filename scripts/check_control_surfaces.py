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
           'test_node', 'close_flow', 'update_rules', 'update_subscription')
FIELDS = ('sampled_at', 'resident_bytes', 'download_carrier', 'download_family', 'download_quality',
          'node_strategy', 'protocol_strategy', 'protocol_order', 'proxy_groups', 'url_test',
          'selection_policy', 'outbound_mode')

for name, directory in SURFACES.items():
    text = '\n'.join(path.read_text(encoding='utf-8') for path in directory.rglob('*')
        if path.suffix in {'.rs', '.kt', '.swift', '.js'})
    for key in ACTIONS:
        typed = ''.join(part.title() for part in key.split('_'))
        assert key in text or typed in text, (name, 'control action', key)
    for key in FIELDS:
        assert key in text, (name, 'diagnostic field', key)
print(f'Checked source references for {len(ACTIONS)} actions and {len(FIELDS)} fields across {len(SURFACES)} frontends')
