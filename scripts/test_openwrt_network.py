"""Run actual C collector unit checks; generated binaries stay in the workspace."""
import os,pathlib,shutil,subprocess,tempfile,unittest
ROOT=pathlib.Path(__file__).resolve().parents[1]
class Collector(unittest.TestCase):
    @unittest.skipUnless(os.name!='nt' and shutil.which('cc'),'requires native POSIX C compiler')
    def test_actual_c_event_and_query_guards(self):
        base=ROOT/'.local/tests';base.mkdir(parents=True,exist_ok=True)
        with tempfile.TemporaryDirectory(prefix='c-netlink-',dir=base)as directory:
            binary=pathlib.Path(directory)/'unit'
            flags=['-std=c11','-O1','-Wall','-Wextra','-Werror']
            if os.environ.get('PASSGO_OBSERVER_SANITIZE')=='1':flags+=['-fsanitize=address,undefined','-fno-omit-frame-pointer']
            subprocess.run(['cc',*flags,str(ROOT/'scripts/openwrt_network_unit.c'),'-o',str(binary)],check=True,timeout=60)
            subprocess.run([str(binary)],check=True,timeout=10)
if __name__=='__main__':unittest.main()
