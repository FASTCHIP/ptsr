"""Bind Cargo test events, libtest output, and a reviewed suite. Windows x64 only."""
import hashlib
import json
from pathlib import Path
import re
import tomllib


def require(ok, message):
    if not ok:
        raise ValueError(message)


def digest(path):
    require(path.is_file() and path.resolve() == path and path.stat().st_nlink == 1,
            'expected an independent file')
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def unique(items):
    result = dict(items)
    require(len(items) == len(result), 'duplicate JSON key')
    return result


def decode(raw):
    return json.loads(raw, object_pairs_hook=unique)


def strict_lines(raw):
    require(raw.endswith(b'\n'), 'truncated log')
    text = raw.decode('utf8').replace('\r\n', '\n')
    require('\r' not in text, 'invalid CR')
    return text.split('\n')[:-1]


def qualify(root, rules):
    """Version-neutral test names, qualified by the selected export, not by build output."""
    def manifest(path):
        return tomllib.loads(path.read_text('utf8'))

    require(set(rules) == {'workspace', 'core'}, 'invalid test contract')
    workspace = manifest(root / 'Cargo.toml')['workspace']
    product = workspace['package']['version']
    require(isinstance(product, str) and product, 'missing product version')
    result = {}
    for key, spec in rules.items():
        standalone = key == 'core'
        base = root / 'crates/ptsr-desktop/qa/offline-core' if standalone else root
        members = {base / 'Cargo.toml'} if standalone else {
            root / member / 'Cargo.toml' for member in workspace['members']}
        require({root / row['manifest'] for row in spec['targets'].values()} == members,
                'unapproved workspace members')
        packages = {}
        for path in members:
            package = manifest(path)['package']
            version = package['version']
            require(version == '0.0.0' if standalone else
                    isinstance(version, dict) and set(version) == {'workspace'} and
                    version['workspace'] is True, 'unexpected version declaration')
            packages[path] = (package['name'], version if standalone else product)
        locked = [(p['name'], p['version']) for p in manifest(base / 'Cargo.lock')['package']
                  if p['name'].startswith('ptsr-') and 'source' not in p]
        expected = list(packages.values())
        if standalone:
            expected.append(('ptsr-model', product))
        require(sorted(locked) == sorted(expected), 'wrong local lock versions: ' + key)
        targets = {}
        for name, row in spec['targets'].items():
            package, version = packages[root / row['manifest']]
            require('version' not in row and row['package'] == package, 'invalid target policy')
            targets[name] = dict(row, version=version)
        result[key] = dict(spec, targets=targets)
    return result


def targets(root, folder, meta, build, expected):
    records = [decode(line) for line in strict_lines(build)]
    require(records and records[-1].keys() == {'reason', 'success'} and
            records[-1]['reason'] == 'build-finished' and records[-1]['success'] is True,
            'no build completion')
    packages = unique([(p['id'], p) for p in meta['packages']])
    manifests = {root / t['manifest'] for t in expected.values()}
    base = root if len(manifests) > 1 else next(iter(manifests)).parent
    require(Path(meta['workspace_root']) == base and len(packages) == len(manifests) and
            {Path(p['manifest_path']) for p in packages.values()} == manifests and
            all(p['source'] is None for p in packages.values()) and
            len(meta['workspace_members']) == len(packages) and
            Path(meta['target_directory']) == folder and
            set(meta['workspace_members']) == packages.keys(), 'wrong workspace metadata')
    binaries = {}
    for event in records[:-1]:
        require(event['reason'] in ('compiler-artifact', 'compiler-message', 'build-script-executed'),
                'unexpected Cargo event')
        if event['reason'] != 'compiler-artifact':
            continue
        test = event['profile']['test']
        require(type(test) is bool, 'invalid profile')
        if not test:
            continue
        pkg = packages[event['package_id']]
        target = event['target']
        manifest = Path(event['manifest_path'])
        source = Path(target['src_path'])
        name = target['name'].replace('-', '_')
        key = source.relative_to(manifest.parent).as_posix() + ':' + name
        require(key in expected and key not in binaries, 'unexpected or repeated target')
        require(manifest == Path(pkg['manifest_path']) and
                sum(all(t[k] == target[k] for k in ('name', 'kind', 'src_path', 'crate_types'))
                    for t in pkg['targets']) == 1, 'metadata mismatch: ' + key)
        actual = dict(package=pkg['name'], version=pkg['version'], name=target['name'],
                      kind=target['kind'], features=event['features'],
                      manifest=manifest.relative_to(root).as_posix(), src=source.relative_to(root).as_posix())
        require(actual == expected[key], 'target contract mismatch: ' + key)
        path = Path(event['executable'])
        require(path.parent == folder / 'debug/deps' and str(path) in event['filenames'] and
                re.fullmatch(re.escape(name) + r'-[0-9a-f]+\.exe', path.name) and
                not any(path == info[0] for info in binaries.values()), 'artifact path: ' + key)
        binaries[key] = (path, dict(exe=path.name, sha256=digest(path), source=digest(source),
                                    manifest=digest(manifest)))
    require(binaries.keys() == expected.keys(), 'missing Cargo target')
    return binaries


def results(raw, binaries, spec):
    """Allow ordering differences only within and between complete suites."""
    by_exe = {str(path): key for key, (path, _) in binaries.items()}
    expected = spec['cases']
    seen = {}
    slow = set()
    active = count = None
    for row in strict_lines(raw):
        text = row.strip()
        if not text:
            continue
        if text.startswith(('Running ', 'Doc-tests ')):
            require(active is None, 'incomplete target')
            if text.startswith('Running '):
                m = re.fullmatch(r'Running (unittests )?(\S+) \((.+\.exe)\)', text)
                require(m and m[3] in by_exe, 'unrecognized test executable')
                key = by_exe[m[3]]
                require(key.split(':')[0] == m[2].replace('\\', '/') and
                        bool(m[1]) == (spec['targets'][key]['kind'] != ['test']), 'wrong source: ' + key)
            else:
                key = 'doc:' + text.removeprefix('Doc-tests ')
            require(key in expected and key not in seen, 'unknown or repeated test group')
            active = key
            seen[key] = {}
        elif text.startswith('running '):
            m = re.fullmatch(r'running (\d+) tests?', text)
            require(active and count is None and m, 'bad suite header')
            count = int(m[1])
        elif text.startswith('test result:'):
            m = re.fullmatch(r'test result: ok\. (\d+) passed; 0 failed; (\d+) ignored; '
                             r'0 measured; 0 filtered out; finished in \d+(?:\.\d+)?s', text)
            require(active and m and count == len(seen[active]) == int(m[1]) + int(m[2]) and
                    int(m[1]) == list(seen[active].values()).count('ok'), 'invalid summary')
            require(seen[active] == expected[active], 'unexpected test set: ' + active)
            active = count = None
        elif notice := re.fullmatch(r'test (\S+) has been running for over 60 seconds', row):
            # libtest reports progress before a slow case finishes. This is not
            # a result: the named test must still complete and match its status.
            name = notice[1]
            require(count is not None and expected[active].get(name) == 'ok'
                    and name not in seen[active] and (active, name) not in slow,
                    'unexpected slow-test notice')
            slow.add((active, name))
        elif text.startswith('test '):
            m = re.fullmatch(r'test (\S+) \.\.\. (ok|ignored, .+)', row)
            require(m and count is not None, 'invalid case')
            require(m[1] not in seen[active], 'duplicate test: ' + active)
            require(expected[active].get(m[1]) == m[2], 'unexpected test or status: ' + active)
            seen[active][m[1]] = m[2]
        else:
            require(not seen, 'unexpected output after suite start')
    require(active is None and seen.keys() == expected.keys(), 'incomplete test inventory')
    if slow:
        print(f'libtest: verified results after slow-test notices: {len(slow)}')
    return seen


def suite(root, folder, meta, build, spec, execute):
    files = (meta, build)
    hashes = [digest(f) for f in files]
    def collect():
        return targets(root, folder, decode(meta.read_bytes()), build.read_bytes(), spec['targets'])
    before = collect()
    log = execute()
    require(hashes == [digest(f) for f in files] and before == collect(), 'test artifacts changed')
    cases = results(log.read_bytes(), before, spec)
    return dict(cases=cases, targets=spec['targets'], artifacts={k: v for k, (_, v) in before.items()},
                logs=hashes + [digest(log)])
