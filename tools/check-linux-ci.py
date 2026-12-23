"""Linux headless CI on a disposable, prepared workspace (not RPM %check).

Run python3 -I -B tools/check-linux-ci.py OUTPUT from the root with a
private preseeded CARGO_HOME or offline vendor config. Use a clean build
environment and an absent output directory outside the sources. The app
integration tests are checkout inputs, not members of RPM Source0.
"""
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import subprocess as sp
import sys
import tempfile


CASES = {
    'diagnostics_idle_policy_is_persisted_and_language_independent',
    'diagnostics_idle_policy_refuses_invalid_duration_privately',
    'diagnostics_missing_directory_is_private',
    'diagnostics_policy_keeps_the_report_limit',
    'diagnostics_separates_protocols_across_restarts',
    'diagnostics_ssh_clipboard_uses_saved_choices_in_both_languages',
}
INTEGRATION = {
    'diagnostics': CASES,
    'protected_preview': {'partial_local_copy_cannot_replace_or_reuse_a_preview'},
}
INTEGRATION_SOURCES = tuple(f'crates/ptsr-app/tests/{key}.rs' for key in INTEGRATION)
APP_TESTS = ['-p', 'ptsr-app', *(arg for key in INTEGRATION for arg in ('--test', key))]
SKIP = ('ptsr-desktop', 'terminal::mouse::tests::right_click_reads_only_private_native_clipboard',
        'ignored, requires qa/windows-private-mouse-clipboard.py')


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def linux_tools(root):
    # The producer and the standalone reader are not members of Source0.
    return {f'tools/{name}': sha(root / 'tools' / name) for name in (
        'check-linux-ci.py', 'ci-desktop.py', 'linux-source-archive.py', 'ci-rust.py')}


def input_hashes(root):
    return {p: sha(root / p) for p in ('Cargo.lock', 'PREVIEW_BUILD', *INTEGRATION_SOURCES)}


def verify_inputs(root, sources, files, artifacts):
    # Rebuild the full input set: walking only the stored keys would miss a lost entry.
    require(input_hashes(root) == sources and files.keys() == artifacts.keys()
            and all(sha(path) == artifacts[k]['sha256'] for k, path in files.items()),
            'inputs changed')


def check_cases(key, names):
    if key in INTEGRATION:
        require(names == INTEGRATION[key], 'unexpected Linux test set: ' + key)


def check_targets(keys, packages):
    require(keys == packages | set(INTEGRATION) | {'ptsr'}, 'missing or unexpected artifact')


def suite(key, binary, out, record_output):
    home = out / key
    home.mkdir(mode=0o700)
    env = dict(PATH='/usr/bin:/bin', HOME=str(home), TMPDIR=str(home), LANG='C.UTF-8')
    for name in ('CONFIG_HOME', 'DATA_HOME', 'CACHE_HOME', 'RUNTIME_DIR'):
        folder = home / name
        folder.mkdir(mode=0o700)
        env['XDG_' + name] = str(folder)

    def run(*options, timeout=120):
        return sp.run([binary, *options], cwd=home, env=env, stdin=sp.DEVNULL,
                      capture_output=True, timeout=timeout)

    listing = run('--list', '--format', 'terse')
    names = listing.stdout.decode().splitlines()
    require(listing.returncode == 0 and names and len(names) == len(set(names))
            and all(name.endswith(': test') for name in names), 'invalid test list: ' + key)
    expected = {name[:-6] for name in names}
    check_cases(key, expected)
    # This budget covers the entire binary, not an individual test. The
    # desktop suite renders hundreds of frames on shared, CPU-only runners.
    result = run('--test-threads=2', timeout=600 if key == 'ptsr-desktop' else 120)
    rows = re.findall(r'^test (\S+) \.\.\. (ok|ignored.*|FAILED)$', result.stdout.decode(), re.M)
    bad = [name for name, status in rows if status != 'ok' and (key, name, status) != SKIP]
    require(not bad and result.returncode == 0 and len(rows) == len(names)
            and set(dict(rows)) == expected, f'{key}: exit={result.returncode} unexpected={bad}')
    if key in INTEGRATION:
        record_output(key, result.stdout)
    return dict(rows)


def verify_build_files(target, files, artifacts):
    # Use paths from the Cargo events, not names supplied by a report.
    require(files.keys() == artifacts.keys() and set(INTEGRATION) | {'ptsr'} <= files.keys()
            and len(set(files.values())) == len(files)
            and all(path.is_relative_to(target) and path == path.resolve() and path.is_file()
                    and path.relative_to(target).as_posix() == artifacts[key]['path']
                    and sha(path) == artifacts[key]['sha256'] for key, path in files.items()),
            'Linux build artifacts changed')


def publish_report(root, out, identity, files, raw, report, *, diagnostics_raw):
    # linux.json is the completion marker. Never overwrite a previous run.
    tools = linux_tools(root)
    require(report.get('linux_tools') == tools, 'Linux CI tools changed')
    verify_build_files(out / 'target', files, report['artifacts'])
    binary = files['protected_preview']
    digest = sha(binary)
    diagnostics = files['diagnostics']
    identity['verify_preview_report'](
        root, report, 'linux', digest, diagnostics_sha256=sha(diagnostics),
        diagnostics_path=diagnostics.relative_to(out / 'target').as_posix())
    receipt = identity['preview_receipt'](out, 'linux', binary, digest, raw)
    diagnostic_hash = hashlib.sha256(diagnostics_raw).hexdigest()
    diagnostic = identity['linux_diagnostics_receipt'](
        report, diagnostics_raw, sha(diagnostics), diagnostic_hash)
    payload = json.dumps(report, sort_keys=True, indent=2).encode('utf8')
    entries = [(out / 'protected_preview.log', raw),
               (out / 'linux-preview.sha256', receipt),
               (out / 'diagnostics.log', diagnostics_raw),
               (out / 'linux-diagnostics.sha256', diagnostic),
               (out / 'linux.json', payload)]
    for dest, _ in entries:
        if os.path.lexists(dest):
            raise FileExistsError(dest)

    def verify_snapshot():
        # Integration tests are outside Source0. Recheck both the prepared
        # desktop and the test inputs, including after installing both log/receipt pairs.
        require(linux_tools(root) == tools, 'Linux CI tools changed')
        identity['verify_report_inputs'](root, report)
        verify_build_files(out / 'target', files, report['artifacts'])

    def verify_logs(folder):
        identity['verify_preview_files'](folder, report, 'linux', digest,
                                         hashlib.sha256(raw).hexdigest(),
                                         diagnostics_sha256=sha(diagnostics),
                                         diagnostics_log_sha256=diagnostic_hash)

    with tempfile.TemporaryDirectory(dir=out, prefix='.linux-') as tmp:
        stage = Path(tmp)
        for dest, data in entries:
            temp = stage / dest.name
            if temp.write_bytes(data) != len(data) or temp.read_bytes() != data:
                raise OSError('incomplete Linux report write')
        verify_logs(stage)
        verify_snapshot()
        installed = []

        def install(dest, data):
            temp = stage / dest.name
            original = temp.lstat()
            os.link(temp, dest)
            installed.append((original, dest, data))

        def unchanged(original, dest, data):
            return os.path.samestat(original, dest.lstat()) and dest.read_bytes() == data

        try:
            for dest, data in entries[:-1]:
                install(dest, data)
            verify_logs(out)
            require(all(unchanged(*item) for item in installed)
                    and sha(binary) == digest, 'Linux preview changed before report')
            verify_snapshot()
            if (stage / 'linux.json').read_bytes() != payload:
                raise RuntimeError('Linux report changed in staging')
            install(*entries[-1])
            # The final link can race a change to any of the inputs or outputs.
            # Consumers must still check the resulting set independently.
            verify_snapshot()
            require(all(unchanged(*item) for item in installed), 'Linux evidence changed')
        except BaseException:
            # Only remove our unchanged links. A crash may still leave a
            # partial set; consumers must require the report as well.
            failure = None
            for original, dest, data in reversed(installed):
                try:
                    if unchanged(original, dest, data):
                        dest.unlink()
                except FileNotFoundError:
                    pass
                except OSError as error:
                    failure = error
            if failure:
                raise RuntimeError('incomplete Linux report rollback') from failure
            raise


def check(root, out):
    require(sys.platform == 'linux' and sys.flags.isolated and os.getuid() != 0,
            'use python3 -I as a non-root Linux user')
    require(root not in out.parents and out != root
            and all((root / p).is_file() for p in INTEGRATION_SOURCES),
            'require app integration sources and output outside the checkout')
    require(os.environ.get('CARGO_HOME') and Path(os.environ['CARGO_HOME']).is_absolute(),
            'set an absolute private CARGO_HOME')
    out.mkdir(mode=0o700)
    target = out / 'target'
    env = dict(os.environ, CARGO_TARGET_DIR=str(target), CARGO_NET_OFFLINE='true',
               CARGO_INCREMENTAL='0', CARGO_TERM_COLOR='never')
    for name in ('RUSTC_WRAPPER', 'RUSTC_WORKSPACE_WRAPPER', 'DISPLAY', 'WAYLAND_DISPLAY',
                 'DBUS_SESSION_BUS_ADDRESS', 'SSH_AUTH_SOCK'):
        env.pop(name, None)
    require(Path(__file__).resolve() == root / 'tools/check-linux-ci.py',
            'Linux driver outside the checkout')
    tools = linux_tools(root)
    identity = runpy.run_path(str(root / 'tools/ci-desktop.py'))
    before = identity['source_id'](root)
    sources = input_hashes(root)

    def cargo(label, *args):
        with (out / (label + '.err')).open('xb') as err:
            data = sp.run(['cargo', *args, '--frozen'], cwd=root, env=env, check=True,
                          stdin=sp.DEVNULL, stdout=sp.PIPE, stderr=err, timeout=900).stdout
        (out / (label + '.jsonl')).write_bytes(data)
        return [json.loads(line) for line in data.splitlines()]

    meta, = cargo('metadata', 'metadata', '--format-version', '1', '--no-deps')
    pkgs = {p['id']: p['name'] for p in meta['packages']}
    require(set(pkgs) == set(meta['workspace_members']) and len(set(pkgs.values())) == 7
            and Path(meta['workspace_root']) == root and Path(meta['target_directory']) == target,
            'wrong workspace')
    files = {}
    artifacts = {}
    for label, selection in [('libs', ['--workspace', '--lib']),
                             ('app', APP_TESTS)]:
        events = cargo(label, 'test', *selection, '--no-run', '--message-format=json')
        require(events[-1] == {'reason': 'build-finished', 'success': True}, 'incomplete ' + label)
        for event in events:
            if event['reason'] != 'compiler-artifact' or not event.get('executable'):
                continue
            pkg = pkgs[event['package_id']]
            t = event['target']
            path = Path(event['executable'])
            if label == 'libs':
                key, kind, src = pkg, 'lib', 'src/lib.rs'
            else:
                require(pkg == 'ptsr-app' and 'desktop' in event['features'], 'no desktop app')
                if t['name'] == 'ptsr':
                    key, kind, src = 'ptsr', 'bin', 'src/main.rs'
                else:
                    key = t['name']
                    require(key in INTEGRATION, 'unexpected integration test')
                    kind, src = 'test', f'tests/{key}.rs'
            require(key not in files and t['kind'] == [kind]
                    and Path(t['src_path']) == root / 'crates' / pkg / src
                    and event['profile']['test'] == (kind != 'bin')
                    and path == path.resolve() and path.is_file()
                    and (path == target / 'debug/ptsr' if kind == 'bin'
                         else path.parent == target / 'debug/deps'), 'wrong artifact: ' + key)
            files[key] = path
            artifacts[key] = dict(sha256=sha(path), kind=kind, path=path.relative_to(target).as_posix(),
                                  source=str(Path(t['src_path']).relative_to(root)), features=event['features'])
    check_targets(set(files), set(pkgs.values()))
    require(len(set(files.values())) == len(files), 'aliased artifact')
    verify_inputs(root, sources, files, artifacts)

    outputs = {}

    def record_output(key, raw):
        require(key in INTEGRATION and key not in outputs and raw, 'invalid test output')
        if key == 'protected_preview':
            identity['preview_receipt'](out, 'linux', files[key], artifacts[key]['sha256'], raw)
        else:
            require(sha(files[key]) == artifacts[key]['sha256'], 'diagnostics changed during run')
        outputs[key] = raw

    tests = {k: suite(k, path, out, record_output) for k, path in files.items() if k != 'ptsr'}
    require(outputs.keys() == INTEGRATION.keys(), 'missing integration test output')
    require(tests[SKIP[0]].get(SKIP[1]) == SKIP[2], 'check private clipboard exclusion')
    verify_inputs(root, sources, files, artifacts)
    # The last Cargo command builds ptsr-app and its normal dependencies.
    desktop = identity['desktop'](root, target, events, before, env)
    verify_inputs(root, sources, files, artifacts)
    preview = outputs['protected_preview']
    diagnostic = outputs['diagnostics']
    report = dict(linux_tools=tools, sources=sources, artifacts=artifacts, tests=tests, desktop=desktop,
                  preview_log_sha256=hashlib.sha256(preview).hexdigest(),
                  diagnostics_log_sha256=hashlib.sha256(diagnostic).hexdigest(),
                  native_gui='NOT RUN')
    publish_report(root, out, identity, files, preview, report, diagnostics_raw=diagnostic)
    print('passed', sum(s == 'ok' for rows in tests.values() for s in rows.values()),
          'NOT RUN', SKIP[1])


if __name__ == '__main__':
    destination, = sys.argv[1:]
    check(Path.cwd(), Path(destination).resolve())
