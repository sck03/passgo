"""Failure injection only; never edits the test host's network."""
import json
from pathlib import Path
import shutil
import time
import unittest
import uuid
from network_supervisor import Journal, Linux, validate_bootstrap
from unittest.mock import patch


class Backend:
    def __init__(self):
        self.values = {}
        self.fail = False

    def read(self, key):
        return self.values.get(key)

    def write(self, key, value):
        if value is None:
            self.values.pop(key, None)
        else:
            self.values[key] = value
        if self.fail:
            self.fail = False
            raise OSError('crash after mutation')


class Recovery(unittest.TestCase):
    def setUp(self):
        self.directory = Path(__file__).resolve().parents[1] / '.local/tests' / ('journal-' + uuid.uuid4().hex)
        self.directory.mkdir(parents=True)
        self.backend = Backend()
        self.path = self.directory / 'journal.json'
        self.journal = Journal(self.path, self.backend)

    def tearDown(self):
        for attempt in range(5):
            try:
                shutil.rmtree(self.directory)
                return
            except FileNotFoundError:
                return
            except OSError as error:
                if getattr(error, 'winerror', None) not in (5, 32, 145) or attempt == 4:
                    raise
                time.sleep(0.05 * (attempt + 1))

    def test_recovers_failure_after_os_write_before_ack(self):
        self.backend.fail = True
        with self.assertRaises(OSError):
            self.journal.apply('route', 'owned', True)
        Journal(self.path, self.backend).recover()
        self.assertEqual(self.backend.values, {})

    def test_existing_identical_settings_never_become_owned(self):
        self.backend.values['route'] = 'existing'
        self.journal.apply('route', 'existing', True)
        self.journal.recover()
        self.assertEqual(self.backend.values['route'], 'existing')

    def test_external_change_is_preserved_and_blocks_next_start(self):
        self.journal.apply('dns', 'ours')
        self.backend.values['dns'] = 'someone-else'
        with self.assertRaises(RuntimeError):
            Journal(self.path, self.backend).recover()
        self.assertEqual(self.backend.values['dns'], 'someone-else')
        self.assertEqual(len(json.loads(self.path.read_text())['entries']), 1)

    def test_restore_preexisting_dns_and_partial_rollback_resume(self):
        self.backend.values['dns'] = 'DHCP'
        self.journal.apply('route', 'ours', True)
        self.journal.apply('dns', 'ours')
        self.backend.fail = True
        with self.assertRaises(RuntimeError):
            self.journal.recover()
        Journal(self.path, self.backend).recover()
        self.assertEqual(self.backend.values, {'dns': 'DHCP'})

    def test_removed_tun_discards_only_ephemeral_link_dns(self):
        self.journal.apply('dns', 'ours')
        self.backend.obsolete = lambda key: key == 'dns'
        self.backend.values.clear()
        self.journal.recover()
        self.assertEqual(self.journal.entries, [])

    def test_empty_linux_route_table_and_reused_device_are_not_owned(self):
        linux = Linux()
        linux.ip = lambda *args: '[{"dst":"default","table":"main","dev":"eth0"}]'
        self.assertIsNone(linux.read({'kind':'route','family':4,'table':20390}))
        with patch('network_supervisor.command', return_value='[{"ifindex":9,"ifname":"passgo-tun"}]'):
            key={'kind':'dns','family':4,'device':'passgo-tun','link_index':8}
            self.assertFalse(linux.obsolete(key))
            self.assertEqual(linux.read(key), {'conflict':True})


class BootstrapPlanTests(unittest.TestCase):
    def test_domain_requires_explicit_numeric_resolver_and_legacy_ip_still_works(self):
        validate_bootstrap({'nodes':['127.0.0.1']})
        validate_bootstrap({'nodes':['node.invalid'],'bootstrap_resolvers':['192.0.2.53']})
        for plan in [{'nodes':['node.invalid']},{'nodes':['node.invalid'],'bootstrap_resolvers':['dns.invalid']},{'nodes':['node.invalid'],'bootstrap_resolvers':['0.0.0.0']},{'nodes':['node.invalid'],'bootstrap_resolvers':[]}]:
            with self.assertRaises((RuntimeError, ValueError)):
                validate_bootstrap(plan)

if __name__ == '__main__':
    unittest.main()
