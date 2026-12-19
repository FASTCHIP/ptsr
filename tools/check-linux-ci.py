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


DIAG = 'crates/ptsr-app/tests/diagnostics.rs'
CASES = {
    'diagnostics_idle_policy_is_persisted_and_language_independent',
    'diagnostics_idle_policy_refuses_invalid_duration_privately',
    'diagnostics_missing_directory_is_private',
    'diagnostics_policy_keeps_the_report_limit',
    'diagnostics_separates_protocols_across_restarts',
    'diagnostics_ssh_clipboard_uses_saved_choices_in_both_languages',
}
SKIP = ('ptsr-desktop', 'terminal::mouse::tests::right_click_reads_only_private_native_clipboard',
        'ignored, requires qa/windows-private-mouse-clipboard.py')


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def suite(key, binary, out):
    home = out / key
    home.mkdir(mode=0o700)
    env = dict(PATH='/usr/bin:/bin', HOME=str(home), TMPDIR=str(home), LANG='C.UTF-8')
    for name in ('CONFIG_HOME', 'DATA_HOME', 'CACHE_HOME', 'RUNTIME_DIR'):
        folder = home / name
        folder.mkdir(mode=0o700)
        env['XDG_' + name] = str(folder)

    def run(*options):
        return sp.run([binary, *options], cwd=home, env=env, stdin=sp.DEVNULL,
                      capture_output=True, timeout=120)

    listing = run('--list', '--format', 'terse')
    names = listing.stdout.decode().splitlines()
    require(listing.returncode == 0 and names and len(names) == len(set(names))
            and all(name.endswith(': test') for name in names), 'invalid test list: ' + key)
    expected = {name[:-6] for name in names}
    if key == 'diagnostics':
        require(expected == CASES, 'unexpected Linux diagnostics set')
    result = run('--test-threads=2')
    rows = re.findall(r'^test (\S+) \.\.\. (ok|ignored.*|FAILED)$', result.stdout.decode(), re.M)
    bad = [name for name, status in rows if status != 'ok' and (key, name, status) != SKIP]
    require(not bad and result.returncode == 0 and len(rows) == len(names)
            and set(dict(rows)) == expected, f'{key}: exit={result.returncode} unexpected={bad}')
    return dict(rows)


def check(root, out):
    require(sys.platform == 'linux' and sys.flags.isolated and os.getuid() != 0,
            'use python3 -I as a non-root Linux user')
    require(root not in out.parents and out != root and (root / DIAG).is_file(),
            'require diagnostics.rs and output outside the checkout')
    require(os.environ.get('CARGO_HOME') and Path(os.environ['CARGO_HOME']).is_absolute(),
            'set an absolute private CARGO_HOME')
    out.mkdir(mode=0o700)
    target = out / 'target'
    env = dict(os.environ, CARGO_TARGET_DIR=str(target), CARGO_NET_OFFLINE='true',
               CARGO_INCREMENTAL='0', CARGO_TERM_COLOR='never')
    for name in ('RUSTC_WRAPPER', 'RUSTC_WORKSPACE_WRAPPER', 'DISPLAY', 'WAYLAND_DISPLAY',
                 'DBUS_SESSION_BUS_ADDRESS', 'SSH_AUTH_SOCK'):
        env.pop(name, None)
    identity = runpy.run_path(str(Path(__file__).with_name('ci-desktop.py')))
    before = identity['source_id'](root)
    sources = {p: sha(root / p) for p in ('Cargo.lock', 'PREVIEW_BUILD', DIAG)}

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
                             ('app', ['-p', 'ptsr-app', '--test', 'diagnostics'])]:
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
                    require(t['name'] == 'diagnostics', 'unexpected integration test')
                    key, kind, src = 'diagnostics', 'test', 'tests/diagnostics.rs'
            require(key not in files and t['kind'] == [kind]
                    and Path(t['src_path']) == root / 'crates' / pkg / src
                    and event['profile']['test'] == (kind != 'bin')
                    and path == path.resolve() and path.is_file()
                    and (path == target / 'debug/ptsr' if kind == 'bin'
                         else path.parent == target / 'debug/deps'), 'wrong artifact: ' + key)
            files[key] = path
            artifacts[key] = dict(sha256=sha(path), kind=kind, path=str(path.relative_to(target)),
                                  source=str(Path(t['src_path']).relative_to(root)), features=event['features'])
    require(set(files) == set(pkgs.values()) | {'diagnostics', 'ptsr'}
            and len(set(files.values())) == len(files), 'missing or aliased artifact')
    tests = {k: suite(k, path, out) for k, path in files.items() if k != 'ptsr'}
    require(tests[SKIP[0]].get(SKIP[1]) == SKIP[2], 'check private clipboard exclusion')
    require(all(sha(root / p) == h for p, h in sources.items())
            and all(sha(path) == artifacts[k]['sha256'] for k, path in files.items()), 'inputs changed')
    # The last Cargo command builds ptsr-app and its normal dependencies.
    desktop = identity['desktop'](root, target, events, before, env)
    report = dict(sources=sources, artifacts=artifacts, tests=tests, desktop=desktop,
                  native_gui='NOT RUN')
    with (out / 'linux.json').open('x', encoding='utf8') as f:
        json.dump(report, f, sort_keys=True, indent=2)
    print('passed', sum(s == 'ok' for rows in tests.values() for s in rows.values()),
          'NOT RUN', SKIP[1])


if __name__ == '__main__':
    destination, = sys.argv[1:]
    check(Path.cwd(), Path(destination).resolve())
