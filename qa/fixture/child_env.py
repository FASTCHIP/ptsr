"""Isolated Windows QA environment, also used without GUI dependencies."""
import os
import subprocess
from pathlib import Path


def child_env(home):
    system=Path(os.environ['SystemRoot']);sys32=system/'System32';dirs=[home/'AppData/Roaming',home/'AppData/Local',home/'temp']
    for d in dirs:d.mkdir(parents=True,exist_ok=True)
    env={k.upper():v for k,v in os.environ.items() if k.upper() in {'SYSTEMROOT','WINDIR','SYSTEMDRIVE','COMSPEC','OS','PATHEXT','PROGRAMFILES','PROGRAMFILES(X86)','PROGRAMW6432','PROGRAMDATA','PROCESSOR_ARCHITECTURE','NUMBER_OF_PROCESSORS'}}
    env.update(HOME=str(home),USERPROFILE=str(home),APPDATA=str(dirs[0]),LOCALAPPDATA=str(dirs[1]),TEMP=str(dirs[2]),TMP=str(dirs[2]),TMPDIR=str(dirs[2]),PATH=str(sys32));return env


def checked_peer_env(node, env, home):
    """Check this checkout's install and scope both module paths to the SSH peer."""
    fixture = Path(__file__).resolve().parent
    modules = fixture / 'node_modules'
    peer = env.copy()
    for key, name in [('PTSR_QA_SSH2', 'ssh2'), ('PTSR_QA_NODE_PTY', 'node-pty')]:
        package = modules / name
        if not package.is_dir() or package.resolve() != package:
            raise ValueError(f'expected local qa/fixture/node_modules/{name}')
        peer[key] = str(package)
    # Validate actual entry points and transitive resolution before the server starts.
    result = subprocess.run([node, fixture / 'check-ssh.cjs'], cwd=home, env=peer,
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                            stderr=subprocess.DEVNULL, timeout=15)
    if result.returncode or result.stdout.splitlines() != [b'SSH fixture: 7 local packages verified']:
        raise ValueError('SSH fixture check failed; see qa/fixture/README.md')
    return peer
