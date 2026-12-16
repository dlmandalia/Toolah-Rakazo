import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import Mock, patch
from contact_sync import Directory, sync, watch

class ContactSync(unittest.TestCase):
    def test_two_pages_failed_refresh_and_changed_number(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            cfg = root / "config.json"
            cfg.write_text(json.dumps({"account":"test@example.invalid", "companies":[
                {"id":"one","legalName":"Demo North","tags":["Counter","North"],"googleContact":"people/one","approvedWhatsApp":"+12025550101"},
                {"id":"two","legalName":"Demo South","tags":["Counter","South"],"googleContact":"people/two","approvedWhatsApp":"+12025550102"},
            ]}))
            def page(key, number, token=""):
                return subprocess.CompletedProcess([],0,json.dumps({"contacts":[{"resource":key,"phone":number}],"nextPageToken":token}),"")
            run = Mock(side_effect=[page("people/one","+12025550101","next"),page("people/two","+12025550102")])
            result = sync(cfg,root,run)
            self.assertEqual(run.call_args.args[0][-2:],["--page","next"])
            self.assertEqual(result["contactCount"],2)
            path = root / "contacts.json"
            cache = Directory(path)
            self.assertEqual(cache.lookup("counter")["status"],"ambiguous")
            self.assertEqual(cache.lookup("North")["companyId"],"one")
            self.assertNotIn("whatsapp",cache.lookup("North"))
            saved = path.read_bytes()
            with self.assertRaises(subprocess.CalledProcessError):
                sync(cfg,root,Mock(side_effect=[page("people/one","+12025550101","broken"),subprocess.CalledProcessError(1,["gog"])]))
            self.assertEqual(saved,path.read_bytes())
            changed = sync(cfg,root,Mock(return_value=page("people/one","+12025550103")))
            self.assertIsNone(changed["companies"]["one"]["whatsapp"])
            self.assertIsNone(changed["companies"]["two"]["whatsapp"])
            self.assertNotEqual(saved,path.read_bytes())

    def test_worker_refreshes_on_first_day_and_on_manual_request(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            calls = []
            def nap(_):
                if len(calls) == 1:
                    (root / "sync-request").touch()
                else:
                    raise KeyboardInterrupt
            def fake_sync(config, directory):
                calls.append(config)
                snapshot = {"contactCount":2, "syncedAt":str(len(calls))}
                (directory / "contacts.json").write_text(json.dumps(snapshot))
                return snapshot
            with patch("contact_sync.sync", side_effect=fake_sync), patch("contact_sync.time.sleep", side_effect=nap):
                with self.assertRaises(KeyboardInterrupt):
                    watch(root / "config.json", root)
            self.assertEqual(len(calls),2)
            self.assertEqual(json.loads((root / "sync-status.json").read_text())["lastSuccess"],"2")
            self.assertFalse((root / "sync-request").exists())
