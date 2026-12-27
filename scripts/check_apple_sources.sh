#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
# C ABI declarations are in Swift; type checking needs the real SDK, not a
# linked Rust framework. Catch access/isolation errors before iOS Rust builds.
swiftc -frontend -parse apps/apple/App/*.swift apps/apple/Shared/*.swift apps/apple/Tunnel/*.swift
for platform in iphoneos; do
  sdk=$(xcrun --sdk "$platform" --show-sdk-path)
  target=arm64-apple-ios16.0
  swiftc -swift-version 5 -parse-as-library -typecheck -target "$target" -sdk "$sdk" -I "$PWD/crates/platform/include" -module-name PassGoAppCheck apps/apple/App/*.swift apps/apple/Shared/*.swift
  swiftc -swift-version 5 -parse-as-library -typecheck -target "$target" -sdk "$sdk" -I "$PWD/crates/platform/include" -module-name PassGoTunnelCheck apps/apple/Tunnel/*.swift apps/apple/Shared/*.swift
done
