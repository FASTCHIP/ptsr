"""Exercise the RELEASE window via targeted Win32/UIA on a dedicated profile and 127.0.0.1.
No global mouse/keyboard input, OS accounts, shell driving, real profiles or system trust changes.
Usage: python qa/windows-desktop-smoke.py --exe .../PTSR.exe --seed .../seed_workspace.exe --work DIR --evidence NEW_DIR
"""
import argparse,base64,contextlib,ctypes,hashlib,json,os,queue,subprocess,sys,tempfile,threading,time
import math
import runpy
from datetime import datetime,timezone
from pathlib import Path
from ctypes import wintypes
from PIL import ImageGrab

HERE=Path(__file__).resolve().parent

def until(fn,seconds=15):
    start=time.monotonic()
    while True:
        v=fn()
        if v:return v
        if time.monotonic()-start>=seconds:raise TimeoutError('condition not observed: '+getattr(fn,'__name__','check'))
        time.sleep(0.09)

def sha(path):
    with path.open('rb') as f:return hashlib.file_digest(f,'sha256').hexdigest()

_fixture = runpy.run_path(str(HERE / 'fixture/child_env.py'))
child_env = _fixture['child_env']
checked_peer_env = _fixture['checked_peer_env']

class Window:
    def __init__(self,exe,home,env):
        self.env=env;self.p=subprocess.Popen([str(exe),'--profile-dir',str(home/'profile')],env=env,cwd=home,stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,stderr=subprocess.PIPE,creationflags=subprocess.CREATE_NO_WINDOW);self.hw=0
    def discover(self):
        user=ctypes.windll.user32; cbtype=ctypes.WINFUNCTYPE(wintypes.BOOL,wintypes.HWND,wintypes.LPARAM)
        def locate():
            if self.p.poll() is not None:raise RuntimeError('app exited before creating window: '+str(self.p.returncode))
            found=[]
            @cbtype
            def cb(hwnd,_):
                pid=wintypes.DWORD();user.GetWindowThreadProcessId(hwnd,ctypes.byref(pid));
                if pid.value!=self.p.pid or not user.IsWindowVisible(hwnd):return True
                buf=ctypes.create_unicode_buffer(200);user.GetWindowTextW(hwnd,buf,200)
                if buf.value=='PTSR':found.append(hwnd)
                return True
            user.EnumWindows(cb,0);return found[0] if found else 0
        self.hw=until(locate);return self
    def owned(self):
        pid=wintypes.DWORD();ctypes.windll.user32.GetWindowThreadProcessId(wintypes.HWND(self.hw),ctypes.byref(pid));return pid.value==self.p.pid and self.p.poll() is None
    def command(self, action, name=None, target=None):
        if not self.owned():
            raise RuntimeError('refusing stale window handle')
        if getattr(self, '_uia', None) is None:
            helper = HERE / 'desktop-uia.ps1'
            if not helper.is_file():
                raise RuntimeError('missing owned UI helper; operation not sent')
            ps = Path(self.env['SYSTEMROOT']) / 'System32/WindowsPowerShell/v1.0/powershell.exe'
            args = [str(ps), '-NoLogo', '-NoProfile', '-NonInteractive', '-ExecutionPolicy',
                    'Bypass', '-File', str(helper), '-TargetPid', str(self.p.pid),
                    '-HwndValue', str(self.hw), '-Request', 'PTSR_QA_STREAM']
            self._uia = subprocess.Popen(args, env=self.env, cwd=self.env['HOME'],
                                         stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                         stderr=subprocess.DEVNULL, creationflags=subprocess.CREATE_NO_WINDOW)
            self._replies = queue.Queue()

            def read_answers(proc, replies):
                try:
                    with proc.stdout as stream:
                        for line in stream:
                            replies.put(line)
                except OSError:
                    replies.put(OSError)
                finally:
                    replies.put(None)

            self._reader = threading.Thread(target=read_answers, args=(self._uia, self._replies), daemon=True)
            self._reader.start()
        req = {'action': action, 'name': name, 'target': target}
        wire = base64.b64encode(json.dumps(req, ensure_ascii=False).encode())
        try:
            if self._uia.poll() is not None:
                raise RuntimeError('owned UI helper exited; operation not sent')
            if not self.owned():
                raise RuntimeError('lost owned UI target; operation not sent')
            try:
                self._uia.stdin.write(wire + b'\n')
                self._uia.stdin.flush()
                answer = self._replies.get(timeout=12)
            except queue.Empty as exc:
                raise RuntimeError('owned UI helper timeout; outcome unknown, not retried') from exc
            except OSError:
                raise RuntimeError('owned UI helper pipe error; outcome unknown, not retried') from None
            owned = self.owned()
            if answer is None or answer is OSError:
                reason = 'EOF' if answer is None else 'read error'
                if not owned:
                    reason += ' and lost target'
                raise RuntimeError(f'owned UI helper {reason}; outcome unknown, not retried')
            if not owned:
                raise RuntimeError('lost owned UI target after reply; operation not retried')
            if not answer.endswith(b'\n'):
                raise RuntimeError('incomplete owned UI reply; operation not retried')
            try:
                result = json.loads(answer.decode('utf-8-sig'))
            except (ValueError, RecursionError):
                raise RuntimeError('invalid owned UI reply; operation not retried') from None
            if isinstance(result, dict) and 'qa_error' in result:
                raise RuntimeError('owned UI helper reported an error; operation not retried')
            if action == 'list':
                if isinstance(result, list):
                    return result
            elif isinstance(result, dict):
                keys = {'click': ('invoked', 'selected', 'toggled', 'posted'),
                        'set_text': ('edited',), 'focus_owned_window': ('requested',),
                        'focus_masked_field': ('requested',), 'focus_file_editor': ('requested',)}
                if any(result.get(key) is True for key in keys.get(action, ())):
                    return result
            raise RuntimeError('unexpected owned UI reply; operation not retried')
        except BaseException:
            # A late reply cannot be attributed to another request. Retire this
            # stream without repeating a click or including any control values.
            with contextlib.suppress(OSError, subprocess.TimeoutExpired):
                self._stop_uia()
            raise

    def _stop_uia(self):
        proc = getattr(self, '_uia', None)
        if proc is None:
            return
        self._uia = None
        with contextlib.suppress(OSError):
            proc.stdin.close()
        try:
            proc.wait(2)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait(3)
        finally:
            self._reader.join(1)

    @staticmethod
    def _control(rows, role, name):
        matches = [r for r in rows if r['type'] == 'ControlType.' + role
                   and (name is None or r['name'] == name)]
        if any(type(r['enabled']) is not bool for r in matches):
            raise RuntimeError('invalid QA control state')
        hits = [r for r in matches if r['enabled']]
        if not hits:
            return None
        if len(hits) != 1:
            raise RuntimeError('ambiguous enabled QA control')
        row = hits[0]
        if (not all(type(row.get(k)) in (float, int) and math.isfinite(row[k])
                    for k in ('x', 'y', 'w', 'h')) or row['w'] <= 0 or row['h'] <= 0):
            raise RuntimeError('invalid QA control bounds')
        return row

    @classmethod
    def _button(cls, rows, label):
        return cls._control(rows, 'Button', label)

    @classmethod
    def _remote_target(cls, rows, label):
        # Both halves contain ↻ and may contain identical file buttons, including size.
        upload = cls._button(rows, '↑ Upload')
        boundary = cls._control(rows, 'Text', 'Local folder')
        if upload is None or boundary is None:
            return None
        def buttons(text):
            for row in rows:
                if row['type'] == 'ControlType.Button' and row['name'] == text:
                    if cls._button([row], text) is None:
                        raise RuntimeError('inactive SFTP control')
                    yield row
        refresh = sorted(buttons('↻'), key=lambda r: r['y'])
        if len(refresh) < 2:
            return None
        if len(refresh) != 2:
            raise RuntimeError('unexpected SFTP refresh controls')
        remote, local = refresh
        if not (remote['y'] + remote['h'] <= upload['y']
                and upload['y'] + upload['h'] <= boundary['y']
                and boundary['y'] + boundary['h'] <= local['y']):
            raise RuntimeError('overlapping SFTP controls')
        if label == '↻':
            return remote
        candidates = [r for r in buttons(label) if r['y'] < local['y'] + local['h']]
        if any(r['y'] < upload['y'] + upload['h'] or r['y'] + r['h'] > boundary['y']
               for r in candidates):
            raise RuntimeError('ambiguous SFTP file area')
        return cls._button(candidates, label)

    def refresh_remote(self, peer, prior, owner, closed=()):
        def observed():
            events = peer.status()['events']
            def ids(kind):
                return [e['connection'] for e in events if e['kind'] == kind]
            if ids('close') != list(closed):
                raise RuntimeError('unexpected SSH closure')
            return ids('list')
        def before():
            if observed() != prior:
                raise RuntimeError('unexpected SFTP listing before refresh')
        def complete():
            actual = observed()
            if actual == prior:
                return False
            if actual != prior + [owner]:
                raise RuntimeError('wrong SFTP refresh recipient')
            return True
        self._activate('Button', '↻', 'invoked', before, resolve=self._remote_target)
        until(complete, 8)

    def download_dialog(self, dest, *, occupied=False):
        self.action_button('↓ Download')
        def dialog():
            rows = self.command('list')
            return (self._control(rows, 'Text', 'Download file')
                    and self._control(rows, 'Text', 'SFTP: /window-upload.bin'))
        until(dialog, 8)
        self.set_field('Absolute local path', str(dest))
        if not occupied:
            self.action_button('Transfer')
            return
        # An existing destination disables Transfer; it is not an error after a click.
        def refused():
            rows = self.command('list')
            warning = 'That name is already taken. Choose another one: an existing file is never replaced.'
            if not self._control(rows, 'Text', warning):
                return False
            buttons = [r for r in rows if r['type'] == 'ControlType.Button' and r['name'] == 'Transfer']
            if len(buttons) != 1 or buttons[0]['enabled'] is not False:
                raise RuntimeError('expected one disabled transfer action')
            return True
        until(refused, 8)
        self.action_button('Cancel')
        until(lambda: not any(r['name'] == 'Download file' for r in self.command('list')), 8)

    def _activate(self, role, label, pattern, before=None, *, resolve=None):
        # Never retry an action with an uncertain result, even through another pattern.
        hwnd = self.hw
        def locate():
            rows = self.command('list')
            return resolve(rows, label) if resolve else self._control(rows, role, label)
        target = until(locate, 8)
        if self.hw != hwnd or not self.owned():
            raise RuntimeError('stale HWND before QA action')
        if before is not None:
            before()
        if self.hw != hwnd or not self.owned():
            raise RuntimeError('lost HWND before QA action')
        delivered = self.command('click', target['name'], target)
        if (self.hw != hwnd or not self.owned() or delivered != {pattern: True}
                or delivered[pattern] is not True):
            raise RuntimeError('unconfirmed QA control action')
        time.sleep(0.065)
        return delivered

    def action_button(self, label, *, before=None):
        return self._activate('Button', label, 'invoked', before)

    def select_profile(self, title):
        # The egui tree exposes selected state as TogglePattern, not InvokePattern.
        return self._activate('Button', title, 'toggled')

    def preview_rows(self, title):
        def ready():
            rows = self.command('list')
            if self._control(rows, 'Text', 'Import failed'):
                raise RuntimeError('import failed before preview')
            if not self._control(rows, 'CheckBox', title):
                return None
            apply = [r['enabled'] for r in rows if r['type'] == 'ControlType.Button'
                     and r['name'] == 'Import selected']
            if len(apply) != 1 or apply[0] is not False:
                raise RuntimeError('unexpected initial import selection')
            return rows
        return until(ready, 8)

    def check_preview(self, title):
        self.preview_rows(title)
        self._activate('CheckBox', title, 'toggled')
        until(lambda: self._button(self.command('list'), 'Import selected'), 8)

    def finish_import(self, count):
        self.action_button('Import selected')
        def done():
            rows = self.command('list')
            if self._control(rows, 'Text', 'Import failed'):
                raise RuntimeError('import failed after selection')
            return (self._control(rows, 'Text', f'Sessions added: {count}')
                    and self._control(rows, 'Text', 'Folders added: 0')
                    and self._button(rows, 'Done'))
        until(done, 8)
        self.action_button('Done')
        self.ready_main()


    def ready_main(self, language='en'):
        settings = {'en': 'Settings', 'ru': 'Настройки'}[language]
        def ready():
            rows = self.command('list')
            blocked = {'Profiles ⏵', 'Профили ⏵', 'Язык: Русский', 'Language: English',
                       'Import sessions', 'Export sessions', 'Connect without encryption'}
            return (not any(r['name'] in blocked for r in rows)
                    and self._button(rows, 'PTSR  ▾') and self._button(rows, settings))
        return until(ready, 8)

    def open_command_menu(self, language='en'):
        self.ready_main(language)
        self.action_button('PTSR  ▾')

    def switch_language(self, current='ru'):
        self.open_command_menu(current)
        self.action_button({'en': 'Language: English', 'ru': 'Язык: Русский'}[current])
        self.ready_main('en' if current == 'ru' else 'ru')

    def profile_action(self, label):
        if label == 'Accounts':
            self.ready_main()
            self.action_button(label)
            until(lambda: self._control(self.command('list'), 'Text', 'Account book'), 8)
            return
        self.open_command_menu()
        self.action_button('Profiles ⏵')
        self.action_button(label)

    def session_action(self, label, *, language='en', before=None):
        self.ready_main(language)
        rows = self.command('list')
        # A disabled direct action may still be waiting for selection to propagate.
        if not any(r['name'] == label and r['type'] == 'ControlType.Button' for r in rows):
            self.open_command_menu(language)
            self.action_button('Session ⏵' if language == 'en' else 'Сеанс ⏵')
        return self.action_button(label, before=before)

    def select_ssh(self, peer, gate=None):
        def quiet():
            if peer.proc.poll() is not None:
                raise RuntimeError('SSH fixture stopped before Connect')
            count = peer.status()['connections']
            if type(count) is not int or count != 0 or peer.proc.poll() is not None:
                raise RuntimeError('expected an idle SSH fixture before Connect')
            return count
        method = self.select_profile('QA Loopback')
        observed = quiet()
        if gate is not None:
            gate('single_click_select_only', {'action': method, 'role': 'ControlType.Button',
                                              'server_connections': observed})
        self.session_action('▷ Connect', before=quiet)

    def choose(self,test,seconds=10):
        latest=[]
        def search():
            nonlocal latest;latest=self.command('list');return next((r for r in latest if r['enabled'] and test(r['name'])),None)
        try:return until(search,seconds)
        except TimeoutError as e:raise RuntimeError('Expected control not found; test-window names: '+repr([r['name'] for r in latest if r['name']][:70])) from e
    def click(self,name):
        def candidates():
            return [r for r in self.command('list') if r['enabled'] and r['name']==name and r['type'] in ('ControlType.Button','ControlType.ListItem','ControlType.CheckBox','ControlType.MenuItem')]
        try:rows=until(candidates,6)
        except TimeoutError as e:raise RuntimeError('No matching interactive control: '+name) from e
        # Exact PID, name, role and captured bounds are verified again in the helper. Give
        # this delivered UIA action one render before a caller selects the next field.
        target=min(rows,key=lambda r:(r['y'],r['x']));result=self.command('click',name,target);time.sleep(.065);return result
    def set_field(self,label,value):
        # Only nonsecret temporary paths / a synthetic account display name. No password input or focus stealing.
        rows=self.command('list');anchor=next(r for r in rows if r['enabled'] and r['name']==label)
        hits=[r for r in rows if r['enabled'] and r['type']=='ControlType.Edit' and (r['name']==label or (abs((r['y']+r['h']/2)-(anchor['y']+anchor['h']/2))<max(r['h'],anchor['h'])/2 and r['x']>=anchor['x']))]
        if len(hits)!=1:raise RuntimeError('No unambiguous enabled field labelled '+label+': '+str(len(hits)))
        target=dict(hits[0],qa_value=value);return self.command('set_text',target['name'],target)
    def evidence_frame(self, language, anchors=()):
        # Only for the main workspace, never editor or dialog captures.
        settings = {'ru': 'Настройки', 'en': 'Settings'}[language]
        blocked = {'Profiles ⏵', 'Профили ⏵', 'Language: English', 'Язык: Русский',
                   'Reset appearance', 'Сбросить оформление', 'Session theme', 'Тема сессии'}
        popups = {'Layout': {'Single pane', 'Two columns', 'Two rows', 'Grid 2×2'},
                  'Раскладка': {'Одна панель', 'Две колонки', 'Две строки', 'Сетка 2×2'},
                  'More': {'Macros', 'Send line…'}, 'Ещё': {'Макросы', 'Строка…'}}
        hwnd, pid = self.hw, self.p.pid

        def check_owner():
            if (self.hw, self.p.pid) != (hwnd, pid) or not self.owned():
                raise RuntimeError('lost capture target')

        def observe():
            check_owner()
            rows = self.command('list')
            check_owner()
            if blocked.intersection(r['name'] for r in rows):
                return None
            buttons = {r['name'] for r in rows if r['type'] == 'ControlType.Button'}
            if any(trigger in buttons and items & buttons for trigger, items in popups.items()):
                return None
            required = [('Button', 'PTSR  ▾'), ('Button', settings), *anchors]
            # Keep direct Classic commands distinct from Graphite's menu triggers.
            required.extend(('Button', key) for key in popups if key in buttons)
            bounds = {}
            for role, name in required:
                row = self._control(rows, role, name)
                if row is None:
                    return None
                bounds[name] = tuple(row[key] for key in ('x', 'y', 'w', 'h'))
            pt = wintypes.POINT()
            if not ctypes.windll.user32.ClientToScreen(wintypes.HWND(hwnd), ctypes.byref(pt)):
                raise RuntimeError('unknown capture origin')
            check_owner()
            return bounds, (pt.x, pt.y)

        previous = None
        def stable():
            nonlocal previous
            current = observe()
            same = current is not None and current == previous
            previous = current
            return current if same else None

        before = until(stable, 8)
        check_owner()
        image = ImageGrab.grab(window=hwnd).convert('RGB')
        check_owner()
        if observe() != before:
            raise RuntimeError('workspace changed during capture')
        bounds, (left, top) = before
        return image, {name: (x-left, y-top, width, height)
                       for name, (x, y, width, height) in bounds.items()}

    def capture(self, dest, *, language=None, anchors=(), validate=None):
        if language is None:
            # Other suites may intentionally capture a secondary window or a dialog.
            if anchors or validate or not self.owned():
                raise RuntimeError('invalid capture target')
            hwnd, pid = self.hw, self.p.pid
            im = ImageGrab.grab(window=hwnd).convert('RGB')
            if not self.owned() or (self.hw, self.p.pid) != (hwnd, pid):
                raise RuntimeError('lost capture target')
            bounds = {}
        else:
            im, bounds = self.evidence_frame(language, anchors)
        colors = im.resize((240, 160)).getcolors(38400) or []
        if max(im.size) < 650 or len(colors) <= 8:
            raise RuntimeError('no rendered content')
        extra = validate(im, bounds) if validate else {}
        im.save(dest)
        return dict(extra, size_px=im.size, palette_samples=len(colors), file=dest.name, sha256=sha(dest))

    def close(self):
        self._stop_uia()
        if self.p.poll() is None and self.hw and self.owned():ctypes.windll.user32.PostMessageW(wintypes.HWND(self.hw),0x0010,0,0)
        try:self.p.wait(6)
        except subprocess.TimeoutExpired:self.p.kill();self.p.wait(4);raise RuntimeError('Owned application failed graceful shutdown')
        finally:
            if self.p.stdout:self.p.stdout.close()
            if self.p.stderr:self.p.stderr.close()
    def __enter__(self):
        try:return self.discover()
        except BaseException:self.close();raise
    def __exit__(self,*_):self.close()

def account_meta(db):
    return [entry['meta'] for entry in json.loads(db.read_text('utf-8'))['accounts']]


def renamed_account(before):
    entry, = before
    if (entry['name'] != 'QA Book' or entry['username'] != 'synthetic'
            or not isinstance(entry['id'], str) or not entry['id']):
        raise RuntimeError('unexpected disposable account')
    return [dict(entry, name='QA Book Edited')]


def check_book(w, db, expected):
    def seen():
        rows = w.command('list')
        return (w._control(rows, 'Text', 'Account book')
                and w._control(rows, 'Text', expected[0]['name'])
                and w._control(rows, 'Text', expected[0]['username'])
                and account_meta(db) == expected)
    until(seen, 8)
    w.action_button('Cancel')
    until(lambda: not any(row['name'] == 'Account book' for row in w.command('list')), 8)


class Peer:
    def __init__(self,node,env,home,*fixture_args):
        peer_env = checked_peer_env(node, env, home)
        self.proc=subprocess.Popen([str(node),str(HERE.parent/'crates/ptsr-ssh/tests/fixture.cjs'),*fixture_args],env=peer_env,cwd=home,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL)
        self.q = queue.Queue()
        self.read_failed = False

        def lines():
            try:
                with self.proc.stdout as out:
                    for line in out:
                        self.q.put(line)
            except (OSError, ValueError):
                self.read_failed = True
            finally:
                self.q.put(None)

        self.reader = threading.Thread(target=lines, daemon=True)
        self.reader.start()
    def line(self):
        line=self.q.get(timeout=6)
        if not line:raise RuntimeError('QA SSH server exited');
        return line.decode().strip()
    def __enter__(self):
        try:self.port=int(self.line());self.fp=self.line();self.line() # synthetic private key; deliberately discarded and never recorded
        except BaseException:
            self.__exit__(*sys.exc_info())
            raise
        return self
    def query(self, command):
        self.proc.stdin.write(command.encode() + b'\n')
        self.proc.stdin.flush()
        return self.line()
    def mutate(self, command):
        # Complete the stdin mutation before the UI sends the next SFTP request.
        if self.query(command + '\nsync') != 'synced':
            raise RuntimeError('unconfirmed QA fixture change')
    def status(self):
        return json.loads(self.query('status'))
    def __exit__(self, exc_type=None, *_):
        # A failed startup or test remains the primary error. Still reap the
        # fixture and let its reader own stdout until EOF, even on a broken pipe.
        proc = self.proc
        failed = False
        try:
            if proc.poll() is None:
                try:
                    proc.stdin.write(b'quit\n')
                    proc.stdin.flush()
                except OSError:
                    failed = True
            try:
                proc.wait(3)
            except subprocess.TimeoutExpired:
                failed = True
                proc.kill()
                proc.wait(3)
        except (OSError, subprocess.TimeoutExpired):
            failed = True
        finally:
            try:
                proc.stdin.close()
            except OSError:
                failed = True
            self.reader.join(1)
        if exc_type is None and (failed or proc.returncode != 0 or
                                 self.reader.is_alive() or self.read_failed):
            raise RuntimeError(f'QA SSH server did not stop cleanly (exit {proc.returncode})')

def exercise_interchange(win,home,db,peer,gate):
    # Exercise strict rejection separately from a valid, frozen metadata preview.
    src=home/'pick-ptsr.json';out=home/'save-ptsr.json';sentinel='never-copy-fixture-value'
    def source(names, forbidden=False):
        rows = [dict(name=n, folder='Imported QA', protocol='ssh', host='127.0.0.1',
                     port=peer.port, username='synthetic') for n in names]
        if forbidden:
            rows[0]['password'] = sentinel
        src.write_text(json.dumps({'format':'ptsr-sessions-v1','sessions':rows,'folders':['Unselected empty folder']}),encoding='utf-8')
    frozen = db.read_bytes()
    source(['Preview Keep'], forbidden=True)
    win.profile_action('Import')
    win.choose(lambda n: n == 'File format')
    win.set_field('Absolute local path', str(src))
    win.action_button('Preview file')
    win.choose(lambda n: n == 'Import failed')
    assert not any(sentinel in r['name'] or r['name'] == 'Import selected' for r in win.command('list'))
    win.action_button('Cancel')
    win.ready_main()
    assert db.read_bytes() == frozen and peer.status()['connections'] == 0
    source(['Preview Keep','Preview Skip']);win.profile_action('Import');win.choose(lambda n:n=='File format');win.set_field('Absolute local path',str(src));win.action_button('Preview file');win.preview_rows('Preview Keep')
    controls=win.command('list');assert not any(sentinel in r['name'] for r in controls);apply_controls=[r for r in controls if r['name']=='Import selected' and r['type']=='ControlType.Button'];assert apply_controls and all(not r['enabled'] for r in apply_controls);assert peer.status()['connections']==0
    source(['Changed on disk']);win.check_preview('Preview Keep');win.finish_import(1)
    def stored():return json.loads(db.read_text('utf-8'))
    row=next(x for x in stored()['profiles'] if x['fields']['name']=='Preview Keep');assert row['password'] is None and all(x['fields']['name'] not in ('Preview Skip','Changed on disk') for x in stored()['profiles']);assert 'Unselected empty folder' not in stored()['folders'];assert not (db.parent/'ssh-pins-v1.json').exists();gate('frozen_selected_import_no_secrets_or_trust')
    win.profile_action('Export');win.choose(lambda n:n=='File format');win.set_field('Absolute local path',str(out));win.click('Save new file');win.choose(lambda n:n=='Metadata exported');win.click('Done');ex=json.loads(out.read_text('utf-8'));assert ex['format']=='ptsr-sessions-v1';assert sorted(x['name'] for x in ex['sessions'])==['Preview Keep','QA Loopback'];assert all(k not in out.read_text('utf-8') for k in (sentinel,'fixture-only','privateKey','SHA256:'));before=sha(out)
    win.profile_action('Export');win.choose(lambda n:n=='File format');win.set_field('Absolute local path',str(out));win.click('Save new file');win.choose(lambda n:n=='Export failed');win.click('Cancel');assert sha(out)==before;gate('metadata_export_existing_file_preserved')
    saved = db.read_bytes()
    win.profile_action('Import');win.choose(lambda n:n=='File format');win.set_field('Absolute local path',str(out));win.action_button('Preview file');win.preview_rows('Preview Keep');win.action_button('Select all');win.finish_import(0);assert db.read_bytes()==saved and peer.status()['connections']==0;gate('repeat_import_no_duplicates_no_connections')

def verify(args,report):
    args.evidence.mkdir(parents=True,exist_ok=False)
    args.work.mkdir(parents=True,exist_ok=True)
    with tempfile.TemporaryDirectory(dir=args.work,prefix='window-') as name:
        home=Path(name).resolve();env=child_env(home);(home/'PTSR-QA-OWNED').write_bytes(b'PTSR desktop fixture\n');db=home/'profile/profiles-v1.json'
        def settings():return json.loads(db.read_text('utf-8'))['settings']
        def gate(name,details=True):report['checks'][name]=details
        with Peer(args.node.resolve(),env,home) as peer:
            seed=subprocess.run([str(args.seed.resolve()),str(home),str(peer.port)],cwd=home,env=env,capture_output=True,timeout=10);assert seed.returncode==0,'disposable seed failed';gate('fresh_store',len(json.loads(db.read_text('utf-8'))['accounts'])==1)
            with Window(args.exe.resolve(),home,env) as w:
                w.ready_main('ru');gate('native_hwnd',{'pid':w.p.pid,'owned':w.owned()});gate('light_capture',w.capture(args.evidence/'01-light-ru.png', language='ru'))
                w.click('Тема');until(lambda:settings()['theme']=='dark',5);gate('theme_saved');w.switch_language();until(lambda:settings()['language']=='en',5);w.ready_main();gate('language_saved');gate('dark_capture',w.capture(args.evidence/'02-dark-en.png', language='en'))
                import tomllib
                version=tomllib.loads((HERE.parent/'Cargo.toml').read_text('utf-8'))['workspace']['package']['version'];revision=(HERE.parent/'PREVIEW_BUILD').read_text('ascii').strip();label=f'PTSR {version} ({revision})'
                cli=subprocess.run([str(args.exe.resolve()),'--version'],cwd=home,env=env,capture_output=True,timeout=8,check=True).stdout.decode().strip()
                if cli!=label:raise AssertionError(f'CLI build ID {cli!r}, expected {label!r}')
                w.open_command_menu();w.action_button('About');w.choose(lambda n:n==label);w.choose(lambda n:'MIT' in n and 'fastchip' in n);w.click('Close');gate('package_version_matches_native_about',{'label':label,'revision':revision})
                before_book = account_meta(db)
                expected_book = renamed_account(before_book)
                w.profile_action('Accounts');w.choose(lambda n:n=='QA Book');gate('named_book_visible');w.action_button('Edit')
                w.choose(lambda n: n == 'Account display name *')
                w.set_field('Account display name *', 'QA Book Edited')
                w.action_button('Save')
                check_book(w, db, expected_book)
                gate('account_edited_from_window')
                exercise_interchange(w,home,db,peer,gate)
                w.select_ssh(peer, gate)
                w.choose(lambda n:n==peer.fp);s=peer.status();assert not s['auth'],'auth before trust';gate('visible_pin_before_login');w.click('Trust');
                def connected():
                    s=peer.status();return s if len(s['auth'])==1 and {'shell','sftp'}<={v['kind'] for v in s['events']} else None
                independently=until(connected,10);w.choose(lambda n:'nested' in n);gate('ssh_and_sftp_same_session',{'auth_count':len(independently['auth']),'all_one_connection':all(item['connection']==independently['auth'][0]['connection'] for item in independently['events'])});gate('sftp_capture',w.capture(args.evidence/'03-live-ssh-sftp.png', language='en', anchors=[('Text', 'Local folder')]));gate('sftp_listing_seen');
                payload=bytes((i*37+9)%256 for i in range(100003));source=home/'window-upload.bin';source.write_bytes(payload);dest=home/'window-download.bin'
                w.action_button('↑ Upload')
                w.set_field('Absolute local path', str(source))
                w.action_button('Transfer')
                until(lambda: '/window-upload.bin' in peer.status()['files'])
                owner = independently['auth'][0]['connection']
                w.refresh_remote(peer, [owner], owner)
                w._activate('Button', 'window-upload.bin 97 KiB', 'toggled', resolve=w._remote_target)
                w.download_dialog(dest)
                until(lambda: dest.is_file() and dest.stat().st_size == len(payload))
                assert dest.read_bytes() == payload
                gate('sftp_file_dialog_roundtrip', {'bytes': len(payload), 'sha256': sha(dest),
                                                   'selection': 'explicit manual path field in PTSR transfer dialog'})
                dest.write_bytes(b'local sentinel')
                w.download_dialog(dest, occupied=True)
                assert dest.read_bytes() == b'local sentinel'
                final = peer.status()
                assert [e['connection'] for e in final['events'] if e['kind'] == 'list'] == [owner, owner]
                assert final['auth'] == independently['auth'] and final['connections'] == independently['connections']
                gate('window_download_no_overwrite')
                w.click('Theme');until(lambda:settings()['theme']!='dark',4)
                if settings()['theme']=='black-green':w.click('Theme') # newer builds include the third palette; old archives go straight to light
                until(lambda:settings()['theme']=='light',4);now=peer.status();assert len(now['auth'])==1 and not [e for e in now['events'] if e['kind']=='close'];gate('theme_on_live_session_did_not_reconnect');
            with Window(args.exe.resolve(),home,env) as again:
                again.ready_main();gate('settings_after_process_restart',settings()['language']=='en' and settings()['theme']=='light');assert not any('fixture-only' in r['name'] for r in again.command('list'));again.choose(lambda n:'Preview Keep' in n);again.profile_action('Accounts');check_book(again, db, expected_book)
                gate('edited_account_and_import_after_process_restart')
        assert all(isinstance(v,dict) or v is True for v in report['checks'].values());assert report['checks']['ssh_and_sftp_same_session']['all_one_connection'];report['status']='passed'

def main():
    p=argparse.ArgumentParser();p.add_argument('--exe',type=Path,required=True);p.add_argument('--seed',type=Path,required=True);p.add_argument('--node',type=Path,required=True);p.add_argument('--work',type=Path,required=True);p.add_argument('--evidence',type=Path,required=True);args=p.parse_args();assert sys.platform=='win32' and all(x.is_file() for x in (args.exe,args.seed,args.node));assert not args.evidence.exists(),'evidence directory must be new';report={'time_utc':datetime.now(timezone.utc).isoformat(),'exe_sha256':sha(args.exe),'checks':{},'status':'failed'}
    try:verify(args,report)
    except Exception as e:report['failure']=str(e);print(str(e),file=sys.stderr);return 1
    else:print(json.dumps(report,ensure_ascii=False));return 0
    finally:
        if args.evidence.is_dir():(args.evidence/'results.json').write_text(json.dumps(report,indent=2,ensure_ascii=False)+'\n',encoding='utf-8')
if __name__=='__main__':raise SystemExit(main())
