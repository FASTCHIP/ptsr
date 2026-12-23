"""One test, one disposable GNOME Keyring; never contact an inherited D-Bus."""
import os
from pathlib import Path
import secrets
import subprocess as sp
import sys
import time

import dbus

root = Path.cwd()
address = os.environ['DBUS_SESSION_BUS_ADDRESS']
assert Path.home() == root and address.startswith(f'unix:path={root}/bus,')
assert os.environ['PTSR_QA_PRIVATE_TEST'] == sys.argv[3] and sys.argv[2] == '--exact'
bus = dbus.bus.BusConnection(address)
service = 'org.freedesktop.secrets'
control = dbus.Interface(bus.get_object('org.freedesktop.DBus', '/org/freedesktop/DBus'),
                         'org.freedesktop.DBus')
assert not bus.name_has_owner(service) and service not in control.ListActivatableNames()
ctl = root / 'keyring'
ctl.mkdir(mode=0o700)
proc = sp.Popen(['/usr/bin/gnome-keyring-daemon', '--foreground', '--components=secrets',
                 f'--control-directory={ctl}', '--unlock'], stdin=sp.PIPE,
                stdout=sp.DEVNULL, stderr=sp.DEVNULL)
try:
    proc.stdin.write(secrets.token_hex(24).encode())
    proc.stdin.close()
    deadline = time.monotonic() + 8
    while not bus.name_has_owner(service) and proc.poll() is None and time.monotonic() < deadline:
        time.sleep(0.04)
    assert proc.poll() is None and control.GetConnectionUnixProcessID(service) == proc.pid
    sp.run(sys.argv[1:], check=True, stdin=sp.DEVNULL, timeout=90)
finally:
    if proc.poll() is None:
        proc.terminate()
    try:
        proc.wait(timeout=5)
    except sp.TimeoutExpired:
        proc.kill()
        proc.wait()
        raise
