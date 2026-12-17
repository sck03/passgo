#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p .local/tests
ui_check=$(mktemp -d "$PWD/.local/tests/apple-ui-shell.XXXXXX")
trap 'rm -f "$ui_check/xcodebuild" "$ui_check/arguments.jsonl"; rmdir "$ui_check"' EXIT
export PASSGO_UI_SHELL_REPORT="$ui_check/arguments.jsonl"
cat > "$ui_check/xcodebuild" <<'PY'
#!/usr/bin/env python3
import json, os, sys
with open(os.environ['PASSGO_UI_SHELL_REPORT'], 'a', encoding='utf-8') as output:
    print(json.dumps(sys.argv[1:]), file=output)
PY
chmod 755 "$ui_check/xcodebuild"
PATH="$ui_check:$PATH" bash scripts/test_apple_ui.sh
python3 - <<'PY'
import json, os
with open(os.environ['PASSGO_UI_SHELL_REPORT'], encoding='utf-8') as source:
    commands = [json.loads(line) for line in source]
assert len(commands) == 2
for index, command in enumerate(commands):
    assert command[command.index('-scheme')+1] == ['PassGo-iOS', 'PassGo-macOS'][index]
    assert command[-1] == 'test'
    assert ('CODE_SIGN_ENTITLEMENTS=' in command) == (index == 1)
    assert any(arg.startswith('PASSGO_LABEL=0.') and ' (' in arg for arg in command)
print('Native UI shell arguments passed; iOS rights preserved, macOS UI-only signing explicit')
PY
