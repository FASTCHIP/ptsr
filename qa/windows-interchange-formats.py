"""Exercise the format selector in the exact Windows release executable from a verified ZIP.
Uses synthetic files, an isolated profile, the shared PID/HWND-targeted UI driver and one loopback peer.
This does not enumerate PuTTY's live registry or drive Explorer. Run with --help for required inputs.
"""
import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import zipfile

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location('ptsr_window_qa', HERE / 'windows-desktop-smoke.py')
qa = importlib.util.module_from_spec(spec)
spec.loader.exec_module(qa)


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def choose_format(w, menu, label):
    w.profile_action(menu)
    w.choose(lambda name: name == 'File format')
    options = ('PTSR JSON', 'MobaXterm Bookmarks (.ini)', 'PuTTY (.reg)')
    if menu != 'Import' or label not in options:
        raise ValueError('unexpected QA format')
    def opened():
        rows = w.command('list')
        return all(w._button(rows, option) for option in options)
    w._activate('ComboBox', None, 'invoked')
    qa.until(opened, 8)
    w._activate('Button', label, 'toggled')
    # AccessKit activation is not a pointer click; close the still-open list explicitly.
    if not opened():
        raise RuntimeError('format popup state changed unexpectedly')
    w._activate('ComboBox', None, 'invoked')
    def closed():
        rows = w.command('list')
        return (not any(r['type'] == 'ControlType.Button' and r['name'] in options for r in rows)
                and w._control(rows, 'ComboBox', None))
    qa.until(closed, 8)


def preview(w, fmt, path, title):
    choose_format(w, 'Import', fmt)
    w.set_field('Absolute local path', str(path))
    w.action_button('Preview file')
    return [r['name'] for r in w.preview_rows(title) if r['enabled']]


def apply(w, row, count):
    if row == 'Select all':
        w.action_button(row)
    else:
        w.check_preview(row)
    w.finish_import(count)


def check(args, log, save):
    archive, seed, node = (p.resolve(strict=True) for p in (args.archive, args.seed, args.node))
    assert sys.platform == 'win32' and all(re.fullmatch(r'[0-9a-f]{64}', s) for s in (args.archive_sha256,args.exe_sha256))
    assert digest(archive) == args.archive_sha256
    args.work.mkdir(exist_ok=True, parents=True)
    with tempfile.TemporaryDirectory(dir=args.work, prefix='formats-ptsr-') as name:
        home = Path(name).resolve()
        (home / 'PTSR-QA-OWNED').write_bytes(b'PTSR desktop fixture\n')
        exe = home / 'PTSR.exe'
        with zipfile.ZipFile(archive) as z:
            assert z.namelist().count('PTSR.exe') == 1
            with z.open('PTSR.exe') as i, exe.open('xb') as o:
                shutil.copyfileobj(i,o)
        assert digest(exe) == args.exe_sha256
        env = qa.child_env(home)
        db = home / 'profile' / 'profiles-v1.json'
        pins = db.with_name('ssh-pins-v1.json')
        forbidden = 'discarded-qa-field'
        fields = {'name','folder','protocol','host','port','username'}

        def profiles():
            value=json.loads(db.read_text('utf-8'))
            assert len(value['accounts'])==1 and forbidden not in db.read_text('utf-8')
            result={r['fields']['name']:r for r in value['profiles']}
            assert len(result)==len(value['profiles'])
            return result

        def gate(name):
            assert not pins.exists()
            stats=peer.status()
            assert stats['connections']==0 and not stats['auth']
            log['gates'].append(name)
            save()

        with qa.Peer(node, env, home) as peer:
            subprocess.run([str(seed), str(home), str(peer.port)], cwd=home, env=env,
                           stdin=subprocess.DEVNULL, capture_output=True, timeout=10, check=True)
            assert set(profiles())=={'QA Loopback'} and not pins.exists()
            moba=home/'chosen.ini'
            moba.write_bytes((f'[Passwords]\r\nWrong=#1#0%127.0.0.1%{peer.port}%{forbidden}\r\n'
                              +f'[Bookmarks]\r\nТест Moba=#12#0%127.0.0.1%{peer.port}%local-moba%{forbidden}\r\n'
                              +f'Unselected row=#1#1%127.0.0.1%{peer.port}%manual\r\nSubRep=Импорт\\QA\r\n').encode('cp1251'))
            putty=home/'chosen.reg'
            reg=(r'Windows Registry Editor Version 5.00'+'\r\n\r\n'+
                 r'[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\QA%20PuTTY]'+'\r\n'+
                 '"HostName"="127.0.0.1"\r\n'+f'"PortNumber"=dword:{peer.port:08x}\r\n'+
                 r'"UserName"="QA\\%USERNAME%"'+'\r\n'+'"Protocol"="ssh"\r\n'+f'"PublicKeyFile"="{forbidden}"\r\n'+
                 r'[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\DoNotImport]'+'\r\n'+
                 '"HostName"="127.0.0.1"\r\n"Protocol"="telnet"\r\n'+
                 r'[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\SshHostKeys]'+'\r\n'+f'"ignored"="{forbidden}"\r\n')
            putty.write_bytes(b'\xff\xfe'+reg.encode('utf-16le'))
            input_hashes={p.name:digest(p) for p in (moba,putty)}
            with qa.Window(exe, home, env) as w:
                w.switch_language()
                before=digest(db)
                names=preview(w,'MobaXterm Bookmarks (.ini)',moba,'Тест Moba')
                assert 'Wrong' not in names and 'Unselected row' in names and all(forbidden not in s for s in names)
                w.check_preview('Тест Moba');w.action_button('Cancel');w.ready_main()
                assert digest(db)==before;gate('cancel_selected_moba_preview_preserves_database')
                preview(w,'MobaXterm Bookmarks (.ini)',moba,'Тест Moba');apply(w,'Тест Moba',1)
                rows=profiles();assert set(rows)=={'QA Loopback','Тест Moba'}
                assert rows['Тест Moba']['password'] is None
                assert rows['Тест Moba']['fields']==dict(name='Тест Moba',folder='Импорт/QA',protocol='ssh',host='127.0.0.1',port=peer.port,username='local-moba')
                gate('cp1251_moba_selected_row_and_folder_only')
                names=preview(w,'PuTTY (.reg)',putty,'QA PuTTY');assert 'DoNotImport' not in names and all(forbidden not in s for s in names)
                apply(w,'QA PuTTY',1);rows=profiles();assert set(rows)=={'QA Loopback','Тест Moba','QA PuTTY'}
                assert rows['QA PuTTY']['password'] is None
                assert rows['QA PuTTY']['fields']==dict(name='QA PuTTY',folder='',protocol='ssh',host='127.0.0.1',port=peer.port,username=r'QA\%USERNAME%')
                gate('utf16le_putty_ssh_only_literal_username')
                out=home/'native-export.json';w.profile_action('Export');w.choose(lambda name:name=='PTSR JSON')
                w.set_field('Absolute local path',str(out));w.click('Save new file');w.choose(lambda n:n=='Metadata exported');w.click('Done')
                meta=json.loads(out.read_text('utf-8'));assert set(meta)=={'format','folders','sessions'} and meta['format']=='ptsr-sessions-v1'
                assert sorted(meta['sessions'],key=lambda r:r['name'])==sorted((r['fields'] for r in rows.values()),key=lambda r:r['name'])
                assert all(set(r)==fields for r in meta['sessions']) and forbidden not in out.read_text('utf-8')
                gate('native_export_six_metadata_fields_only')
                unchanged=digest(db);preview(w,'PTSR JSON',out,'Тест Moba');apply(w,'Select all',0)
                assert digest(db)==unchanged;gate('reimport_native_export_adds_no_rows')
            with qa.Window(exe,home,env) as again:
                again.ready_main();again.choose(lambda n:'QA PuTTY' in n)
                assert set(profiles())=={'QA Loopback','Тест Moba','QA PuTTY'}
                gate('restored_profile_after_process_restart')
            assert input_hashes=={p.name:digest(p) for p in (moba,putty)}
            log.update(server_connections=peer.status()['connections'],input_files_unchanged=True)


def main():
    p=argparse.ArgumentParser(description=__doc__)
    for key in ('archive','seed','node','work','evidence'):p.add_argument('--'+key,type=Path,required=True)
    for key in ('archive-sha256','exe-sha256'):p.add_argument('--'+key,required=True)
    a=p.parse_args();a.evidence.mkdir(exist_ok=False,parents=True)
    result={'status':'running','archive_sha256':a.archive_sha256,'exe_sha256':a.exe_sha256,'gates':[]}
    def save():
        (a.evidence/'results.json').write_text(json.dumps(result,indent=2,ensure_ascii=False)+'\n',encoding='utf-8')
    try:check(a,result,save)
    except Exception as e:
        result.update(status='failed',failure=type(e).__name__+': '+str(e));save();raise
    result['status']='passed';save();print(json.dumps(result,ensure_ascii=False))

if __name__=='__main__':main()
