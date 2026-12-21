#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
mkdir -p .local/tests
test_dir=$(mktemp -d "$PWD/.local/tests/apple-lifecycle.XXXXXX")
trap 'rm -f "$test_dir/provider.swift" "$test_dir/test"; rmdir "$test_dir"' EXIT
# Compile the actual implementation against deterministic test-only OS callbacks.
printf 'import Foundation\n' > "$test_dir/provider.swift"
sed '/^import NetworkExtension$/d; /^import Network$/d' apps/apple/Tunnel/PacketTunnelProvider.swift >> "$test_dir/provider.swift"
swiftc -swift-version 5 apps/apple/Shared/ProfileSections.swift apps/apple/Tests/ProviderStubs.swift "$test_dir/provider.swift" apps/apple/Tests/ProviderLifecycle.swift -o "$test_dir/test"
"$test_dir/test"
