"""Verify source archives, adjust pinned security dependencies and apply the UI patches.
Re-run with --check before building a release. Never write into a Cargo registry or overwrite a changed tree.
"""
import argparse
import hashlib
import io
import json
from pathlib import Path, PurePosixPath
import os
import tarfile
import tempfile
import subprocess
from urllib.request import urlopen

ROOT=Path(__file__).resolve().parents[1]
# Upstream .crate SHA-256 pins; adapters validated against exact original source bytes.
LOCK={
      'ironrdp-mstsgu':('0.1.2','b016f5e39aa36a3c5b1dbb766a2c7c04787d567268bf8ab03da193abf37d1b68',()),
      'accesskit_windows':('0.32.1','eff7009f1a532e917d66970a1e80c965140c6cfbbabbdde3d64e5431e6c78e21',()),
      'winit':('0.30.13','a6755fa58a9f8350bd1e472d4c3fcc25f824ec358933bba33306d0b63df5978d',()),
      'virtual-file-transfer':('0.1.0','5d9c42f5d67de3aea82b4e5a29d49cda2411f8d48e434f4a7cbedcb70e01a47c',()),
      'iso7816':('0.1.4', 'cd3c7e91da489667bb054f9cd2f1c60cc2ac4478a899f403d11dbc62189215b0', ()),
      'ironrdp-connector':('0.12.0', '0c7dc2114dd834136536b8381219fd192ceeda66039b9c7f391a468e3d046271', ()),
      'eframe':('0.35.0','8dc8234e2f681b2afd2b2e8c332fa614de2fddbdcb28d0acf5c420449682ea90',()),
      'sspi':('0.24.0','4e20b6d9616102a3b3359890dd1ecc76960e0e659549e74d8a14ee3b0a26c59d',()),
}

# Only the library sources, manifest and notices are part of these overrides.
# Pin the patch bytes and the complete output (relative path -> file digest).
ADAPTERS = {
    'ironrdp-mstsgu': ('mstsgu-gateway-policy.patch',
                       '270954a0a40c30786bd831b560ab2b837dd013861daaa389bb8e4b17798704e4',
                       '5330f63e39aa5115349b32911b1afeeb6ac996a2509023f0445adc42e2ab1120'),
    'sspi': ('sspi-system-kerberos.patch',
             '33e5f146e6071d3882f95b49a8046fc24455454422c51de00ef2f65edfa57832',
             '4b22972729fb195180cb0dd83e5d1770f1d06b93af834291c8aa3a8eb80917f8'),
}


def patched_library(name, files):
    filename, patch_sha, tree_sha = ADAPTERS[name]
    delta = (ROOT / 'tools' / 'patches' / filename).read_bytes()
    check(hashlib.sha256(delta).hexdigest() == patch_sha, 'patch checksum mismatch: ' + filename)
    with tempfile.TemporaryDirectory() as workdir:
        work = Path(workdir)
        for path, data in files.items():
            if path.startswith('src/') or path in ('Cargo.toml', 'README.md', 'LICENSE-MIT', 'LICENSE-APACHE'):
                output = work / path
                output.parent.mkdir(exist_ok=True, parents=True)
                output.write_bytes(data)
        subprocess.run(['git', '-c', 'core.autocrlf=false', 'apply', '--no-index', '-'],
                       cwd=work, input=delta, check=True)
        patched = {p.relative_to(work).as_posix(): p.read_bytes()
                   for p in work.rglob('*') if p.is_file()}
    digests = {key: hashlib.sha256(data).hexdigest() for key, data in patched.items()}
    actual = hashlib.sha256(json.dumps(digests, sort_keys=True).encode()).hexdigest()
    check(actual == tree_sha, 'unexpected patched source tree: ' + name)
    return patched

def check(ok,msg):
    if not ok:raise RuntimeError(msg)

def material(cargo,base,online,name):
    version,checksum,edges=LOCK[name];prefix=f'{name}-{version}';file=prefix+'.crate'
    archives=sorted((cargo/'registry/cache').glob('*/'+file))+[base/'archives'/file]
    local=next((x for x in archives if x.is_file()),None)
    if local:data=local.read_bytes()
    else:
        check(online,'missing archive (restore with --download): '+file)
        with urlopen(f'https://static.crates.io/crates/{name}/{file}',timeout=30) as resp:data=resp.read(8*1024*1024+1)
    check(hashlib.sha256(data).hexdigest()==checksum,'archive checksum mismatch: '+file)
    if not local:
        local=base/'archives'/file;local.parent.mkdir(exist_ok=True,parents=True)
        with local.open('xb') as f:f.write(data)
    files={}
    with tarfile.open(fileobj=io.BytesIO(data),mode='r:gz') as arc:
        for member in arc:
            if member.isdir():continue
            p=PurePosixPath(member.name);check(member.isfile() and p.parts[0]==prefix and len(p.parts)>1 and '..' not in p.parts and '\\' not in member.name and ':' not in member.name and not p.is_absolute(),'unsafe archive member')
            key=PurePosixPath(*p.parts[1:]).as_posix();check(key not in files,'duplicate archive member');files[key]=arc.extractfile(member).read()
    if name in ADAPTERS:
        return prefix, patched_library(name, files)
    if name == 'accesskit_windows':
        # In-process Windows UIA provider: report the real owner for every node.
        source = 'src/node.rs'
        before = 'e2e558a8f7ce54cd7d5b66e95cd65f42f7ee2533ece0b7796a999348f6640e49'
        after = '3d6cbbbd5f367d781e9927b9a20eb799205c23563ca0fe304fd8f5148a377f31'
        check(hashlib.sha256(files[source]).hexdigest() == before, 'unexpected AccessKit source')
        marker = b'                    UIA_FrameworkIdPropertyId => result = state.toolkit_name().into(),'
        check(files[source].count(marker) == 1, 'AccessKit property adapter drift')
        arm = b'                    UIA_ProcessIdPropertyId => result = (std::process::id() as i32).into(),\n'
        files[source] = files[source].replace(marker, arm + marker)
        check(hashlib.sha256(files[source]).hexdigest() == after, 'unexpected patched AccessKit bytes')
        files.pop('.cargo_vcs_info.json', None)
        files['PTSR-PATCH.md'] = (b'accesskit_windows 0.32.1 (MIT OR Apache-2.0). PTSR modifies src/node.rs '
                                  b'to expose the in-process provider PID on the root and its descendants.\n')
    if name == 'winit':
        expected = {'src/platform_impl/windows/definitions.rs': '9f07fd874b923be2689f4845dbdaa43825f245f95339300866e2a8da32964788', 'src/platform_impl/windows/drop_handler.rs': 'a130830db0d6a41d0f62b80740e12a4c5c6fb11f345dcb44c6b64f7e99ac3090'}
        with tempfile.TemporaryDirectory() as tmp:
            for source in expected:
                out = Path(tmp)/source
                out.parent.mkdir(parents=True, exist_ok=True)
                out.write_bytes(files[source])
            delta = (ROOT/'tools/patches/winit-ole-position.patch').read_text(encoding='utf8').encode()
            subprocess.run(['git', '-c', 'core.autocrlf=false', 'apply', '--no-index', '-'],
                           cwd=tmp, input=delta, check=True)
            for source, digest in expected.items():
                files[source] = (Path(tmp)/source).read_bytes()
                check(hashlib.sha256(files[source]).hexdigest() == digest, 'unexpected winit bytes')
    if name == 'eframe':
        source = 'src/native/glow_integration.rs'
        patches = ROOT/'tools/patches'
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)/source
            out.parent.mkdir(parents=True)
            out.write_bytes(files[source])
            # Canonical LF input even on Git for Windows with autocrlf enabled.
            delta = (patches/'eframe-child-accesskit.patch').read_text(encoding='utf8').encode()
            subprocess.run(['git', '-c', 'core.autocrlf=false', 'apply', '--no-index', '--whitespace=nowarn', '-'], cwd=tmp, input=delta, check=True)
            files[source] = out.read_bytes()
            check(hashlib.sha256(files[source]).hexdigest() == '492691c484ef435561f1b9961a65123eb59e1445cb2994d302cab4e7b25d0774', 'unexpected patched eframe bytes')
        files.pop('.cargo_vcs_info.json')
        files['PTSR-PATCH.md'] = (patches/'PTSR-PATCH.md').read_text(encoding='utf8').encode()
    manifest=files['Cargo.toml'];
    # Bind the RDP consumers to stable RustCrypto; never modify the registry.
    if name == 'ironrdp-connector':
        source = 'src/credssp.rs'
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp)/source
            out.parent.mkdir(parents=True)
            out.write_bytes(files[source])
            delta = (ROOT/'tools/patches/ironrdp-sspi-024.patch').read_text(encoding='utf8').encode()
            subprocess.run(['git','-c','core.autocrlf=false','apply','--no-index','-'],cwd=tmp,input=delta,check=True)
            files[source] = out.read_bytes()
            check(hashlib.sha256(files[source]).hexdigest() == 'c30841dd35127191b86b590e92d88436540a82524b0caf75c2812b8a6a3f57f9', 'unexpected connector bytes')
        files.pop('.cargo_vcs_info.json', None)
        changes = [(b'"=7.0.0-rc.26"', b'"=7.0.0-rc.31"'),
                   (b'"0.15"', b'"0.16"'), (b'"0.23"', b'"0.24"')]
    elif name == 'iso7816':
        # heapless 0.9 returns CapacityError instead of (); keep the public error contract.
        source = 'src/command.rs'
        call = b'self.data.extend_from_slice(command.data())'
        check(files[source].count(call) == 1, 'iso7816 adapter drift')
        files[source] = files[source].replace(call, call+b'.map_err(|_| ())')
        changes = [(b'[dependencies.heapless]\nversion = "0.7"', b'[dependencies.heapless]\nversion = "=0.9.4"')]
    else:
        changes = []
    for old, new in changes:
        check(manifest.count(old) == 1, 'dependency pin drift: '+prefix)
        manifest = manifest.replace(old, new)
    for child in edges:
        marker=f'[dependencies.{child}]'.encode();check(manifest.count(marker)==1,'source manifest drift: '+prefix)
        manifest=manifest.replace(marker,marker+f'\npath = "../{child}-{LOCK[child][0]}"'.encode())
    files['Cargo.toml']=manifest;return prefix,files

def restore(cargo,base,verify,online):
    count=0
    for name in LOCK:
        prefix,files=material(cargo,base,online,name);dest=base/prefix
        if not dest.exists():
            check(not verify,'missing prepared source '+prefix);base.mkdir(exist_ok=True,parents=True)
            with tempfile.TemporaryDirectory(dir=base,prefix='restore-') as tmp:
                tree=Path(tmp)/prefix;tree.mkdir()
                for key,data in files.items():
                    out=tree/key;out.parent.mkdir(exist_ok=True,parents=True);out.write_bytes(data)
                tree.rename(dest)
        check(not dest.is_symlink() and dest.is_dir(),'invalid source directory');actual=set()
        for f in dest.rglob('*'):
            check(not f.is_symlink() and not (hasattr(f,'is_junction') and f.is_junction()),'symlink in source copy')
            if f.is_file():actual.add(f.relative_to(dest).as_posix())
        check(actual==set(files),'extra/missing vendored source: '+prefix)
        for key,b in files.items():check((dest/key).read_bytes()==b,'source content mismatch: '+prefix+'/'+key)
        count+=len(files)
    return {'verified_packages':len(LOCK),'verified_files':count,'manifest_path_edges':sum(len(v[2]) for v in LOCK.values())}

def main():
    p=argparse.ArgumentParser(description=__doc__);p.add_argument('--cargo-home',type=Path,default=Path(os.environ.get('CARGO_HOME',Path.home()/'.cargo')));p.add_argument('--check',action='store_true');p.add_argument('--download',action='store_true');a=p.parse_args();print(json.dumps(restore(a.cargo_home,ROOT/'.cargo-vendor',a.check,a.download)))
if __name__=='__main__':main()
