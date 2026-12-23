"""Shared desktop build checks. The source digest is NOT a Git revision."""
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import subprocess
import tempfile
import tomllib


def source_id(root):
    # Use the same byte selection on a prepared checkout and extracted Source0.
    files = runpy.run_path(str(root / 'tools/linux-source-archive.py'))['contents']()
    diag = 'crates/ptsr-app/tests/diagnostics.rs'
    files['ptsr-src/' + diag] = (root / diag).read_bytes()
    pairs = sorted((key, hashlib.sha256(value).hexdigest()) for key, value in files.items())
    return hashlib.sha256(json.dumps(pairs, separators=(',', ':')).encode()).hexdigest()


APP_TESTS = ('diagnostics', 'protected_preview')


def report_sources(root):
    # Integration tests are checkout inputs, not part of the RPM payload.
    paths = ['Cargo.lock', 'PREVIEW_BUILD',
             *(f'crates/ptsr-app/tests/{name}.rs' for name in APP_TESTS)]
    return {path: hashlib.sha256((root / path).read_bytes()).hexdigest() for path in paths}


def desktop_version(root, manifest):
    version = manifest['workspace']['package']['version']
    label = (root / 'PREVIEW_BUILD').read_text('utf8').strip()
    return f'PTSR {version} ({label})'


def verify_report_inputs(root, report):
    # Compare each report to the prepared tree, not just to its counterpart:
    # two stale reports can agree, including on the desktop digest.
    if report['desktop']['source_sha256'] != source_id(root):
        raise RuntimeError('desktop report source mismatch')
    manifest = tomllib.loads((root / 'Cargo.toml').read_text('utf8'))
    if report['desktop'].get('version') != desktop_version(root, manifest):
        raise RuntimeError('desktop report version mismatch')
    if report['sources'] != report_sources(root):
        raise RuntimeError('CI report input mismatch')


def verify_windows_package(root, report):
    # Check against this checkout, not a path or a list of files from a report.
    paths = ('Cargo.toml', 'PREVIEW_BUILD', 'tools/check-windows-ci.py', 'tools/ci-desktop.py', 'tools/ci-rust.py',
             'tools/windows-tests.json', 'tools/linux-source-archive.py', 'tools/sbom.py',
             'tools/check-linux-ci.py',
             'qa/tests/test_linux_source_archive.py', 'qa/tests/test_sbom.py',
             'qa/tests/test_r5_archive.py', 'qa/tests/test_r5_package_gates.py')
    manifest = {name: hashlib.sha256((root / name).read_bytes()).hexdigest()
                for name in paths}
    if report.get('package_inputs') != manifest:
        raise RuntimeError('Windows package report input mismatch')

    verify_package_variants(root, report.get('python'))


def verify_package_variants(root, results):
    # Count parent successes AND compare each full multiset. A repeated
    # success for one fault must not stand in for another missing fault.
    if not isinstance(results, dict):
        raise RuntimeError('invalid Windows package report')
    archive = 'test_linux_source_archive.SourceArchive.'
    gates = 'test_r5_package_gates.WindowsEvidence.'
    covered = []

    def require_case(case, variants):
        suite = results.get(case.partition('.')[0])
        if (not isinstance(suite, dict) or not isinstance(suite.get('passed'), list)
                or not all(isinstance(item, str) for item in suite['passed'])):
            raise RuntimeError('invalid Windows package report')
        for field in ('skips', 'subtests'):
            if (not isinstance(suite.get(field), list)
                    or not all(isinstance(pair, list) and len(pair) == 2
                               and all(isinstance(item, str) for item in pair)
                               for pair in suite[field])):
                raise RuntimeError('invalid Windows package report')
        wanted = sorted(f'{case} ({params})' for params in variants)
        seen = sorted(sub for parent, sub in suite['subtests'] if parent == case)
        skipped = any(name == case or name in wanted for name, _ in suite['skips'])
        if skipped or suite['passed'].count(case) != 1 or seen != wanted:
            raise RuntimeError(f'Windows package report variant mismatch: {case}')
        covered.append(case)

    for case, field, values in (
        (archive + 'test_misplaced_artwork', 'name', ('ptsr.png', 'session-icons.png')),
        (archive + 'test_eframe_default_icon', 'variant', ('damaged', 'launcher')),
        (archive + 'test_linux_report_last_link', 'fault', ('artifact', 'receipt', 'replaced', 'none')),
        (gates + 'test_report_checkout_changes', 'fault', ('driver', 'linux', 'policy', 'source', 'build', 'none')),
        (gates + 'test_receipt_publication', 'fault', ('before', 'during', 'receipt', 'winner', 'none')),
    ):
        require_case(case, (f'{field}={value!r}' for value in values))

    # Methods without subtests must also pass exactly once.
    for method in ('test_build_inputs', 'test_truncated_gzip'):
        require_case(archive + method, ())

    launcher = []
    for key, value, wrong in (('Exec', 'ptsr', 'other'), ('Icon', 'ptsr', 'old'),
                              ('Type', 'Application', 'Link'), ('Terminal', 'false', 'true')):
        for variant in ('', f'{key}={wrong}\n', f'{key}={value}\n' * 2):
            launcher.append(f'key={key!r}, variant={variant!r}')
    require_case(archive + 'test_launcher_agrees_with_rpm', launcher)

    # These are Source0 member names, not filesystem paths supplied by the report.
    manifest = tomllib.loads((root / 'Cargo.toml').read_text('utf8'))
    patches = manifest['patch']['crates-io']
    lib = f"ptsr-src/{patches['eframe']['path']}/src/lib.rs"
    stream = f"ptsr-src/{patches['virtual-file-transfer']['path']}/src/windows/stream.rs"
    members = [('omit', lib), ('duplicate', lib), ('link', lib), ('omit', stream),
               ('omit', 'ptsr-src/crates/ptsr-app/src/main.rs'), ('change', 'ptsr-src/Cargo.lock')]
    require_case(archive + 'test_incomplete_or_altered',
                 (f'variant={op!r}, name={path!r}' for op, path in members))

    # Check version and preview label independently, even when the other matches.
    package = manifest['workspace']['package']['version']
    label = (root / 'PREVIEW_BUILD').read_text('utf8').strip()
    versions = (None, '', f'PTSR {package} ({label}) ', f'PTSR {package} ({label}-old)',
                f'PTSR {package}-old ({label})')
    require_case(archive + 'test_report_version', (f'value={value!r}' for value in versions))

    # The coverage check must itself run once, including all four faults for
    # each required parent. Derive these names from the policy, not the report.
    require_case(gates + 'test_package_report_variants', [
        f'case={parent!r}, fault={fault!r}'
        for parent in covered for fault in ('missing', 'duplicate', 'skipped', 'both')
    ])


def verify_preview_report(root, report, platform, expected_sha256, *,
                          diagnostics_sha256=None, diagnostics_path=None,
                          selected_diagnostics=None):
    """Return the expected filtered count; standalone verification requires a full run.

    Only targeted test callers can supply an independent list of selected cases.
    Never infer that list or either executable digest from the saved report.
    """
    filtered = 0
    if platform == 'windows':
        verify_windows_package(root, report)
    elif platform == 'linux':
        paths = ('tools/check-linux-ci.py', 'tools/ci-desktop.py',
                 'tools/linux-source-archive.py', 'tools/ci-rust.py')
        manifest = {name: hashlib.sha256((root / name).read_bytes()).hexdigest()
                    for name in paths}
        if report.get('linux_tools') != manifest:
            raise RuntimeError('Linux CI tool input mismatch')
    else:
        raise ValueError('unknown CI platform')
    verify_report_inputs(root, report)
    source = 'crates/ptsr-app/tests/protected_preview.rs'
    expected = {'partial_local_copy_cannot_replace_or_reuse_a_preview': 'ok'}
    if platform == 'windows' and 'tests' not in report:
        group = report['rust']['groups']['workspace']
        target = 'tests/protected_preview.rs:protected_preview'
        cases = group['cases']
        artifact = group['artifacts'][target]
        expected_source = report['sources'][source]
        # Bind the saved target to the reviewed policy for this checkout, not
        # to a path or a version supplied by the report itself.
        validator = runpy.run_path(str(root / 'tools/ci-rust.py'))
        rules = validator['decode']((root / 'tools/windows-tests.json').read_bytes())
        contract = validator['qualify'](root, rules)['workspace']
        manifest = hashlib.sha256((root / 'crates/ptsr-app/Cargo.toml').read_bytes()).hexdigest()
        for name in APP_TESTS:
            key = f'tests/{name}.rs:{name}'
            if group['targets'].get(key) != contract['targets'][key]:
                raise RuntimeError('wrong Windows integration target')
            item = group['artifacts'][key]
            if item.get('manifest') != manifest or item.get('source') != report['sources'][
                    f'crates/ptsr-app/tests/{name}.rs']:
                raise RuntimeError('wrong Windows integration input')
            if (not re.fullmatch(name + r'-[0-9a-f]+\.exe', item['exe'])
                    or not re.fullmatch('[0-9a-f]{64}', item['sha256'])):
                raise RuntimeError('wrong Windows integration executable')
        sibling = 'tests/diagnostics.rs:diagnostics'
        if group['artifacts'][sibling]['sha256'] == artifact['sha256']:
            raise RuntimeError('reused Windows integration executable')
        if group['artifacts'][sibling]['sha256'] != diagnostics_sha256:
            raise RuntimeError('diagnostics executable mismatch')
        inventory = contract['cases'][sibling]
        if selected_diagnostics is None:
            selected_diagnostics = list(inventory)
        if (not selected_diagnostics or len(set(selected_diagnostics)) != len(selected_diagnostics)
                or any(inventory.get(key) != 'ok' for key in selected_diagnostics)
                or cases.get(sibling) != dict.fromkeys(selected_diagnostics, 'ok')):
            raise RuntimeError('wrong Windows diagnostics cases')
        filtered = len(inventory) - len(selected_diagnostics)
    elif platform == 'linux' and 'rust' not in report:
        target = 'protected_preview'
        cases = report['tests']
        artifact = report['artifacts'][target]
        expected_source = source
        # Check the companion even when target/ was not retained. The runner
        # supplies its path as an identifier, never as a path to open.
        if (not isinstance(diagnostics_path, str)
                or not re.fullmatch(r'debug/deps/diagnostics-[0-9a-f]+', diagnostics_path)
                or not isinstance(diagnostics_sha256, str)
                or not re.fullmatch('[0-9a-f]{64}', diagnostics_sha256)
                or diagnostics_sha256 == expected_sha256):
            raise RuntimeError('invalid Linux diagnostics identity')
        wanted = dict(kind='test', path=diagnostics_path, sha256=diagnostics_sha256,
                      source='crates/ptsr-app/tests/diagnostics.rs', features=['default', 'desktop'])
        if report['artifacts'].get('diagnostics') != wanted:
            raise RuntimeError('wrong Linux diagnostics artifact')
        inventory = runpy.run_path(str(root / 'tools/check-linux-ci.py'))['CASES']
        if (cases.get('diagnostics') != dict.fromkeys(inventory, 'ok')
                or any(inventory.intersection(rows) for name, rows in cases.items()
                       if name != 'diagnostics')):
            raise RuntimeError('wrong Linux diagnostics cases')
        if artifact['kind'] != 'test':
            raise RuntimeError('wrong preview target kind')
    else:
        raise RuntimeError('wrong CI report platform')
    # Equal test names and sources do not identify a build. Use an independent
    # digest from the test runner, never a path supplied by a saved report.
    if (not re.fullmatch('[0-9a-f]{64}', expected_sha256)
            or artifact['sha256'] != expected_sha256):
        raise RuntimeError('preview executable mismatch')
    if artifact['source'] != expected_source:
        raise RuntimeError('wrong preview target source')
    if cases.get(target) != expected or any(
            expected.keys() & rows.keys() for key, rows in cases.items() if key != target):
        raise RuntimeError('missing, repeated or unsuccessful protected preview test')
    return filtered


def check_preview_output(platform, raw, filename, exact_path=None):
    text = raw.decode('utf8').replace('\r\n', '\n')
    if not text.endswith('\n') or '\r' in text:
        raise RuntimeError('truncated or malformed preview log')
    lines = [line for line in text.split('\n') if line.strip()]
    case = 'partial_local_copy_cannot_replace_or_reuse_a_preview'
    if platform == 'windows':
        # Inspect the recorded path as text. Never open a path taken from a log.
        headers = [(i, line.strip()) for i, line in enumerate(lines)
                   if re.match(r'Running tests[\\/]protected_preview\.rs\b', line.strip())]
        if len(headers) != 1 or sum(line.strip().startswith(f'test {case} ... ')
                                    for line in lines) != 1:
            raise RuntimeError('ambiguous preview result')
        start, header = headers[0]
        path = (re.escape(str(exact_path)) if exact_path else
                r'[A-Za-z]:[\\/].*[\\/]target[\\/]debug[\\/]deps[\\/]' + re.escape(filename))
        if not re.fullmatch(r'Running tests[\\/]protected_preview\.rs \(' + path + r'\)', header):
            raise RuntimeError('wrong preview runner path')
        lines = lines[start + 1:]
        end = next((i for i, line in enumerate(lines)
                    if line.strip().startswith(('Running ', 'Doc-tests '))), len(lines))
        lines = lines[:end]
    if (len(lines) != 3 or lines[:2] != ['running 1 test', f'test {case} ... ok']
            or not re.fullmatch(r'test result: ok\. 1 passed; 0 failed; 0 ignored; 0 measured; '
                                r'0 filtered out; finished in \d+(?:\.\d+)?s', lines[2])):
        raise RuntimeError('incomplete preview run')
    return case


def verify_diagnostics_section(raw, group, filtered, *, exact_path=None):
    # Match the companion test to the same Cargo output directory. Never open
    # paths from the log. This is not a substitute for the full CI inventory.
    lines = [line.strip().replace('\\', '/') for line in raw.decode('utf8').splitlines()
             if line.strip()]
    folders = set()
    for name in APP_TESTS:
        key = f'tests/{name}.rs:{name}'
        exe = group['artifacts'][key]['exe']
        prefix = f'Running tests/{name}.rs '
        headers = [i for i, line in enumerate(lines) if line.startswith(prefix)]
        if len(headers) != 1:
            raise RuntimeError('missing or repeated integration header')
        start = headers[0]
        match = re.fullmatch(r'\(([A-Za-z]:/.*/target/debug/deps/)' + re.escape(exe) + r'\)',
                             lines[start][len(prefix):])
        if not match:
            raise RuntimeError('integration runner mismatch')
        folders.add(match[1])
        if name == 'diagnostics':
            # Only the issuing runner has the original absolute path. A saved
            # receipt is portable and binds the exact log by its digest.
            if exact_path is not None and match[1] + exe != exact_path.as_posix():
                raise RuntimeError('wrong diagnostics runner path')
            end = next((i for i in range(start + 1, len(lines))
                        if lines[i].startswith(('Running ', 'Doc-tests '))), len(lines))
            section = lines[start + 1:end]
            rows = sorted(f'test {case} ... {status}' for case, status in group['cases'][key].items())
            size = len(rows)
            if (len(section) != size + 2 or sorted(section[1:-1]) != rows
                    or section[0] != f'running {size} test' + ('s' if size != 1 else '')
                    or not re.fullmatch(rf'test result: ok\. {size} passed; 0 failed; 0 ignored; '
                                        rf'0 measured; {filtered} filtered out; finished in \d+(?:\.\d+)?s',
                                        section[-1])):
                raise RuntimeError('wrong diagnostics runner section')
    if len(folders) != 1:
        raise RuntimeError('different Windows integration directories')


def diagnostics_receipt(item, log_hash, filtered):
    """Independent runner record, not a signature or a replacement for the test log."""
    name, digest = item['exe'], item['sha256']
    if (not re.fullmatch(r'diagnostics-[0-9a-f]+\.exe', name)
            or not all(re.fullmatch('[0-9a-f]{64}', h) for h in (digest, log_hash))
            or type(filtered) is not int or filtered < 0):
        raise RuntimeError('invalid diagnostics receipt fields')
    return (f'PTSR-diagnostics-v1 windows\n{digest}  {name}\n'
            f'{log_hash}  runner-output\n{filtered} filtered\n').encode('ascii')


def linux_diagnostics_receipt(report, raw, expected, log_digest):
    """Bind the complete Linux libtest output to the checked Cargo artifact."""
    item = report['artifacts']['diagnostics']
    if (not all(isinstance(value, str) and re.fullmatch('[0-9a-f]{64}', value)
                for value in (expected, log_digest))
            or item['sha256'] != expected
            or not re.fullmatch(r'debug/deps/diagnostics-[0-9a-f]+', item['path'])
            or report.get('diagnostics_log_sha256') != log_digest
            or hashlib.sha256(raw).hexdigest() != log_digest):
        raise RuntimeError('Linux diagnostics log or executable mismatch')
    # verify_preview_report checks these names against the independent CI policy.
    cases = report['tests']['diagnostics']
    rows = sorted(f'test {name} ... ok' for name in cases)
    size = len(rows)
    lines = [line for line in raw.decode('utf8').split('\n') if line]
    if (not raw.endswith(b'\n') or not size or set(cases.values()) != {'ok'}
            or len(lines) != size + 2 or sorted(lines[1:-1]) != rows
            or lines[0] != f'running {size} tests'
            or not re.fullmatch(rf'test result: ok\. {size} passed; 0 failed; 0 ignored; '
                                r'0 measured; 0 filtered out; finished in \d+(?:\.\d+)?s',
                                lines[-1])):
        raise RuntimeError('incomplete Linux diagnostics run')
    return (f"PTSR-diagnostics-v1 linux\n{expected}  {item['path']}\n"
            f'{log_digest}  runner-output\n{size} passed\n').encode('ascii')


def verify_preview_files(folder, report, platform, expected, log_digest, *,
                         diagnostics_sha256=None, diagnostics_filtered=0,
                         diagnostics_log_sha256=None):
    """Verify a saved receipt against two independent runner digests and raw output."""
    if not all(re.fullmatch('[0-9a-f]{64}', value) for value in (expected, log_digest)):
        raise RuntimeError('invalid runner digest')
    if platform == 'windows':
        group = report['rust']['groups']['workspace']
        name = group['artifacts']['tests/protected_preview.rs:protected_preview']['exe']
        recorded = group['logs'][-1]
        log = 'workspace.log'
        suffix = r'\.exe'
    elif platform == 'linux':
        prefix = 'debug/deps/'
        path = report['artifacts']['protected_preview']['path']
        if not path.startswith(prefix):
            raise RuntimeError('wrong preview artifact path')
        name = path[len(prefix):]
        recorded = report['preview_log_sha256']
        log = 'protected_preview.log'
        suffix = ''
    else:
        raise RuntimeError('unknown preview platform')
    if not re.fullmatch('protected_preview-[0-9a-f]+' + suffix, name):
        raise RuntimeError('invalid preview artifact name')
    raw = (folder / log).read_bytes()
    if recorded != log_digest or hashlib.sha256(raw).hexdigest() != log_digest:
        raise RuntimeError('preview runner log mismatch')
    case = check_preview_output(platform, raw, name)
    if platform == 'windows':
        verify_diagnostics_section(raw, group, diagnostics_filtered)
        diagnostic = group['artifacts']['tests/diagnostics.rs:diagnostics']
        if diagnostic['sha256'] != diagnostics_sha256:
            raise RuntimeError('diagnostics executable mismatch')
        record = (folder / 'windows-diagnostics.sha256').read_bytes()
        if record != diagnostics_receipt(diagnostic, log_digest, diagnostics_filtered):
            raise RuntimeError('diagnostics receipt mismatch')
    else:
        diagnostic = linux_diagnostics_receipt(
            report, (folder / 'diagnostics.log').read_bytes(),
            diagnostics_sha256, diagnostics_log_sha256)
        if (folder / 'linux-diagnostics.sha256').read_bytes() != diagnostic:
            raise RuntimeError('Linux diagnostics receipt mismatch')
    receipt = (folder / f'{platform}-preview.sha256').read_bytes()
    if receipt != (f'PTSR-preview-v1 {platform}\n{expected}  {name}\n'
                   f'{log_digest}  runner-output\n{case} ok\n').encode('ascii'):
        raise RuntimeError('preview receipt mismatch')


def preview_receipt(out, platform, binary, expected, raw):
    """Record only the validated result and hashes, not paths or raw output.

    Call with a checked Cargo artifact and the successful runner's bytes.
    Keep the receipt separately from the report. It is not a signature.
    """
    suffix = {'windows': r'\.exe', 'linux': ''}[platform]
    if (binary.parent != out / 'target/debug/deps' or binary.resolve(strict=True) != binary
            or not binary.is_file() or binary.stat().st_nlink != 1
            or not re.fullmatch('protected_preview-[0-9a-f]+' + suffix, binary.name)):
        raise RuntimeError('wrong preview executable')
    with binary.open('rb') as stream:
        digest = hashlib.file_digest(stream, 'sha256').hexdigest()
    if digest != expected:
        raise RuntimeError('changed preview executable')
    case = check_preview_output(platform, raw, binary.name, binary)
    receipt = (f'PTSR-preview-v1 {platform}\n{digest}  {binary.name}\n'
               f'{hashlib.sha256(raw).hexdigest()}  runner-output\n{case} ok\n').encode('ascii')
    return receipt


def _publish_linux_preview(out, raw, receipt):
    # Readers require both files. Link the receipt last; never overwrite
    # an earlier run. A crash can still leave a log without a receipt.
    log = out / 'protected_preview.log'
    stamp = out / 'linux-preview.sha256'
    for path in (log, stamp):
        if os.path.lexists(path):
            raise FileExistsError(path)
    with tempfile.TemporaryDirectory(dir=out, prefix='.preview-') as tmp:
        stage = Path(tmp)
        for path, data in ((log, raw), (stamp, receipt)):
            if (stage / path.name).write_bytes(data) != len(data):
                raise OSError('short preview write')
        staged_log = stage / log.name
        os.link(staged_log, log)
        try:
            os.link(stage / stamp.name, stamp)
        except BaseException:
            try:
                if staged_log.samefile(log) and staged_log.read_bytes() == raw:
                    log.unlink()
            except FileNotFoundError:
                pass
            except OSError as cleanup:
                raise RuntimeError('failed to roll back preview log') from cleanup
            raise


def record_preview_run(out, platform, binary, expected, raw):
    receipt = preview_receipt(out, platform, binary, expected, raw)
    if platform == 'linux':
        _publish_linux_preview(out, raw, receipt)
        return expected
    with (out / f'{platform}-preview.sha256').open('xb') as stream:
        stream.write(receipt)
    return expected


def desktop(root, target, events, before, env):
    manifest = tomllib.loads((root / 'Cargo.toml').read_text('utf8'))
    renderer = manifest['patch']['crates-io']['eframe']['path']
    expected = {
        'ptsr': ('crates/ptsr-app', {'desktop'}),
        'ptsr_desktop': ('crates/ptsr-desktop', set()),
        'ptsr_rdp': ('crates/ptsr-rdp', {'desktop-session'}),
        'eframe': (renderer, {'accesskit', 'default_fonts', 'glow', 'x11', 'wayland'}),
    }
    if not events or events[-1] != {'reason': 'build-finished', 'success': True}:
        raise RuntimeError('incomplete desktop build')
    binary = target / 'debug' / ('ptsr.exe' if os.name == 'nt' else 'ptsr')
    features = {}
    for event in events:
        if event['reason'] != 'compiler-artifact' or event['profile']['test']:
            continue
        item = event['target']
        name = item['name']
        if name not in expected:
            continue
        folder, required = expected[name]
        kind, source = ('bin', 'main.rs') if name == 'ptsr' else ('lib', 'lib.rs')
        if (name in features or item['kind'] != [kind]
                or Path(event['manifest_path']) != root / folder / 'Cargo.toml'
                or Path(item['src_path']) != root / folder / 'src' / source
                or not required.issubset(event['features'])
                or (name == 'ptsr' and Path(event['executable'] or '') != binary)):
            raise RuntimeError('unexpected desktop artifact: ' + name)
        features[name] = sorted(event['features'])
    if features.keys() != expected.keys() or binary.resolve(strict=True) != binary:
        raise RuntimeError('missing desktop artifact')
    if source_id(root) != before:
        raise RuntimeError('desktop inputs changed')
    line = desktop_version(root, manifest)
    digest = hashlib.sha256(binary.read_bytes()).hexdigest()
    result = subprocess.run([binary, '--version'], env=env, cwd=target, check=True,
                            stdin=subprocess.DEVNULL, capture_output=True, timeout=20)
    if (result.stderr or result.stdout.decode().splitlines() != [line]
            or digest != hashlib.sha256(binary.read_bytes()).hexdigest()):
        raise RuntimeError('desktop identity mismatch')
    return dict(source_sha256=before, binary_sha256=digest, version=line, features=features)


if __name__ == '__main__':
    import argparse

    parser = argparse.ArgumentParser(
        description='Check protected_preview and diagnostics in two CI reports against this prepared tree.')
    parser.add_argument('windows', type=Path, help='headless.json')
    parser.add_argument('linux', type=Path, help='linux.json')
    for system in ('windows', 'linux'):
        parser.add_argument(f'--{system}-preview-sha256', required=True,
                            help=f'SHA-256 of the {system} test executable from the run, not the JSON')
        parser.add_argument(f'--{system}-log-sha256', required=True,
                            help=f'SHA-256 of the original {system} runner log, not the JSON')
    parser.add_argument('--windows-diagnostics-sha256', required=True,
                        help='SHA-256 of the Windows diagnostics test executable from the run')
    parser.add_argument('--linux-diagnostics-sha256', required=True,
                        help='SHA-256 of Linux diagnostics from the runner, not linux.json')
    parser.add_argument('--linux-diagnostics-path', required=True,
                        help='Linux Cargo diagnostics path relative to target/, not linux.json')
    parser.add_argument('--linux-diagnostics-log-sha256', required=True,
                        help='SHA-256 of Linux diagnostics stdout from the runner')
    args = parser.parse_args()
    if args.windows_preview_sha256 == args.linux_preview_sha256:
        parser.error('expected distinct platform executable digests')
    root = Path(__file__).resolve().parents[1]
    decode = runpy.run_path(str(root / 'tools/ci-rust.py'))['decode']
    try:
        for platform, path in [('windows', args.windows), ('linux', args.linux)]:
            expected = getattr(args, platform + '_preview_sha256')
            report = decode(path.read_bytes())
            filtered = verify_preview_report(
                root, report, platform, expected,
                diagnostics_sha256=getattr(args, platform + '_diagnostics_sha256'),
                diagnostics_path=args.linux_diagnostics_path if platform == 'linux' else None)
            log_digest = getattr(args, platform + '_log_sha256')
            verify_preview_files(path.parent, report, platform, expected, log_digest,
                                 diagnostics_sha256=getattr(args, platform + '_diagnostics_sha256'),
                                 diagnostics_filtered=filtered,
                                 diagnostics_log_sha256=args.linux_diagnostics_log_sha256)
    except (OSError, ValueError, TypeError, KeyError, IndexError, AttributeError, RuntimeError):
        parser.error(f'invalid {platform} integration evidence')
    print('protected_preview and diagnostics: reports and receipts match inputs, executables, logs and expected result')
