"""Real Windows terminal workspace regression; only the launched PTSR HWND is driven.
All PowerShell commands and files are synthetic and scoped to a disposable home. No global input.
"""
import argparse
import ctypes
from ctypes import wintypes
import importlib.util
import json
from pathlib import Path
import re
import sys
import tempfile
import time
import math

HERE=Path(__file__).resolve().parent
spec=importlib.util.spec_from_file_location('ptsr_window_qa',HERE/'windows-desktop-smoke.py')
qa=importlib.util.module_from_spec(spec);spec.loader.exec_module(qa)

def wait_file(path):
    return qa.until(lambda:path.is_file() and path.stat().st_size>0,15)

def lines(path):
    return path.read_text('ascii').splitlines() if path.exists() else []

def ready(w,label):
    return w.choose(lambda name:name==label)

def pane_menu(w, label, *, inspect_only=False):
    groups = {'Layout': ('Single pane', 'Two columns', 'Two rows', 'Grid 2×2'),
              'More': ('Macros', 'Send line…'),
              'Раскладка': ('Одна панель',), 'Ещё': ('Макросы',)}
    trigger, = [name for name, items in groups.items() if label in items]
    def route():
        rows = w.command('list')
        # Do not misinterpret a disabled direct control as a compact layout.
        for name in (label, trigger):
            hits = [r for r in rows if r['type'] == 'ControlType.Button' and r['name'] == name]
            if hits:
                if len(hits) != 1 or not w._button(rows, name):
                    raise RuntimeError('ambiguous or disabled pane command')
                return name
    def locate(rows, name):
        hits = [r for r in rows if r['type'] == 'ControlType.Button' and r['name'] == name]
        if hits and (len(hits) != 1 or not w._button(rows, name)):
            raise RuntimeError('ambiguous or disabled pane action')
        return hits[0] if hits else None
    if qa.until(route, 8) == trigger:
        w._activate('Button', trigger, 'invoked', resolve=locate)
    if inspect_only:
        qa.until(lambda: locate(w.command('list'), label), 8)
        close_pane_menu(w, trigger, label)
        return
    pattern = 'toggled' if trigger == 'Layout' else 'invoked'
    w._activate('Button', label, pattern, resolve=locate)


def close_pane_menu(w, trigger, label):
    # AccessKit clicks can leave popup items present after a modal closes.
    def opened():
        rows = w.command('list')
        return all(any(r['type'] == 'ControlType.Button' and r['name'] == text
                       for r in rows) for text in (trigger, label))
    if opened():
        w.action_button(trigger)
    qa.until(lambda: not opened(), 8)


def select_pane(w, number):
    w._activate('Button', f'Pane {number}', 'toggled')


def destination(w, pane, target, *, macro=None):
    rows = w.command('list')
    expected = f'Destination: {target} · Pane {pane}'
    labels = [r['name'] for r in rows if r['type'] == 'ControlType.Text'
              and r['name'].startswith('Destination:')]
    if labels != [expected] or not w._control(rows, 'Text', expected):
        raise RuntimeError('wrong terminal destination')
    if macro is not None:
        if not (w._control(rows, 'Text', 'Run this macro?') and w._control(rows, 'Text', macro)
                and w._button(rows, 'Run once')):
            raise RuntimeError('missing macro confirmation')
    elif not w._control(rows, 'Text', 'Terminal line'):
        raise RuntimeError('missing terminal line form')


def send_line(w, n, text, *, target='Local terminal'):
    select_pane(w, n)
    pane_menu(w, 'Send line…')
    ready(w, 'Terminal line')
    destination(w, n, target)
    w.set_field('Terminal line', text)
    w.action_button('Send once', before=lambda: destination(w, n, target))
    qa.until(lambda: not any(r['name'] == 'Send once' for r in w.command('list')), 8)
    close_pane_menu(w, 'More', 'Send line…')


def play(w, pane, title, *, target='Local terminal', cancel=False):
    select_pane(w, pane)
    pane_menu(w, 'Macros')
    w._activate('Button', title, 'toggled')
    w.action_button('Run macro…')
    ready(w, 'Run once')
    w.action_button('Cancel' if cancel else 'Run once',
                    before=lambda: destination(w, pane, target, macro=title))
    qa.until(lambda: not any(r['name'] == 'Run once' for r in w.command('list')), 8)
    close_pane_menu(w, 'More', 'Macros')


def positions(w,n):
    w.ready_main()
    close_pane_menu(w, 'Layout', 'Single pane')
    def observed():
        rows=[r for r in w.command('list') if r['enabled'] and r['type'] in ('ControlType.ListItem','ControlType.Button','ControlType.CheckBox') and re.fullmatch(r'Pane [1-4]',r['name'])]
        if len(rows)!=n or len(set(r['name'] for r in rows))!=n:return None
        return [(r['x'],r['y']) for r in sorted(rows,key=lambda a:a['name'])]
    return qa.until(observed)

def foreground_owned(w):
    u=ctypes.windll.user32;u.GetForegroundWindow.restype=wintypes.HWND
    return w.owned() and u.GetForegroundWindow()==w.hw

def require_canvas_focus(w,n):
    # Accessibility activation of the header is asynchronous and is not proof of PTY focus.
    assert w.owned()
    u=ctypes.windll.user32
    if not foreground_owned(w):
        w.command('focus_owned_window');qa.until(lambda:foreground_owned(w),4)
    select_pane(w, n)
    def seen():
        rows=w.command('list');headers=[r for r in rows if r['enabled'] and r['name']==f'Pane {n}']
        if len(headers)!=1 or not foreground_owned(w):return False
        h=headers[0]
        # Only the active pane has the session-style menu between header and PTY.
        bars=[r for r in rows if r['enabled'] and r['name']=='Aa' and abs(r['x']-h['x'])<=2
              and 0<=r['y']-h['y']-h['h']<=h['h']]
        if len(bars)!=1:return False
        h=bars[0]
        views=[r for r in rows if r['enabled'] and r['type']=='ControlType.Custom' and r['w']>=100 and r['h']>=60 and abs(r['x']-h['x'])<=2 and 0<=r['y']-h['y']-h['h']<=h['h']]
        return len(views)==1 and views[0]['focused'] and sum(bool(r['focused']) for r in rows)==1
    qa.until(seen,12)

def actual_keys(w):
    # Synthetic digits and Enter sent only to our HWND; never use SendInput/global focus.
    u=ctypes.windll.user32;hw=wintypes.HWND(w.hw)
    for key in [ord('3'),ord('1'),ord('4'),13]:
        assert foreground_owned(w),"Owned terminal lost focus before key-down"
        sc=u.MapVirtualKeyW(key,0)&255;lp=(sc<<16)|1
        assert u.PostMessageW(hw,0x0100,key,wintypes.LPARAM(lp))
        # Allow TranslateMessage/winit to collect the generated WM_CHAR before key-up.
        time.sleep(.12);assert w.owned()
        assert u.PostMessageW(hw,0x0101,key,wintypes.LPARAM(lp|(3<<30)));assert foreground_owned(w),"Owned terminal lost focus during key";time.sleep(.055)

def create_macro(w,title,steps):
    pane_menu(w, 'Macros');w.action_button('New macro');ready(w, 'Macro name');w.set_field('Macro name',title)
    for command in steps:
        w.set_field('Step command',command);ready(w,'Add step');w.click('Add step')
    ready(w,'Save macro');w.click('Save macro');ready(w,title);w.action_button('Cancel')
    w.ready_main()
    close_pane_menu(w, 'More', 'Macros')

GRID = [('Button', f'Pane {i}') for i in range(1, 5)]


def history_colors(image, bounds):
    # The history command runs in pane 1 of a 2x2 grid. Exclude both adjacent
    # panes, the search bar, the header, and the status strip from the count.
    a, b, c, d = (bounds[name] for _, name in GRID)
    if (abs(a[1]-b[1]) > 4 or abs(c[1]-d[1]) > 4
            or abs(a[0]-c[0]) > 4 or abs(b[0]-d[0]) > 4):
        raise RuntimeError('unexpected grid geometry')
    left, top = math.ceil(a[0]), math.ceil(a[1]+a[3])
    right, bottom = math.floor(min(b[0], d[0])), math.floor(min(c[1], d[1]))
    if not (0 <= left < right <= image.width and 0 <= top < bottom <= image.height):
        raise RuntimeError('pane outside capture')
    area = image.crop((left, top, right, bottom))
    counts = {rgb: n for n, rgb in area.getcolors(area.width * area.height)}
    active, other = (counts.get(rgb, 0) for rgb in [(255, 170, 60), (150, 205, 255)])
    if min(active, other) <= 40:
        raise RuntimeError('missing search highlights in pane 1')
    return dict(active_highlight_pixels=active, other_highlight_pixels=other)


def check(args,result,save):
    args.work.mkdir(exist_ok=True,parents=True)
    def gate(key,value=True):
        assert key not in result['checks'];result['checks'][key]=value;save()
    with tempfile.TemporaryDirectory(dir=args.work,prefix='terminal-local-') as name:
        home=Path(name).resolve();env=qa.child_env(home);shelf=home/'profile/macros-v1.json';output=home/'macro.log';macro='QA manual pair'
        def pidfile(i):return home/f'p{i}.txt'
        def initial(w):
            w.session_action('▣ Terminal');ready(w,'Connected');ready(w,'Pane 1')
        with qa.Window(args.exe,home,env) as w:
            w.session_action('▣ Терминал', language='ru');ready(w,'Подключено');pane_menu(w, 'Одна панель', inspect_only=True);pane_menu(w, 'Макросы', inspect_only=True);ready(w,'Найти');w.switch_language();gate('russian_and_english_terminal_controls')
            positions(w,1);pane_menu(w, 'Two columns');c=positions(w,2);assert c[1][0]>c[0][0]+60 and abs(c[1][1]-c[0][1])<4;gate('two_columns_actual_geometry')
            for i in [1,2]:send_line(w,i,f"$PID | Add-Content -Encoding ascii 'p{i}.txt'");wait_file(pidfile(i))
            ids={i:int(lines(pidfile(i))[0]) for i in [1,2]};assert ids[1]!=ids[2];pane_menu(w, 'Two rows');r=positions(w,2);assert abs(r[0][0]-r[1][0])<4 and r[1][1]>r[0][1]+50
            for i in [1,2]:send_line(w,i,f"$PID | Add-Content -Encoding ascii 'p{i}.txt'");qa.until(lambda:len(lines(pidfile(i)))==2);assert list(map(int,lines(pidfile(i))))==[ids[i],ids[i]]
            gate('two_rows_same_shell_pids');pane_menu(w, 'Grid 2×2');g=positions(w,4);assert abs(g[0][1]-g[1][1])<4 and abs(g[2][1]-g[3][1])<4 and abs(g[0][0]-g[2][0])<4 and g[3][0]>g[0][0]+60 and g[3][1]>g[0][1]+50
            for i in [3,4]:send_line(w,i,f"$PID | Add-Content -Encoding ascii 'p{i}.txt'");wait_file(pidfile(i));ids[i]=int(lines(pidfile(i))[0])
            assert len(set(ids.values()))==4;gate('four_real_distinct_powershell_pids',ids)
            if args.capture:gate('grid_capture',w.capture(args.evidence/'01-grid.png', language='en', anchors=GRID))
            for n,marker in [(3,'neighbour'),(2,'raw')]:
                send_line(w,n,f"'ready'|Set-Content {marker}.ready; $q=Read-Host 'QA digits'; ($PID.ToString()+':'+$q) | Add-Content -Encoding ascii {marker}.log");wait_file(home/f'{marker}.ready')
            require_canvas_focus(w,2);actual_keys(w);wait_file(home/'raw.log');observed=lines(home/'raw.log');assert observed==[f'{ids[2]}:314'],('target result',observed)
            assert not (home/'neighbour.log').exists();send_line(w,3,'positive-control');wait_file(home/'neighbour.log');assert lines(home/'neighbour.log')==[f'{ids[3]}:positive-control'];gate('targeted_keystrokes_delivered_once_to_pane_two')
            history="foreach($i in 1..96){if($i -in 2,6){'vt-'+(89*67)}else{'padding-'+$i}}; 'done'|Set-Content hist.ready"
            query='vt-'+str(89*67);assert query not in history;send_line(w,1,history);wait_file(home/'hist.ready');w.click('Find');w.set_field('Search text',query);w.click('Search');ready(w,'Match: 1/2');w.click('Next match');ready(w,'Match: 2/2');w.click('Previous match');ready(w,'Match: 1/2')
            if args.capture:
                details = w.capture(args.evidence/'02-history.png', language='en',
                                    anchors=[*GRID, ('Text', 'Match: 1/2')], validate=history_colors)
                gate('history_capture',details)
            w.click('Close search');gate('computed_scrollback_two_matches_forward_and_backward');select_pane(w, 3);w.click('Find');w.set_field('Search text',query);w.click('Search');ready(w,'Match: 0/0');w.click('Close search');gate('search_isolated_from_neighbour')
            steps=["('step-a:'+$PID)|Add-Content -Encoding ascii macro.log","('step-b:'+$PID)|Add-Content -Encoding ascii macro.log"];create_macro(w,macro,steps);wait_file(shelf);raw=shelf.read_bytes();assert all(x.encode() not in raw for x in ['step-a:','step-b:','raw.ready','VT-','Set-Content']);entry=json.loads(raw)['items'][0];assert entry['meta']['name']==macro and entry['meta']['steps']==2 and entry['body']['dpapi'] and entry['body']['attestation'];assert not output.exists();gate('saving_manual_steps_does_not_run_or_store_plaintext')
            play(w, 2, macro, cancel=True)
            send_line(w, 2, "$PID | Set-Content -Encoding ascii cancelled.pid")
            wait_file(home/'cancelled.pid')
            assert lines(home/'cancelled.pid') == [str(ids[2])] and not output.exists()
            play(w, 2, macro)
            expected=[f'step-a:{ids[2]}',f'step-b:{ids[2]}'];qa.until(lambda:lines(output)==expected);assert lines(home/'raw.log')==[f'{ids[2]}:314'];gate('cancel_sends_nothing_run_sends_each_step_once_to_selected_pid')
            pane_menu(w, 'Single pane');ready(w,'Apply layout');w.action_button('Cancel');w.ready_main();positions(w,4);pane_menu(w, 'Single pane');w.click('Apply layout');positions(w,1);send_line(w,1,"$PID | Add-Content -Encoding ascii p1.txt");qa.until(lambda:len(lines(pidfile(1)))==3);assert lines(pidfile(1))==[str(ids[1])]*3 and lines(output)==expected;gate('shrink_requires_confirmation_primary_shell_survives')
        with qa.Window(args.exe,home,env) as w:
            w.ready_main();initial(w);send_line(w,1,"$PID | Set-Content -Encoding ascii again.pid");wait_file(home/'again.pid');again=int(lines(home/'again.pid')[0]);play(w, 1, macro);expected+=[f'step-a:{again}',f'step-b:{again}'];qa.until(lambda:lines(output)==expected);gate('manual_macro_restores_after_restart')
            pane_menu(w, 'Macros');w._activate('Button', macro, 'toggled');w.click('Delete macro…');ready(w,'Delete this macro?');w.click('Delete macro');ready(w,'No saved macros.');assert json.loads(shelf.read_bytes())['items']==[];w.click('Cancel');assert lines(output)==expected;gate('confirmed_deletion_persists_without_replay')

def main():
    p=argparse.ArgumentParser(description=__doc__)
    for key in ('exe','work','evidence'):p.add_argument('--'+key,type=Path,required=True)
    p.add_argument('--capture',action='store_true');a=p.parse_args();a.exe=a.exe.resolve(strict=True);assert sys.platform=='win32' and not a.evidence.exists();a.evidence.mkdir(parents=True)
    result={'status':'running','exe_sha256':qa.sha(a.exe),'checks':{}}
    def save():(a.evidence/'results.json').write_text(json.dumps(result,ensure_ascii=False,indent=2)+'\n',encoding='utf-8')
    try:check(a,result,save)
    except Exception as e:
        result.update(status='failed',failure=type(e).__name__+': '+str(e));save();raise
    result['status']='passed';save();print(json.dumps(result,ensure_ascii=False))
if __name__=='__main__':main()
