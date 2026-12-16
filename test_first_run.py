"""Test first-run roster validation and installer retry behavior without services."""
import json
import subprocess
import sys
import tempfile
import unittest
from argparse import Namespace
from pathlib import Path

import install
from first_run import ROLES, plan, validate_roster


class FirstRunTest(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.roster = {"edition": install.PLATFORM, "bots": {key: f"id-{key}" for key in ROLES}}
        self.roster_path = self.root / "bots.json"
        self.roster_path.write_text(json.dumps(self.roster), encoding="utf-8")
        self.config = self.root / "server.json"
        self.args = Namespace(**dict.fromkeys((
            "pg_service", "platform_cli", "booking_agent", "workspace", "rakazo_login",
            "booking_chat", "booking_owner", "delivery_chat", "delivery_sender",
            "delivery_group", "allocation_template",
        )))
        self.args.bot_roster = self.roster_path
        self.args.sheet_url = "https://docs.google.com/spreadsheets/d/" + "x" * 30 + "/edit"
        self.args.codex = "codex"
        self.args.allow_group_members = False
        self.args.delivery_group_size = 2

    def test_first_run_lists_all_roles_without_creating_a_data_root(self):
        unused_root = self.root / "unused"
        result = subprocess.check_output([
            sys.executable, "-B", install.__file__, "first-run", "--root", unused_root,
        ])
        self.assertEqual(json.loads(result), plan(install.PLATFORM))
        self.assertFalse(unused_root.exists())
        self.assertIn("contact_sync", json.loads(result)["roster_example"]["bots"])

    def test_install_persists_roster_and_reuses_existing_identity(self):
        original = install.prepare(self.args, self.root, self.config)
        self.assertEqual(original["bookingAgent"], "id-booking")
        self.assertEqual(original["nativeBots"], self.roster["bots"])
        self.assertEqual(install.prepare(self.args, self.root, self.config), original)
        self.assertFalse((self.root / "contacts-config.json").exists())
        self.assertFalse((self.root / "contacts").exists())
        self.roster["bots"]["booking"] = "another-id"
        self.roster_path.write_text(json.dumps(self.roster), encoding="utf-8")
        with self.assertRaisesRegex(RuntimeError, "different bot setup"):
            install.prepare(self.args, self.root, self.config)
        self.assertEqual(install.read(self.config), original)

    def test_rejects_wrong_edition_missing_roles_and_duplicate_ids(self):
        with self.assertRaisesRegex(ValueError, "different edition"):
            validate_roster(self.roster, "another")
        self.roster["bots"]["contact_sync"] = "id-booking"
        with self.assertRaisesRegex(ValueError, "own native bot ID"):
            validate_roster(self.roster, install.PLATFORM)
        del self.roster["bots"]["contact_sync"]
        with self.assertRaisesRegex(ValueError, "every role"):
            validate_roster(self.roster, install.PLATFORM)

    def test_existing_single_bot_workflow(self):
        self.args.bot_roster = None
        self.args.booking_agent = "existing"
        config = install.prepare(self.args, self.root, self.config)
        self.assertEqual(config["bookingAgent"], "existing")
        self.assertNotIn("nativeBots", config)


if __name__ == "__main__":
    unittest.main()
