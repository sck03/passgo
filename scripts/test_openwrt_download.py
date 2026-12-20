"""Installer verification failures without OpenWrt, root or package/network mutations."""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT=Path(__file__).resolve().parents[1]
class Verification(unittest.TestCase):
    def setUp(self):
        parent=ROOT/'.local/tests';parent.mkdir(parents=True,exist_ok=True)
        self.temp=tempfile.TemporaryDirectory(dir=parent);self.path=Path(self.temp.name)
        self.name='passgo-0.2.0-r1-aarch64.apk';(self.path/self.name).write_bytes(b'fixture package')
        self.digest=hashlib.sha256((self.path/self.name).read_bytes()).hexdigest()
        self.manifest(f'{self.digest}  {self.name}\n')
    def tearDown(self):self.temp.cleanup()
    def manifest(self,value):(self.path/'SHA256SUMS').write_text(value,encoding='ascii')
    def run_verify(self,arch='aarch64'):
        local_shell=ROOT/'.local/tools/git/usr/bin/sh.exe'
        shell=local_shell if os.name=='nt' and local_shell.exists() else Path(shutil.which('bash') or shutil.which('sh'))
        env=os.environ.copy()
        if os.name=='nt':env['PATH']=str(shell.parent)+os.pathsep+env['PATH']
        return subprocess.run([str(shell),(ROOT/'scripts/install-openwrt.sh').as_posix(),'--verify-package',self.path.as_posix(),arch],capture_output=True,text=True,env=env)
    def test_valid_package_and_exact_architecture(self):
        result=self.run_verify()
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertNotEqual(self.run_verify('x86_64').returncode,0)
    def test_tampering_and_escape_are_terminal(self):
        self.manifest(f'{"0"*64}  {self.name}\n');self.assertNotEqual(self.run_verify().returncode,0)
        self.manifest(f'{self.digest}  ../{self.name}\n');self.assertNotEqual(self.run_verify().returncode,0)
    def test_duplicate_selection_is_rejected(self):
        other='passgo-0.2.0-r2-aarch64.apk';(self.path/other).write_bytes(b'fixture package')
        self.manifest(f'{self.digest}  {self.name}\n{self.digest}  {other}\n')
        self.assertNotEqual(self.run_verify().returncode,0)
    def test_old_unlisted_apk_does_not_replace_manifest_selection(self):
        (self.path/'passgo-0.2.0-r0-aarch64.apk').write_bytes(b'old rollback package')
        result=self.run_verify()
        self.assertEqual(result.returncode,0,result.stderr)

    def test_legacy_hook_migration_only_accepts_a_single_passgo_transaction(self):
        script=(ROOT/'scripts/install-openwrt.sh').read_text().split('if [ "${1:-}" = --verify-package ]; then')[0]
        bash=shutil.which('bash') or str(Path(shutil.which('git')).parent.parent/'bin/bash.exe')
        for plan,accepted in [
            ('(1/1) Upgrading passgo (old -> new)\n',True),
            ('(1/1) Downgrading passgo (new -> old)\n',True),
            ('(1/2) Upgrading passgo (old -> new)\n(2/2) Installing dependency (1)\n',False),
            ('(1/1) Upgrading other-service (old -> new)\n',False),
            ('ERROR: cannot select packages\n(1/1) Upgrading passgo (old -> new)\n',False),
            ('',False),
        ]:
            value=self.path/'plan';value.write_text(plan)
            local=value.as_posix()
            if os.name=='nt':local='/'+local[0].lower()+local[2:]
            result=subprocess.run([bash,'--noprofile','--norc','-s','--',local],input=script+'\nowned_upgrade_plan "$1"\n',text=True,capture_output=True,timeout=10)
            self.assertEqual(result.returncode==0,accepted,result.stderr)
if __name__=='__main__':unittest.main()
