"""Verify a local PTSR Windows preview ZIP and replay GUI acceptance from its extracted EXE.
Supports preview-r4 (default) and preview-r5; r5 adds the appearance and interactive SSH suites.
One foreground test at a time; helpers, certificates and accounts belong only to the loopback fixtures.
A manifest-only pass never produces a release approval. Does not publish or overwrite any release.
"""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path, PurePosixPath
import re
import subprocess as sp
import sys
import tempfile
import zipfile

HERE = Path(__file__).resolve().parent
SHA = re.compile(r'[a-f0-9]{64}')
REVISION = re.compile(r'(?:preview-r[1-9][0-9]*|desktop-preview[.][1-9][0-9]*(?:-dev)?)')
BACKSLASH = chr(92)

def check(value, error):
    if not value:
        raise ValueError(error)

def sha(file):
    with file.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()

def module(name, file):
    spec = importlib.util.spec_from_file_location(name, HERE/file)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod

def revision_number(revision):
    check(isinstance(revision, str) and REVISION.fullmatch(revision), 'expected revision must look like preview-rN')
    return 5 if revision.startswith('desktop-preview.') else int(revision.removeprefix('preview-r'))

def font_expectation():
    # Canonical Cantarell record and notice bytes from the audited asset the packager embeds.
    files = {}
    record = module('ptsr_release_verify', 'package-windows-preview.py').bundled_font_notices(files)
    return record, files

def verify_index(idx, revision, font=None):
    check(idx.get('revision') == revision, 'archive revision differs from the expected revision')
    version = idx.get('version')
    check(isinstance(version, str) and version.isascii() and version.isprintable()
          and version and ' ' not in version, 'invalid product version')
    check(idx.get('build_label') == f"PTSR {version} ({revision})", 'build label disagrees with release revision')
    fonts = idx.get('embedded_fonts')
    if fonts is None:
        check(revision_number(revision) < 5, 'missing embedded Cantarell notice')
        return
    check(isinstance(fonts, list) and len(fonts) == 1 and isinstance(font, dict), 'unexpected embedded font list')
    check(fonts[0] == font, 'embedded Cantarell record differs from the audited OFL asset')
    check(font.get('license') == 'OFL-1.1', 'embedded font is not declared OFL-1.1')

def verify_font_bytes(manifest, files, read, notice):
    for name, data in sorted(files.items()):
        check(manifest.get(name) == hashlib.sha256(data).hexdigest(), 'Cantarell notice missing from manifest')
        check(read(name) == data, 'Cantarell OFL notice differs from the audited asset')
    body = read(notice)
    check(b'SIL Open Font License' in body and b'SIL OPEN FONT LICENSE' in body and b'Version 1.1' in body,
          'not the real OFL 1.1 Cantarell text')

def verify_packages(packages, manifest):
    invalid = 'invalid dependency index'
    missing = 'missing dependency notice'
    check(isinstance(packages, list) and packages, invalid)
    seen = set()
    for package in packages:
        check(isinstance(package, dict), invalid)
        key = (package.get('name'), package.get('version'))
        checksum = package.get('cargo_checksum')
        check(all(isinstance(part, str) and part for part in key) and key not in seen and
              isinstance(checksum, str) and SHA.fullmatch(checksum), invalid)
        seen.add(key)
        notices = package.get('notices')
        check(isinstance(notices, list) and notices, missing)
        for notice in notices:
            check(isinstance(notice, dict), missing)
            path = notice.get('file')
            check(isinstance(path, str) and path.startswith('notices/') and path in manifest and
                  manifest[path] == notice.get('sha256'), missing)

def verify_zip(archive, wanted_zip, wanted_exe, dest, expected_revision='preview-r4'):
    revision_number(expected_revision)
    check(SHA.fullmatch(wanted_zip) and SHA.fullmatch(wanted_exe), 'two exact lowercase SHA-256 values required')
    check(sha(archive) == wanted_zip, 'ZIP hash mismatch')
    with zipfile.ZipFile(archive) as z:
        names = z.namelist()
        check(1 <= len(names) <= 8192 and len({n.casefold() for n in names}) == len(names), 'unexpected ZIP layout')
        for info in z.infolist():
            n = info.filename
            check(not n.startswith('/') and BACKSLASH not in n and ':' not in n and
                  all(s and s not in ('.','..') and not s.endswith(('.',' ')) for s in n.split('/')) and
                  not info.is_dir() and info.file_size < 128*1024*1024, 'invalid ZIP member')
        check(sum(i.file_size for i in z.infolist()) < 512*1024*1024, 'archive too large')
        check(z.testzip() is None, 'ZIP CRC mismatch')
        check({'PTSR.exe','README-ru.md','LICENSE-PTSR.txt','NOTICE-INDEX.json','FILES.sha256'} <= set(names),
              'unexpected release contents')
        manifest = {}
        for line in z.read('FILES.sha256').decode('utf-8').splitlines():
            digest, n = line.split('  ', 1)
            check(SHA.fullmatch(digest) and n not in manifest, 'malformed manifest')
            manifest[n] = digest
        check(set(manifest) == set(names)-{'FILES.sha256'}, 'manifest coverage mismatch')
        check(manifest.get('PTSR.exe') == wanted_exe and [n for n in names if n.lower().endswith(('.exe','.dll','.pdb'))] == ['PTSR.exe'], 'unexpected or extra program')
        check(set(names) - {n for n in names if n.startswith('notices/')} ==
              {'PTSR.exe','README-ru.md','LICENSE-PTSR.txt','NOTICE-INDEX.json','FILES.sha256'}, 'unexpected release contents')
        # Validate the entire input before creating any output. Stream the hashes
        # so the archive's uncompressed contents need not all fit in memory.
        for name, digest in manifest.items():
            hasher = hashlib.sha256()
            with z.open(name) as member:
                while chunk := member.read(256 * 1024):
                    hasher.update(chunk)
            check(hasher.hexdigest() == digest, 'member hash mismatch: '+name)
        idx = json.loads(z.read('NOTICE-INDEX.json'))
        check(isinstance(idx, dict), 'invalid notice index')
        font, files = font_expectation() if 'embedded_fonts' in idx else (None, {})
        verify_index(idx, expected_revision, font)
        if files:
            verify_font_bytes(manifest, files, z.read, font['notice'])
        packages = idx.get('packages')
        verify_packages(packages, manifest)
        pack = module('ptsr_release_verify', 'package-windows-preview.py')
        if expected_revision.startswith('desktop-preview.'):
            pack.check_preview_guide(z.read('README-ru.md'), idx['build_label'])
        check(pack.import_table(z.read('PTSR.exe')) == idx.get('pe_imported_dlls'), 'PE import list changed')
        for name in names:
            data = z.read(name)
            if name in manifest:
                check(hashlib.sha256(data).hexdigest() == manifest[name], 'member hash mismatch: '+name)
            where = dest.joinpath(*PurePosixPath(name).parts)
            where.parent.mkdir(exist_ok=True, parents=True)
            with where.open('xb') as f:
                f.write(data)
    check(sha(dest/'PTSR.exe') == wanted_exe, 'extracted program identity mismatch')
    return {'revision':expected_revision, 'version':idx['build_label'], 'archive_sha256':wanted_zip, 'exe_sha256':wanted_exe,
            'members':len(names), 'manifest_verified_files':len(manifest), 'dependency_components':len(packages)}

def true_flags(flags, suite):
    check(isinstance(flags, dict) and flags, suite+' evidence returned no named gates')
    check(all(isinstance(k, str) and k and v is True for k, v in flags.items()), suite+' evidence is not a dict of true flags')
    return flags

def check_appearance(path, exe, exe_hash, evidence):
    check(callable(evidence), 'packager lacks appearance_evidence')
    flags = true_flags(evidence(path, exe_hash), 'appearance')
    report = json.loads(path.read_text('utf-8'))
    check(report.get('status') == 'passed' and report.get('exe_sha256') == exe_hash, 'appearance report belongs to another executable')
    images = report.get('running_images')
    check(isinstance(images, list) and len(images) == 2, 'appearance did not record both owned windows')
    expected = os.path.normcase(str(exe.resolve()))
    for image in images:
        check(isinstance(image, dict) and type(image.get('pid')) is int and image['pid'] > 0, 'invalid appearance process')
        check(image.get('sha256') == exe_hash, 'appearance window ran a different EXE')
        shown = Path(str(image.get('image')))
        check(shown.is_absolute() and shown.name.casefold() == 'ptsr.exe', 'appearance recorded an unexpected image path')
        check('target' not in {part.casefold() for part in shown.parts}, 'appearance recorded the build tree, not the extracted EXE')
        check(os.path.normcase(str(shown.resolve())) == expected, 'appearance window did not run from the extracted EXE')
    return flags

def check_interactive(path, exe_hash, evidence):
    check(callable(evidence), 'packager lacks interactive_evidence')
    flags = true_flags(evidence(path, exe_hash), 'interactive')
    report = json.loads(path.read_text('utf-8'))
    check(report.get('status') == 'passed' and report.get('exe_sha256') == exe_hash, 'interactive report belongs to another executable')
    checks = report.get('checks')
    check(isinstance(checks, dict) and len(checks) >= 6 and
          all(isinstance(v, dict) and isinstance(v.get('wire'), dict) for v in checks.values()), 'interactive scenarios incomplete')
    return flags

def parser():
    p = argparse.ArgumentParser(description=__doc__)
    for a in ('archive','work','evidence'):
        p.add_argument('--'+a, required=True,type=Path)
    for a in ('expected-exe-sha256','expected-zip-sha256'):
        p.add_argument('--'+a, required=True)
    p.add_argument('--expected-revision',default='preview-r4')
    for a in ('seed','rdp-seed','interactive-seed','node','sdk','runtime','gcc','ssh2'):
        p.add_argument('--'+a,type=Path)
    p.add_argument('--manifest-only',action='store_true')
    return p

def prepare(p, a):
    number = revision_number(a.expected_revision)
    a.archive = a.archive.resolve(strict=True)
    a.work = a.work.resolve(); a.work.mkdir(parents=True,exist_ok=True)
    if not a.manifest_only:
        for key in ['seed','rdp_seed','node','sdk','runtime','gcc'] + (['interactive_seed','ssh2'] if number >= 5 else []):
            path=getattr(a,key)
            if path is None:p.error('missing --'+key.replace('_','-'))
            setattr(a,key,path.resolve(strict=True))
    return number

def suites(a, exe, number):
    cases = [('rdp','windows-rdp-window.py',['--exe',exe,'--seed',a.rdp_seed,'--sdk',a.sdk,'--runtime',a.runtime,'--gcc',a.gcc]),
             ('main','windows-desktop-smoke.py',['--exe',exe,'--seed',a.seed,'--node',a.node]),
             ('term','windows-terminal-workspace.py',['--exe',exe,'--capture']),
             ('ssh','windows-ssh-pane-layout.py',['--exe',exe,'--seed',a.seed,'--node',a.node]),
             ('telnet','windows-telnet-pane-replies.py',['--exe',exe]),
             ('formats','windows-interchange-formats.py',['--archive',a.archive,'--archive-sha256',a.expected_zip_sha256,'--exe-sha256',a.expected_exe_sha256,'--seed',a.seed,'--node',a.node])]
    if number >= 5:
        cases += [('appearance','windows-appearance.py',['--exe',exe,'--seed',a.seed,'--node',a.node]),
                  ('interactive','windows-ssh-interactive-window.py',['--exe',exe,'--seed',a.interactive_seed,'--node',a.node,'--ssh2',a.ssh2])]
    return cases

TELNET_CHECKS = {
    'manual_telnet_cancel_and_prompt_send_no_login',
    'second_plaintext_connection_needs_its_own_confirmation',
    'vt_cursor_and_status_replies_only_on_requesting_socket_with_macro_form_open',
    'replay_contains_only_explicit_step_no_manual_input_prompt_or_vt_reply',
    'removed_telnet_closes_live_neighbour_still_answers_once',
}
FORMAT_GATES = {
    'cancel_selected_moba_preview_preserves_database',
    'cp1251_moba_selected_row_and_folder_only',
    'utf16le_putty_ssh_only_literal_username',
    'native_export_six_metadata_fields_only',
    'reimport_native_export_adds_no_rows',
    'restored_profile_after_process_restart',
}
MAIN_FLAGS = {
    'fresh_store', 'theme_saved', 'language_saved', 'named_book_visible',
    'account_edited_from_window', 'frozen_selected_import_no_secrets_or_trust',
    'metadata_export_existing_file_preserved', 'repeat_import_no_duplicates_no_connections',
    'visible_pin_before_login', 'sftp_listing_seen', 'window_download_no_overwrite',
    'theme_on_live_session_did_not_reconnect', 'settings_after_process_restart',
    'edited_account_and_import_after_process_restart',
}
MAIN_CAPTURES = {'light_capture': '01-light-ru.png', 'dark_capture': '02-dark-en.png',
                 'sftp_capture': '03-live-ssh-sftp.png'}


def unique_fields(pairs):
    obj = dict(pairs)
    check(len(obj) == len(pairs), 'duplicate evidence key')
    return obj


def check_capture(directory, record, filename):
    # Pillow is only required by the full window run, never manifest-only.
    from PIL import Image
    import io
    path = directory / filename
    check(record['file'] == filename and path.resolve() == path and path.is_file(),
          'wrong capture file: ' + filename)
    raw = path.read_bytes()
    check(hashlib.sha256(raw).hexdigest() == record['sha256'], 'capture hash: ' + filename)
    size = record['size_px']
    check(isinstance(size, list) and len(size) == 2 and all(type(n) is int and n > 0 for n in size)
          and max(size) >= 650, 'invalid capture dimensions')
    with Image.open(io.BytesIO(raw)) as image:
        check(image.format == 'PNG' and image.mode == 'RGB' and list(image.size) == size,
              'unexpected capture format or size')
        samples = len(image.resize((240, 160)).getcolors(38400) or [])
        check(type(record['palette_samples']) is int and record['palette_samples'] == samples > 8,
              'invalid capture palette')
        if filename == '02-history.png':
            # The producer counts only pane 1. Whole-image counts are upper bounds.
            colors = {color: n for n, color in image.getcolors(image.width * image.height)}
            for key, rgb in [('active_highlight_pixels', (255, 170, 60)),
                             ('other_highlight_pixels', (150, 205, 255))]:
                n = record[key]
                check(type(n) is int and 40 < n <= colors.get(rgb, 0), 'invalid ' + key)


def check_main(directory, checks):
    check(all(checks.get(name) is True for name in MAIN_FLAGS), 'missing main window check')
    window = checks['native_hwnd']
    check(window['owned'] is True and type(window['pid']) is int and window['pid'] > 0,
          'invalid main window owner')
    selection = checks['single_click_select_only']
    check(selection['role'] == 'ControlType.Button' and selection['action'] == {'toggled': True}
          and selection['action']['toggled'] is True and type(selection['server_connections']) is int
          and selection['server_connections'] == 0, 'invalid profile selection')
    session = checks['ssh_and_sftp_same_session']
    check(type(session['auth_count']) is int and session['auth_count'] == 1
          and session['all_one_connection'] is True, 'invalid shared SSH session')
    transfer = checks['sftp_file_dialog_roundtrip']
    check(type(transfer['bytes']) is int and transfer['bytes'] == 100003
          and transfer['sha256'] == '2fadcdab7cb8a92fcb79bddb9a3052cd3188d12155478cc2132aa9f0ec3f6bfc'
          and transfer['selection'] == 'explicit manual path field in PTSR transfer dialog',
          'wrong SFTP round trip')
    for key, filename in MAIN_CAPTURES.items():
        check_capture(directory, checks[key], filename)
    check(len({checks[key]['sha256'] for key in MAIN_CAPTURES}) == len(MAIN_CAPTURES),
          'main capture reused')


def check_window_report(name, path, data, archive_hash):
    if name == 'telnet':
        check(true_flags(data['checks'], name).keys() == TELNET_CHECKS, 'unexpected Telnet checks')
    elif name == 'formats':
        gates = data['gates']
        check(isinstance(gates, list) and len(gates) == len(FORMAT_GATES)
              and all(isinstance(k, str) for k in gates) and set(gates) == FORMAT_GATES,
              'unexpected import gates')
        check(data['archive_sha256'] == archive_hash and data['input_files_unchanged'] is True
              and type(data['server_connections']) is int and data['server_connections'] == 0,
              'formats suite did not test this ZIP offline')
    elif name == 'main':
        check_main(path.parent, data['checks'])
    elif name == 'term':
        check_capture(path.parent, data['checks']['grid_capture'], '01-grid.png')
        check_capture(path.parent, data['checks']['history_capture'], '02-history.png')
    elif name == 'ssh':
        true_flags(data['checks'], name)  # terminal_evidence also requires all eight names.


def save(path, value):
    tmp = path.with_suffix('.partial')
    tmp.write_text(json.dumps(value, ensure_ascii=False, indent=2)+'\n', encoding='utf-8')
    tmp.replace(path)

def main():
    if not __debug__ or sys.platform != 'win32':
        raise SystemExit('Windows without Python optimisation is required')
    p = parser(); a = p.parse_args()
    number = prepare(p, a)
    a.evidence = a.evidence.resolve(); a.evidence.mkdir(parents=True,exist_ok=False)
    result={'status':'running', 'suites':{}, 'window_gates':{}}
    out=a.evidence/'acceptance.json'
    try:
        with tempfile.TemporaryDirectory(prefix='ptsr-unpacked-verified-',dir=a.work) as td:
            home=Path(td); result['package']=verify_zip(a.archive,a.expected_zip_sha256,a.expected_exe_sha256,home,a.expected_revision)
            exe=home/'PTSR.exe'
            qa=module('ptsr_isolated_qa','windows-desktop-smoke.py')
            env=qa.child_env(home/'verify-cli')
            v=sp.run([exe,'--version'],cwd=home,env=env,stdout=sp.PIPE,stderr=sp.DEVNULL,timeout=10,
                     encoding='utf-8',check=True,creationflags=sp.CREATE_NO_WINDOW).stdout.strip()
            check(v==result['package']['version'], 'unpacked CLI version differs from index')
            if a.manifest_only:
                result['status']='manifest-only-passed'; save(out,result);print(json.dumps(result['package']));return
            # The RDP suite opens the first window. Check SSH prerequisites first.
            peer_env = qa.checked_peer_env(a.node, env, home)
            if number >= 5:
                check(a.ssh2 == Path(peer_env['PTSR_QA_SSH2']),
                      '--ssh2 must select the checked qa/fixture/node_modules/ssh2')
            release=module('ptsr_final_gates','package-windows-preview.py')
            for name,script,flags in suites(a,exe,number):
                suite = a.evidence/name
                child=sp.run([sys.executable,'-B',HERE/script,*flags,'--work',a.work,'--evidence',suite],
                             cwd=HERE.parent,stdout=sp.DEVNULL,stderr=sp.PIPE,timeout=240,creationflags=sp.CREATE_NO_WINDOW)
                check(child.returncode==0, f'{name} failed: see {suite}/results.json; exit {child.returncode}')
                file = suite / 'results.json'
                raw = file.read_bytes()
                data = json.loads(raw.decode('utf-8'), object_pairs_hook=unique_fields)
                check(data['status']=='passed' and data['exe_sha256']==a.expected_exe_sha256, name+' evidence has wrong exe hash or status')
                check_window_report(name, file, data, a.expected_zip_sha256)
                named=None
                if name=='appearance':
                    named=check_appearance(file,exe,a.expected_exe_sha256,getattr(release,'appearance_evidence',None))
                elif name=='interactive':
                    named=check_interactive(file,a.expected_exe_sha256,getattr(release,'interactive_evidence',None))
                count=len(named) if named is not None else len(data['verified_gates'] if name=='rdp' else data['gates'] if name=='formats' else data['checks'])
                check(count>0, name+' empty report');result['window_gates'][name]=count
                if named is not None: result.setdefault('gate_names',{})[name]=sorted(named)
                result['suites'][name]={'report':name+'/results.json','sha256':hashlib.sha256(raw).hexdigest()};save(out,result)
            release.rdp_evidence(a.evidence/'rdp/results.json',a.expected_exe_sha256)
            release.terminal_evidence(a.evidence/'term/results.json',a.evidence/'ssh/results.json',a.expected_exe_sha256)
            main_report=json.loads((a.evidence/'main/results.json').read_text('utf-8'))
            about=main_report['checks']['package_version_matches_native_about']
            check(about['label']==v and about['revision']==a.expected_revision,'About disagrees with ZIP')
            for report in result['suites'].values():
                check(sha(a.evidence / report['report']) == report['sha256'], 'window report changed')
            if number>=5:
                check(set(result['window_gates'])=={'rdp','main','term','ssh','telnet','formats','appearance','interactive'},'r5 requires all eight window suites')
            result['window_gates_total']=sum(result['window_gates'].values());result['status']='passed';save(out,result)
    except Exception as e:
        result.update(status='failed',reason=str(e));save(out,result);raise
    print(json.dumps({'status':'passed','revision':a.expected_revision,'archive_sha256':a.expected_zip_sha256,'exe_sha256':a.expected_exe_sha256,'gates':result['window_gates']},ensure_ascii=False))

if __name__=='__main__':main()