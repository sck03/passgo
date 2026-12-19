#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p .local/tests
ui_check=$(mktemp -d "$PWD/.local/tests/apple-ui-shell.XXXXXX")
trap 'rm -f "$ui_check/xcodebuild" "$ui_check/xcrun" "$ui_check/open" "$ui_check/arguments.jsonl" "$ui_check/boot.jsonl"; rmdir "$ui_check"' EXIT
export PASSGO_UI_SHELL_REPORT="$ui_check/arguments.jsonl"
export PASSGO_UI_BOOT_REPORT="$ui_check/boot.jsonl"
cat > "$ui_check/xcodebuild" <<'PY'
#!/usr/bin/env python3
import json, os, sys
with open(os.environ['PASSGO_UI_SHELL_REPORT'], 'a', encoding='utf-8') as output:
    print(json.dumps(sys.argv[1:]), file=output)
PY
chmod 755 "$ui_check/xcodebuild"
cat > "$ui_check/xcrun" <<'PY'
#!/usr/bin/env python3
import json, os, sys
if sys.argv[1:3] == ['simctl', 'list']:
    print(json.dumps({'devices': {'runtime': [{'name': 'iPhone Test', 'udid': 'fixture-device', 'state': os.environ.get('PASSGO_UI_FIXTURE_STATE', 'Shutdown')}]}}))
else:
    with open(os.environ['PASSGO_UI_BOOT_REPORT'], 'a', encoding='utf-8') as output:
        print(json.dumps(sys.argv[1:]), file=output)
    if os.environ.get('PASSGO_UI_FIXTURE_FAIL_BOOT') == '1':
        sys.exit(1)
PY
cat > "$ui_check/open" <<'PY'
#!/usr/bin/env python3
import json, os, sys
with open(os.environ['PASSGO_UI_BOOT_REPORT'], 'a', encoding='utf-8') as output:
    print(json.dumps(['open']+sys.argv[1:]), file=output)
PY
chmod 755 "$ui_check/xcrun" "$ui_check/open"
PATH="$ui_check:$PATH" bash scripts/test_apple_ui.sh
python3 - <<'PY'
import json, os
with open(os.environ['PASSGO_UI_SHELL_REPORT'], encoding='utf-8') as source:
    commands = [json.loads(line) for line in source]
assert len(commands) == 2
with open(os.environ['PASSGO_UI_BOOT_REPORT'], encoding='utf-8') as source:
    boot = [json.loads(line) for line in source]
assert boot == [['simctl', 'boot', 'fixture-device'], ['simctl', 'bootstatus', 'fixture-device', '-b'], ['open', '-a', 'Simulator', '--args', '-CurrentDeviceUDID', 'fixture-device']]
for index, command in enumerate(commands):
    assert command[command.index('-scheme')+1] == ['PassGo-iOS', 'PassGo-macOS'][index]
    assert command[-1] == 'test'
    assert ('CODE_SIGN_ENTITLEMENTS=' in command) == (index == 1)
    assert any(arg.startswith('PASSGO_LABEL=0.') and ' (' in arg for arg in command)
    assert command[command.index('-parallel-testing-enabled')+1] == 'NO'
    assert command[command.index('-maximum-concurrent-test-simulator-destinations')+1] == '1'
print('Native UI shell arguments passed; iOS rights preserved, macOS UI-only signing explicit')
PY
rm -f "$ui_check/arguments.jsonl" "$ui_check/boot.jsonl"
PASSGO_UI_FIXTURE_STATE=Booted PATH="$ui_check:$PATH" bash scripts/test_apple_ui.sh
python3 - <<'PY'
import json, os
with open(os.environ['PASSGO_UI_BOOT_REPORT'], encoding='utf-8') as source:
    boot = [json.loads(line) for line in source]
assert boot[0] == ['simctl', 'bootstatus', 'fixture-device', '-b']
assert not any(row[:2] == ['simctl', 'boot'] for row in boot)
PY
rm -f "$ui_check/arguments.jsonl" "$ui_check/boot.jsonl"
if PASSGO_UI_FIXTURE_FAIL_BOOT=1 PATH="$ui_check:$PATH" bash scripts/test_apple_ui.sh; then
    echo 'Failed simulator boot was incorrectly accepted' >&2; exit 1
fi
test ! -e "$ui_check/arguments.jsonl"
