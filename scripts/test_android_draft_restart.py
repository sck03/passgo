"""Run the two native draft phases across a real Android app process termination."""
import argparse
import subprocess


def run(adb, *args, timeout=15):
    try:
        result = subprocess.run(adb + list(args), capture_output=True, text=True,
                                timeout=timeout, check=False)
    except subprocess.TimeoutExpired as error:
        raise RuntimeError(f"adb timed out after {timeout}s: {error.stdout!r} {error.stderr!r}") from error
    output = result.stdout + result.stderr
    if result.returncode:
        raise RuntimeError(f"adb exited {result.returncode}: {output[-6000:]}")
    return output


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--serial', help='An explicitly selected emulator serial')
    args = parser.parse_args()
    if args.serial and not args.serial.startswith('emulator-'):
        parser.error('this test only runs on an emulator')
    adb = ['adb', '-s', args.serial] if args.serial else ['adb', '-e']
    runner = 'org.passgo.app.test/androidx.test.runner.AndroidJUnitRunner'
    if runner not in run(adb, 'shell', 'pm', 'list', 'instrumentation'):
        raise RuntimeError('Install the app and androidTest APKs before this test; '
                           'connectedDebugAndroidTest may remove them on completion.')
    for phase in ['write', 'read']:
        run(adb, 'shell', 'am', 'force-stop', 'org.passgo.app')
        output = run(adb, 'shell', 'am', 'instrument', '-w', '-e', 'class',
                     'org.passgo.app.DraftProcessTest', '-e', 'draftPhase', phase,
                     runner, timeout=90)
        if 'OK (1 test)' not in output or 'FAILURES!!!' in output:
            raise RuntimeError(phase + ' phase failed: ' + output[-6000:])
        print('private draft process boundary:', phase, 'passed', flush=True)


if __name__ == '__main__':
    main()
