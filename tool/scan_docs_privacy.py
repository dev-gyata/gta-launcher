"""Check publishable documentation without printing matched private values.

This detects common identifiers and image metadata, not every possible secret.
Review screenshot pixels and prose manually before publishing.
"""
import argparse
import pathlib
import re
import struct

RULES = {
    'Apple device identifier': r'\b[0-9A-Fa-f]{8}-[0-9A-Fa-f]{16}\b',
    'UUID': r'\b[0-9A-Fa-f]{8}(?:-[0-9A-Fa-f]{4}){3}-[0-9A-Fa-f]{12}\b',
    'personal filesystem path': r'(?:/Users/|/home/|[A-Za-z]:\\Users\\)[^\s`<>"\']+',
    'email address': r'\b[\w.+-]+@[\w.-]+\.[A-Za-z]{2,}\b',
    'private network address': r'\b(?:10\.(?:\d{1,3}\.){2}\d{1,3}|192\.168\.\d{1,3}\.\d{1,3}|172\.(?:1[6-9]|2\d|3[01])\.\d{1,3}\.\d{1,3})\b',
    'network address': r'\b(?!127\.0\.0\.1\b)(?:\d{1,3}\.){3}\d{1,3}\b',
    'Android device selector': r'\badb\s+-s\s+(?!<|\$|emulator-)\S+',
    'signing team': r'(?i)(?:DEVELOPMENT_TEAM\s*=|team(?:\s+ID)?\s*[:=])\s*[A-Z0-9]{10}\b',
    'certificate fingerprint': r'(?i)(?:certificate|fingerprint|identity)[^\n]{0,80}\b[0-9a-f]{40}\b',
    'credential': r'(?i)(?:authorization\s*:\s*bearer\s+|(?:api[_-]?key|access[_-]?token|password|secret)\s*[:=]\s*)(?!<|\$)[\w./+=-]{8,}',
    'URL credential': r'(?i)https?://[^/\s<>]+:[^/\s<>]+@|[?&](?:token|api_key|key|secret|signature)=(?!<|\$)[^&\s<>]{8,}',
    'private key': r'-----BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY-----',
}


def scan_text(text):
    return [(text.count('\n', 0, match.start()) + 1, category)
            for category, pattern in RULES.items()
            for match in re.finditer(pattern, text)]


def scan_file(path):
    if path.suffix.lower() == '.png':
        data = path.read_bytes()
        if not data.startswith(b'\x89PNG\r\n\x1a\n'):
            return [(1, 'invalid PNG')]
        offset = 8
        findings = []
        while offset + 12 <= len(data):
            length = struct.unpack('>I', data[offset:offset + 4])[0]
            kind = data[offset + 4:offset + 8]
            if kind in (b'tEXt', b'iTXt', b'zTXt', b'eXIf'):
                findings.append((1, 'image metadata requires review'))
            offset += length + 12
        return findings
    return scan_text(path.read_text(errors='replace'))


def documentation_files(root):
    files = set(root.glob('*.md'))
    for folder in ('docs', 'native', 'tool'):
        for path in (root / folder).rglob('*'):
            if any(part in ('target', 'build', '.git', 'audio-licenses', '__pycache__') for part in path.parts):
                continue
            if path.is_file() and (path.suffix.lower() == '.md' or
                                  (folder == 'docs' and path.suffix.lower() in ('.txt', '.log', '.png'))):
                files.add(path)
    return sorted(files)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=pathlib.Path,
                        default=pathlib.Path(__file__).resolve().parent.parent)
    args = parser.parse_args()
    count = 0
    for path in documentation_files(args.root):
        for line, category in scan_file(path):
            print(f'{path.relative_to(args.root)}:{line}: {category}')
            count += 1
    print(f'Documentation privacy scan: {count} finding(s). Matched values are never printed.')
    return int(count != 0)


if __name__ == '__main__':
    raise SystemExit(main())
