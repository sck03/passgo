"""Run the two native draft phases across a real Android app process termination."""
import argparse
import subprocess


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--serial', help='An explicitly selected emulator serial')
    args = parser.parse_args()
    if args.serial and not args.serial.startswith('emulator-'):
        parser.error('this test only runs on an emulator')
    adb = ['adb', '-s', args.serial] if args.serial else ['adb', '-e']
    for phase in ['write', 'read']:
        subprocess.run(adb + ['shell', 'am', 'force-stop', 'org.passgo.app'], check=True, timeout=15)
        result = subprocess.run(adb + ['shell', 'am', 'instrument', '-w', '-e', 'class',
            'org.passgo.app.DraftProcessTest', '-e', 'draftPhase', phase,
            'org.passgo.app.test/androidx.test.runner.AndroidJUnitRunner'],
            check=True, capture_output=True, text=True, timeout=90)
        if 'OK (1 test)' not in result.stdout or 'FAILURES!!!' in result.stdout:
            raise RuntimeError(phase + ' phase failed: ' + result.stdout[-6000:])
        print('private draft process boundary:', phase, 'passed')


if __name__ == '__main__':
    main()
