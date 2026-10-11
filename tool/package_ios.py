"""Package a no-codesign device build with its required signing metadata.

The IPA has no developer signature. Re-signers must explicitly apply the
included entitlements using a provisioning profile authorizing both capabilities.
"""
import argparse
import pathlib
import plistlib
import shutil
import tempfile
import zipfile

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--app', default='build/ios/iphoneos/Runner.app')
parser.add_argument('--output', default='build/ios/ipa/playgta5-launcher-ios-unsigned.ipa')
args = parser.parse_args()
root = pathlib.Path(__file__).resolve().parent.parent
app = pathlib.Path(args.app).resolve()
output = pathlib.Path(args.output).resolve()
entitlements = root / 'ios/Runner/Runner.entitlements'
assert (app / 'Frameworks/pg_runtime.framework/pg_runtime').is_file(), 'native runtime missing'
with (app / 'Info.plist').open('rb') as file:
    assert float(plistlib.load(file)['MinimumOSVersion']) == 18.0
with entitlements.open('rb') as file:
    capabilities = plistlib.load(file)
assert capabilities['com.apple.developer.kernel.increased-memory-limit']
assert capabilities['com.apple.developer.kernel.extended-virtual-addressing']
output.parent.mkdir(parents=True, exist_ok=True)
with tempfile.TemporaryDirectory(prefix='pg-ios-package-') as temporary:
    stage = pathlib.Path(temporary)
    shutil.copytree(app, stage / 'Payload' / app.name, symlinks=False)
    # Flutter generates code-asset framework plists with its default iOS floor.
    # Match this unsigned package's runtime metadata to its actual iOS 18 binary.
    runtime_plist = stage / 'Payload' / app.name / 'Frameworks/pg_runtime.framework/Info.plist'
    with runtime_plist.open('rb') as file:
        runtime_info = plistlib.load(file)
    runtime_info['MinimumOSVersion'] = '18.0'
    with runtime_plist.open('wb') as file:
        plistlib.dump(runtime_info, file)
    shutil.copy2(entitlements, stage / 'SigningEntitlements.plist')
    (stage / 'SIGNING.txt').write_text(
        'Unsigned device build. When re-signing, apply SigningEntitlements.plist.\n'
        'The provisioning profile must authorize increased-memory-limit and extended-virtual-addressing.\n'
        'Copying metadata alone does not grant capabilities. Enable JIT before native gameplay.\n')
    with zipfile.ZipFile(output, 'w', zipfile.ZIP_DEFLATED) as archive:
        for path in sorted(stage.rglob('*')):
            if path.is_file():
                archive.write(path, path.relative_to(stage))
print(output)
