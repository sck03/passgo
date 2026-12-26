#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
# android-emulator-runner starts each script line in a separate shell.
# Keep the conditional and its literal class argument in one owned script.
if [ -n "${PASSGO_ANDROID_TEST_CLASS:-}" ]; then
  gradle --no-daemon -p apps/android connectedDebugAndroidTest "-Pandroid.testInstrumentationRunnerArguments.class=$PASSGO_ANDROID_TEST_CLASS"
else
  gradle --no-daemon -p apps/android connectedDebugAndroidTest
  adb install -r apps/android/app/build/outputs/apk/debug/app-x86_64-debug.apk
  adb install -r apps/android/app/build/outputs/apk/androidTest/debug/app-debug-androidTest.apk
  python3 scripts/test_android_draft_restart.py
fi
