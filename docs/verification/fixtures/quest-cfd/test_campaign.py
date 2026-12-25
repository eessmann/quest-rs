"""Campaign receipts name every case contract they ran against."""
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import campaign

ROOT = Path(__file__).resolve().parents[4]


class CaseIdentities(unittest.TestCase):
    def test_covers_every_configured_case(self):
        recorded = campaign.case_identities(ROOT)
        for case, _ in campaign.CONFIGURATIONS:
            self.assertIn(case + ".json", recorded)

    def test_missing_contracts_are_an_error_rather_than_an_empty_record(self):
        with tempfile.TemporaryDirectory() as empty:
            for names in (None, ("tgv2d",)):
                with self.subTest(names=names), self.assertRaises(FileNotFoundError):
                    campaign.case_identities(Path(empty), names)


if __name__ == "__main__":
    unittest.main()
