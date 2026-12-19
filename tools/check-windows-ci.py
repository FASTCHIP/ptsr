"""Headless Windows x64 checks. Run with python -I -B in a disposable checkout.

Use a clean MSVC developer environment with Git, Rust (fmt, clippy), Python
and Node with bundled npm on PATH. Set private CARGO_HOME and npm_config_cache.
Keep ci-rust.py and windows-tests.json beside this script. Review changes
in test names, targets and skip reasons before updating the inventory;
never regenerate it blindly from the output of the job under test.
The output directory must be new, outside the checkout. --offline requires
preseeded Cargo and npm caches, including the six pinned patch inputs.
This does not run the GUI seed, ignored tests or the release qualification.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import shutil
import subprocess
import sys
import unittest

ROOT = Path(__file__).resolve().parents[1]
CORE = ROOT / 'crates/ptsr-desktop/qa/offline-core/Cargo.toml'
FIXTURE = ROOT / 'qa/fixture'


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def executable(name):
    found = shutil.which(name)
    require(found, 'not on PATH: ' + name)
    return Path(found).resolve()


def digest(path):
    with path.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


class Results(unittest.TestResult):
    def __init__(self):
        super().__init__()
        self.passed = []
        self.subtests = []

    def addSuccess(self, test):
        super().addSuccess(test)
        self.passed.append(test.id())

    def addSubTest(self, test, subtest, err):
        super().addSubTest(test, subtest, err)
        if err is None:
            self.subtests.append([test.id(), subtest.id()])


# Only these tests rely on private historical window evidence. A newly
# skipped synthetic test must fail CI even if all other cases still pass.
PRIVATE_CASES = {
    'test_r5_archive.RealR4Archive': 'preview-r4 delivery record is absent',
    'test_r5_archive.EvidenceReports.test_parent_appearance_report_cannot_stand_for_the_unpacked_EXE':
        'parent appearance report is absent',
    'test_r5_package_gates.AppearanceCases': 'private appearance run not included in source archive',
    'test_r5_package_gates.InteractiveCases': 'private SSH run not included in source archive',
    'test_r5_package_gates.R4BackwardCompatibility': 'private r4 run not included in source archive',
}


def expected_skip(name, reason):
    return PRIVATE_CASES.get(name, PRIVATE_CASES.get(name.rsplit('.', 1)[0])) == reason


def python_checks():
    report = {}
    for module in ('test_r5_archive', 'test_r5_package_gates', 'test_sbom',
                   'test_linux_source_archive'):
        suite = unittest.defaultTestLoader.discover(str(ROOT / 'qa/tests'), module + '.py')
        count = suite.countTestCases()
        result = Results()
        suite.run(result)
        for test, error in result.errors + result.failures:
            print(test.id(), error, file=sys.stderr)
        skipped = [[test.id(), reason] for test, reason in result.skipped]
        require(result.wasSuccessful() and not result.expectedFailures and result.passed
                and count == result.testsRun == len(result.passed) + len(skipped)
                and all(expected_skip(name, reason) for name, reason in skipped),
                f'{module}: failed, empty or unexpected skip')
        if module == 'test_linux_source_archive':
            artwork = module + '.SourceArchive.test_misplaced_artwork'
            require(result.passed.count(artwork) == 1 and
                    sorted(sub for case, sub in result.subtests if case == artwork) ==
                    [artwork + f" (name='{name}')" for name in ('ptsr.png', 'session-icons.png')],
                    'missing artwork regression or variant')
        print(module, 'passed', len(result.passed), 'NOT RUN', len(skipped), flush=True)
        report[module] = dict(passed=sorted(result.passed), skips=sorted(skipped),
                              subtests=sorted(result.subtests))
    return report


def check_fixture_lock(lock):
    packages = lock['packages']
    require('' in packages and len(packages) > 1, 'missing npm entries')
    for key, package in packages.items():
        if not key:
            continue
        match = re.fullmatch(r'node_modules/([a-z0-9-]+)', key)
        version = package['version']
        require(match and re.fullmatch(r'\d+\.\d+\.\d+', version), 'unexpected npm package')
        name = match[1]
        expected = f'https://registry.npmjs.org/{name}/-/{name}-{version}.tgz'
        require(package.get('resolved') == expected, 'nonportable npm source: ' + key)
        # npm ci checks the actual tarball against this SHA-512 SRI.
        require(re.fullmatch(r'sha512-[A-Za-z0-9+/]{85}[AQgw]==', package.get('integrity', '')),
                'missing or malformed npm integrity: ' + key)


def test_results(log):
    rows = re.findall(r'^test (\S+) \.\.\. (ok|ignored.*)$', log.read_text(encoding='utf8'), re.M)
    require(rows, f'no test results: {log.name}')
    return rows


def validate_rust(workspace, core):
    for test in ('independent_loopback', 'saved_book_one_login_pty_sftp_rotation_and_no_secret_fallback',
                 'terminal_replies::tests::drain_keeps_only_a_complete_prefix_and_resets_the_budget'):
        require(workspace.count((test, 'ok')) == 1, 'missing or repeated test: ' + test)
    expected = [('interleaved_terminals_keep_partial_text_and_replies_separate', 'ok')]
    for module in ('forwards', 'history', 'keys', 'pins', 'selection', 'share'):
        part = [(name.removeprefix('state::'), status) for name, status in workspace
                if name.startswith(f'state::{module}::')]
        require(part and all(status == 'ok' for _, status in part), 'missing state tests: ' + module)
        expected.extend(part)
    require(sorted(core) == sorted(expected), 'offline-core test set differs from workspace')
    return dict(passed=sum(status == 'ok' for _, status in workspace),
                ignored=sorted([name, status] for name, status in workspace if status != 'ok'),
                offline_core=len(core))


def check(out, offline):
    require(sys.platform == 'win32' and sys.flags.isolated, 'use python -I on Windows')
    require(not out.is_relative_to(ROOT), 'output must be outside the checkout')
    require(not (FIXTURE / 'node_modules').exists(), 'use a clean checkout')
    tools = ROOT / 'tools'
    entries = {p.name for p in tools.iterdir() if p.is_file()}
    for name in ('ci-rust.py', 'windows-tests.json'):
        require(name in entries, 'missing Windows CI input: tools/' + name)
    validator = runpy.run_path(str(tools / 'ci-rust.py'))
    contract = validator['decode']((tools / 'windows-tests.json').read_bytes())
    contract = validator['qualify'](ROOT, contract)
    out.mkdir()
    env = os.environ.copy()
    for key in ('NODE_PATH', 'NODE_OPTIONS', 'RUSTC_WRAPPER', 'RUSTC_WORKSPACE_WRAPPER'):
        env.pop(key, None)
    env.update(CARGO_TARGET_DIR=str(out / 'target'), CARGO_TERM_COLOR='never',
               CARGO_INCREMENTAL='0')
    if offline:
        env.update(CARGO_NET_OFFLINE='true', npm_config_offline='true')
    cargo = executable('cargo.exe')
    node = executable('node.exe')
    npm = node.parent / 'node_modules/npm/bin/npm-cli.js'
    require(npm.is_file(), 'bundled npm required')

    def run(label, *cmd, split=False):
        print('checking', label, flush=True)
        log = out / (label + '.log')
        with log.open('xb') as f, (out / (label + '.err')).open('xb') as err:
            result = subprocess.run(cmd, cwd=ROOT, stdin=subprocess.DEVNULL,
                                    env=env, stdout=f, stderr=err if split else subprocess.STDOUT)
        if result.returncode and (label in ('workspace', 'core') or label.startswith('probe-')):
            # Preserve the failure without publishing test stdout or profile data.
            failed = re.findall(r'^test ([A-Za-z0-9_:]+) \.\.\. FAILED$',
                                log.read_text(encoding='utf-8', errors='replace'), re.M)
            text = log.read_text(encoding='utf-8', errors='replace')
            stats = re.findall(r'^PTY_STATS (\d{1,8}(?: \d{1,8}){5})$', text, re.M)
            print('PTY counters:', stats[:1], file=sys.stderr)
            sites = re.findall(r'panicked at (?:[A-Za-z]:)?(?:[^\r\n:]*[/\\])?([A-Za-z0-9_.-]+\.rs:\d+:\d+):', text)
            errors = re.findall(r'\b(?:os error |code: )(\d{1,6})\b', text)
            print(f'{label}: exit={result.returncode} failed tests={failed} '
                  f'sites={sites[:10]} codes={errors[:10]}', file=sys.stderr)
        result.check_returncode()
        return log

    arch = run('node', node, '-p', 'process.platform + ":" + process.arch')
    require(arch.read_bytes().splitlines() == [b'win32:x64'], 'Windows x64 Node required')
    require(shutil.which(env.get('RC', 'rc.exe'), path=env['PATH']), 'missing resource compiler')
    prep = (sys.executable, '-I', '-B', ROOT / 'tools/prepare-rdp-deps.py')
    run('prepare', *prep, *([] if offline else ['--download']))
    verified = run('verify', *prep, '--check')
    require(json.loads(verified.read_bytes())['verified_packages'] == 6, 'patch set mismatch')
    identity = runpy.run_path(str(Path(__file__).with_name('ci-desktop.py')))
    before = identity['source_id'](ROOT)
    check_fixture_lock(json.loads((FIXTURE / 'package-lock.json').read_bytes()))
    run('npm', node, npm, 'ci', '--prefix', FIXTURE, '--ignore-scripts', '--omit=optional',
        '--no-audit', '--no-fund')
    env.update(PTSR_QA_NODE=str(node), PTSR_QA_SSH2=str(FIXTURE / 'node_modules/ssh2'),
               PTSR_QA_NODE_PTY=str(FIXTURE / 'node_modules/node-pty'))
    run('fixture', node, FIXTURE / 'check-ssh.cjs')
    checks = python_checks()
    import time
    failures = []
    for variant in ['late','expr','cwd','keys','long']:
        env['PTSR_LOCAL_PROBE']=variant
        start=time.monotonic()
        try:
            run(f'probe-{variant}', cargo, 'test', '--locked', '-p', 'ptsr-terminal', '--test', 'local_shell', 'default_powershell', '--', '--test-threads=1')
        except subprocess.CalledProcessError:
            failures.append(variant)
        print('PTY result',variant,variant not in failures,round(time.monotonic()-start,2),flush=True)
    env.pop('PTSR_LOCAL_PROBE')
    require(not failures, 'PTY control failures: '+str(failures))
    run('fmt', cargo, 'fmt', '--all', '--', '--check')
    run('clippy', cargo, 'clippy', '--locked', '--workspace', '--all-targets', '--', '-D', 'warnings')
    seed = run('seed', cargo, 'build', '--locked', '-p', 'ptsr-app', '--example',
               'seed_ssh_interactive', '--message-format=json', split=True)
    example = out / 'target/debug/examples/seed_ssh_interactive.exe'
    events = [json.loads(line) for line in seed.read_bytes().splitlines()]
    built = [x for x in events if x.get('executable') and Path(x['executable']) == example]
    require(len(built) == 1 and built[0]['target']['kind'] == ['example']
            and Path(built[0]['target']['src_path']) == ROOT / 'crates/ptsr-app/examples/seed_ssh_interactive.rs'
            and not built[0]['profile']['test'], 'wrong example')
    original = digest(example)
    evidence = {}
    for key, directory, selection, manifest in (
        ('workspace', 'target', ['--workspace'], ROOT / 'Cargo.toml'),
        ('core', 'core-target', ['--lib'], CORE),
    ):
        folder = out / directory
        env['CARGO_TARGET_DIR'] = str(folder)
        opts = ['--locked', '--manifest-path', manifest]
        meta = run(key + '-meta', cargo, 'metadata', '--format-version', '1', '--no-deps',
                   *opts, split=True)
        command = [cargo, 'test', *opts, *selection]
        build = run(key + '-build', *command, '--no-run', '--message-format=json', split=True)
        evidence[key] = validator['suite'](
            ROOT, folder, meta, build, contract[key],
            lambda: run(key, *command, '--', '--test-threads=2'))
    env['CARGO_TARGET_DIR'] = str(out / 'target')
    require(digest(example) == original, 'example changed during tests')
    rust = validate_rust(test_results(out / 'workspace.log'), test_results(out / 'core.log'))
    rust['groups'] = evidence
    build = out / 'workspace-build.log'
    print('workspace passed', rust['passed'], 'NOT RUN', len(rust['ignored']),
          'offline-core passed', rust['offline_core'], flush=True)
    events = [json.loads(line) for line in build.read_bytes().splitlines()]
    desktop = identity['desktop'](ROOT, out / 'target', events, before, env)
    with (out / 'headless.json').open('x', encoding='utf8') as f:
        json.dump(dict(python=checks, rust=rust, desktop=desktop,
                       example_sha256=original, native_gui='NOT RUN'), f, indent=2)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output', type=Path)
    parser.add_argument('--offline', action='store_true')
    args = parser.parse_args()
    check(args.output.resolve(), args.offline)
