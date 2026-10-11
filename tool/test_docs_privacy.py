import importlib.util
import pathlib
import tempfile
import unittest


class DocumentationPrivacyTest(unittest.TestCase):
    def setUp(self):
        path = pathlib.Path(__file__).with_name('scan_docs_privacy.py')
        spec = importlib.util.spec_from_file_location('privacy', path)
        self.module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.module)

    def test_private_identifiers_are_reported_without_values(self):
        sensitive = ['00008030-0011223344556677',
                     '01234567-89AB-CDEF-0123-456789ABCDEF',
                     '/Users/privateperson/game', 'person@example.org',
                     '192.168.15.42', 'adb -s abcdef1234567890 shell',
                     '203.0.113.42', 'https://person:password@server.test/',
                     'https://server.test/?token=private-access-token',
                     '-----BEGIN PRIVATE KEY-----',
                     'DEVELOPMENT_TEAM = ABC1234567',
                     'certificate fingerprint ' + 'A' * 40,
                     'Authorization: Bearer private-access-token']
        for value in sensitive:
            with self.subTest(value=value):
                findings = self.module.scan_text(value)
                self.assertTrue(findings)
                self.assertNotIn(value, repr(findings))

    def test_public_technical_details_and_placeholders_are_allowed(self):
        text = ('iPhone 11, iOS 18.0.1, 2.8 GB RAM; dccc979\n'
                'http://127.0.0.1:18080 https://developer.android.com\n'
                'com.apple.developer.kernel.increased-memory-limit\n'
                'adb -s <ANDROID_DEVICE> shell\n'
                'DEVELOPMENT_TEAM = <SIGNING_TEAM>\n'
                'SHA-256 ' + '1' * 64)
        self.assertEqual(self.module.scan_text(text), [])

    def test_reports_file_and_line_only(self):
        with tempfile.TemporaryDirectory() as root:
            path = pathlib.Path(root) / 'report.md'
            path.write_text('Public\n/Users/privateperson/game\n')
            findings = self.module.scan_file(path)
            self.assertEqual(findings[0][0], 2)
            self.assertNotIn('privateperson', repr(findings))


if __name__ == '__main__':
    unittest.main()
