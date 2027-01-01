"""Offline controls for qa/verify-windows-preview-archive.py and its preview-r5 path.

The only real archive used is the existing preview-r4 ZIP, and only through the
manifest-only mode (no window). Every other case is a synthetic archive or a
temporary JSON copy, so delivery artifacts are never modified.
"""
import hashlib
import importlib.util
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
import zipfile

ROOT = Path(__file__).resolve().parents[2]
QA = ROOT / 'qa'
NL = chr(10)
R4_RECORD = ROOT / 'artifacts/full-port/rdp-r4/acceptance.json'
PARENT_APPEARANCE = ROOT / 'artifacts/full-port/appearance/parent/window-3/results.json'


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


VER = load('ptsr_archive_verify_under_test', QA / 'verify-windows-preview-archive.py')


def digest(data):
    return hashlib.sha256(data).hexdigest()


def manifest_of(members):
    return ''.join(digest(data) + '  ' + name + NL for name, data in sorted(members.items())).encode()


def base_index(revision='preview-r4'):
    return {'version': '0.1.0-alpha.1', 'revision': revision,
            'build_label': 'PTSR 0.1.0-alpha.1 (' + revision + ')',
            'packages': [{'name': 'synthetic', 'version': '1.0.0', 'cargo_checksum': 'a' * 64,
                          'notices': [{'file': 'notices/synthetic/license.txt',
                                       'sha256': digest(b'synthetic notice')}]}],
            'pe_imported_dlls': []}


def base_members(exe=b'MZ synthetic release program', index=None):
    idx = base_index() if index is None else index
    return {'PTSR.exe': exe,
            'README-ru.md': 'preview readme'.encode(),
            'LICENSE-PTSR.txt': b'MIT',
            'NOTICE-INDEX.json': json.dumps(idx, ensure_ascii=False).encode(),
            'notices/synthetic/license.txt': b'synthetic notice'}


def write_zip(directory, members):
    path = Path(directory) / 'preview.zip'
    with zipfile.ZipFile(path, 'w', zipfile.ZIP_DEFLATED) as z:
        for name, data in sorted(members.items()):
            z.writestr(name, data)
    return path


class WindowReportContract(unittest.TestCase):
    """Exercise the archive consumer, not a local copy of its predicate."""

    def test_telnet_exact_flags(self):
        keys = {'manual_telnet_cancel_and_prompt_send_no_login',
                'second_plaintext_connection_needs_its_own_confirmation',
                'vt_cursor_and_status_replies_only_on_requesting_socket_with_macro_form_open',
                'replay_contains_only_explicit_step_no_manual_input_prompt_or_vt_reply',
                'removed_telnet_closes_live_neighbour_still_answers_once'}
        def accept(values):
            VER.check_window_report('telnet', None, {'checks': values}, None)
        good = dict.fromkeys(keys, True)
        accept(good)
        for key in sorted(keys):
            short = good.copy()
            del short[key]
            for bad in (short, dict(short, decoy=True), good | {key: 1}, good | {key: False}):
                with self.assertRaises(ValueError):
                    accept(bad)
        with self.assertRaisesRegex(ValueError, 'duplicate evidence key'):
            json.loads('{"checks":{"gate":false,"g\\u0061te":true}}', object_pairs_hook=VER.unique_fields)

    def test_formats_offline(self):
        gates = ['cancel_selected_moba_preview_preserves_database',
                 'cp1251_moba_selected_row_and_folder_only', 'utf16le_putty_ssh_only_literal_username',
                 'native_export_six_metadata_fields_only', 'reimport_native_export_adds_no_rows',
                 'restored_profile_after_process_restart']
        good = dict(gates=gates, archive_sha256='a'*64, server_connections=0, input_files_unchanged=True)
        def accept(data):
            VER.check_window_report('formats', None, data, 'a'*64)
        accept(good)
        for change in (dict(gates=gates[1:]+gates[1:2]), dict(gates=dict.fromkeys(gates, True)),
                       dict(gates=gates[:-1]), dict(gates=gates[:-1]+['decoy']),
                       dict(server_connections=False), dict(server_connections=0.0),
                       dict(input_files_unchanged=1), dict(archive_sha256='b'*64)):
            with self.assertRaises(ValueError):
                accept(good | change)

    def test_main_session_types_and_files(self):
        from unittest.mock import patch, call
        good = dict.fromkeys(VER.MAIN_FLAGS, True)
        good.update(native_hwnd=dict(owned=True, pid=42),
                    single_click_select_only=dict(action={'toggled': True}, role='ControlType.Button',
                                                  server_connections=0),
                    ssh_and_sftp_same_session=dict(auth_count=1, all_one_connection=True),
                    sftp_file_dialog_roundtrip=dict(bytes=100003,
                        sha256=digest(bytes((i*37+9)%256 for i in range(100003))),
                        selection='explicit manual path field in PTSR transfer dialog'))
        filenames = {'light_capture':'01-light-ru.png', 'dark_capture':'02-dark-en.png',
                     'sftp_capture':'03-live-ssh-sftp.png'}
        for key, name in filenames.items():
            good[key] = dict(file=name, sha256=digest(name.encode()))
        with patch.object(VER, 'check_capture') as capture:
            VER.check_main(QA, good)
            self.assertCountEqual(capture.call_args_list, [call(QA, good[k], name) for k, name in filenames.items()])
            for key, delta in [('native_hwnd', {'pid': True}),
                               ('single_click_select_only', {'server_connections': False}),
                               ('single_click_select_only', {'action': {'toggled': 1}}),
                               ('ssh_and_sftp_same_session', {'auth_count': True}),
                               ('ssh_and_sftp_same_session', {'auth_count': 1.0}),
                               ('ssh_and_sftp_same_session', {'all_one_connection': 1}),
                               ('sftp_file_dialog_roundtrip', {'bytes': 100003.0}),
                               ('sftp_file_dialog_roundtrip', {'sha256': 'c'*64}),
                               ('dark_capture', good['light_capture'])]:
                with self.assertRaises(ValueError):
                    VER.check_main(QA, good | {key: good[key] | delta})


class SyntheticArchive(unittest.TestCase):
    """Damage the archive in one place each time and require a named rejection."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def build(self, members=None, exe=b'MZ synthetic release program'):
        data = base_members(exe) if members is None else members
        if 'FILES.sha256' not in data:
            data['FILES.sha256'] = manifest_of({k: v for k, v in data.items() if k != 'FILES.sha256'})
        return write_zip(self.dir, data), digest(exe)

    def dest(self):
        folder = Path(tempfile.mkdtemp(dir=self.dir))
        return folder / 'unpacked'

    def rejected(self, message, members=None, revision='preview-r4'):
        archive, exe_hash = self.build(members)
        dest = self.dest()
        with self.assertRaises(ValueError) as caught:
            VER.verify_zip(archive, digest(archive.read_bytes()), exe_hash, dest, revision)
        self.assertIn(message, str(caught.exception))
        self.assertEqual(list(dest.parent.iterdir()), [])

    def test_invalid_product_version_with_matching_display_label(self):
        for value in (None, 7, '', ' bad', 'x\ny', 'alpha.2 ', 'a\x00b'):
            with self.subTest(value=value):
                idx = base_index()
                if value is None:
                    del idx['version']
                else:
                    idx['version'] = value
                idx['build_label'] = f'PTSR {value} (preview-r4)'
                self.rejected('invalid product version', base_members(index=idx))

    def test_wrong_guide_before_pe_or_output(self):
        revision = 'desktop-preview.2'
        idx = base_index(revision)
        font, files = VER.font_expectation()
        idx['embedded_fonts'] = [font]
        data = base_members(index=idx) | files
        line = 'Проверка версии: `PTSR.exe --version`. Ожидается `' + idx['build_label'] + '`.'
        stale = line.replace(revision, 'desktop-preview.1')
        for text in ('', stale, line + NL + line, stale + NL + idx['build_label']):
            with self.subTest(text=text):
                members = data | {'README-ru.md': text.encode()}
                self.rejected('README-ru.md version instruction mismatch', members, revision)

    def test_missing_notice_with_null_digest(self):
        idx = base_index()
        idx['packages'][0]['notices'][0].update(file='notices/missing', sha256=None)
        self.rejected('missing dependency notice', base_members(index=idx))

    def test_invalid_dependency_rows(self):
        row = base_index()['packages'][0]
        for rows in (None, {}, [], [None], [row, row], [dict(row, name=[])],
                     [dict(row, version='')], [dict(row, cargo_checksum=None)]):
            with self.subTest(rows=rows):
                self.rejected('invalid dependency index', base_members(index=dict(base_index(), packages=rows)))

    def test_invalid_notice_rows(self):
        note = base_index()['packages'][0]['notices'][0]
        for notes in (None, {}, [], [None], [dict(note, file=[])], [dict(note, sha256='b' * 64)],
                      [dict(note, file='LICENSE-PTSR.txt', sha256=digest(b'MIT'))]):
            with self.subTest(notes=notes):
                idx = base_index()
                idx['packages'][0]['notices'] = notes
                self.rejected('missing dependency notice', base_members(index=idx))

    def test_last_notice_bytes_checked_before_output(self):
        data = base_members()
        data['FILES.sha256'] = manifest_of(data)
        data['notices/synthetic/license.txt'] += b'!'
        self.rejected('member hash mismatch: notices/synthetic/license.txt', data)

    def test_manifest_missing_a_member(self):
        data = base_members()
        partial = {k: v for k, v in data.items() if k != 'README-ru.md'}
        data['FILES.sha256'] = manifest_of(partial)
        self.rejected('manifest coverage mismatch', data)

    def test_manifest_duplicate_line(self):
        data = base_members()
        text = manifest_of(data)
        data['FILES.sha256'] = text + text.splitlines(True)[0]
        self.rejected('malformed manifest', data)

    def test_manifest_hash_of_other_content(self):
        data = base_members()
        data['FILES.sha256'] = manifest_of(data)
        data['README-ru.md'] = b'preview readme changed'
        self.rejected('member hash mismatch', data)

    def test_extra_program(self):
        data = base_members()
        data['helper.exe'] = b'MZ second program'
        self.rejected('unexpected or extra program', data)

    def test_extra_release_file(self):
        data = base_members()
        data['notes.txt'] = b'not part of the release'
        self.rejected('unexpected release contents', data)

    def test_absolute_member_path(self):
        data = base_members()
        data['/evil.txt'] = b'x'
        self.rejected('invalid ZIP member', data)

    def test_traversal_member_path(self):
        data = base_members()
        data['a/../evil.txt'] = b'x'
        self.rejected('invalid ZIP member', data)

    def test_missing_notice_index(self):
        data = base_members()
        data.pop('NOTICE-INDEX.json')
        self.rejected('unexpected release contents', data)

    def test_revision_differs_from_expected(self):
        self.rejected('archive revision differs from the expected revision', revision='preview-r5')

    def test_label_disagrees_with_revision(self):
        index = dict(base_index(), build_label='PTSR 0.1.0-alpha.1 (preview-r3)')
        self.rejected('build label disagrees with release revision', base_members(index=index))

    def test_r5_requires_embedded_font(self):
        self.rejected('missing embedded Cantarell notice', base_members(index=base_index('preview-r5')), 'preview-r5')

    def test_wrong_zip_hash(self):
        archive, exe_hash = self.build()
        with self.assertRaises(ValueError) as caught:
            VER.verify_zip(archive, '0' * 64, exe_hash, self.dest())
        self.assertIn('ZIP hash mismatch', str(caught.exception))

    def test_wrong_exe_hash(self):
        archive, _ = self.build()
        with self.assertRaises(ValueError) as caught:
            VER.verify_zip(archive, digest(archive.read_bytes()), '0' * 64, self.dest())
        self.assertIn('unexpected or extra program', str(caught.exception))

    def test_invalid_expected_revision(self):
        archive, exe_hash = self.build()
        with self.assertRaises(ValueError):
            VER.verify_zip(archive, digest(archive.read_bytes()), exe_hash, self.dest(), 'preview-5')

    def test_structurally_valid_archive_reaches_pe_check(self):
        # Nothing before the PE reader may reject these members: proves the negative
        # cases above fail for their own reason, not a blanket refusal.
        exe = bytearray(192)
        exe[:2] = b'MZ'
        exe[0x3c:0x40] = (64).to_bytes(4, 'little')
        exe[64:68] = b'PE' + bytes(2)
        exe[68:70] = (0x8664).to_bytes(2, 'little')
        archive, exe_hash = self.build(exe=bytes(exe))
        with self.assertRaises(AssertionError) as caught:
            VER.verify_zip(archive, digest(archive.read_bytes()), exe_hash, self.dest())
        self.assertIn('expected x64 windows GUI PE', str(caught.exception))


class IndexAndFont(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.font, cls.files = VER.font_expectation()

    def test_r5_index_with_audited_font_passes(self):
        idx = base_index('preview-r5')
        idx['embedded_fonts'] = [self.font]
        VER.verify_index(idx, 'preview-r5', self.font)

    def test_r4_index_without_font_record_still_passes(self):
        VER.verify_index(base_index(), 'preview-r4')

    def test_r5_index_without_font_record_is_rejected(self):
        with self.assertRaises(ValueError) as caught:
            VER.verify_index(base_index('preview-r5'), 'preview-r5', self.font)
        self.assertIn('missing embedded Cantarell notice', str(caught.exception))

    def test_foreign_font_record_is_rejected(self):
        idx = base_index('preview-r5')
        idx['embedded_fonts'] = [dict(self.font, font_sha256='0' * 64)]
        with self.assertRaises(ValueError) as caught:
            VER.verify_index(idx, 'preview-r5', self.font)
        self.assertIn('differs from the audited OFL asset', str(caught.exception))

    def test_non_ofL_font_license_is_rejected(self):
        idx = base_index('preview-r5')
        idx['embedded_fonts'] = [dict(self.font, license='MIT')]
        with self.assertRaises(ValueError) as caught:
            VER.verify_index(idx, 'preview-r5', self.font)
        self.assertIn('differs from the audited OFL asset', str(caught.exception))

    def test_duplicate_font_records_are_rejected(self):
        idx = base_index('preview-r5')
        idx['embedded_fonts'] = [self.font, self.font]
        with self.assertRaises(ValueError):
            VER.verify_index(idx, 'preview-r5', self.font)

    def test_real_ofl_notice_bytes_pass(self):
        members = dict(self.files)
        manifest = {name: digest(data) for name, data in members.items()}
        VER.verify_font_bytes(manifest, members, members.__getitem__, self.font['notice'])

    def test_replaced_notice_bytes_are_rejected(self):
        members = dict(self.files)
        manifest = {name: digest(data) for name, data in members.items()}

        def read(name):
            return b'MIT License' if name == self.font['notice'] else members[name]

        with self.assertRaises(ValueError) as caught:
            VER.verify_font_bytes(manifest, members, read, self.font['notice'])
        self.assertIn('differs from the audited asset', str(caught.exception))

    def test_notice_missing_from_manifest_is_rejected(self):
        manifest = {name: digest(data) for name, data in self.files.items()}
        manifest.pop(self.font['notice'])
        with self.assertRaises(ValueError) as caught:
            VER.verify_font_bytes(manifest, self.files, self.files.__getitem__, self.font['notice'])
        self.assertIn('missing from manifest', str(caught.exception))

    def test_license_without_ofl_terms_is_rejected(self):
        fake = b'Copyright 2019 The Cantarell Project Authors'
        members = {self.font['notice']: fake}
        manifest = {name: digest(data) for name, data in members.items()}
        with self.assertRaises(ValueError) as caught:
            VER.verify_font_bytes(manifest, members, members.__getitem__, self.font['notice'])
        self.assertIn('not the real OFL 1.1 Cantarell text', str(caught.exception))


class EvidenceReports(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.exe = self.dir / 'unpacked' / 'PTSR.exe'
        self.exe.parent.mkdir()
        self.exe.write_bytes(b'release executable')
        self.exe_hash = digest(self.exe.read_bytes())

    def tearDown(self):
        self.tmp.cleanup()

    def report(self, name, value):
        path = self.dir / name
        path.write_text(json.dumps(value, ensure_ascii=False), encoding='utf-8')
        return path

    def validator(self, gates):
        return lambda path, exe_hash: dict(gates)

    def appearance(self, images=None, status='passed', exe_hash=None):
        return {'status': status, 'exe_sha256': exe_hash or self.exe_hash,
                'running_images': images if images is not None else
                [{'pid': 101, 'image': str(self.exe.resolve()), 'sha256': self.exe_hash},
                 {'pid': 202, 'image': str(self.exe.resolve()), 'sha256': self.exe_hash}]}

    def interactive(self, checks=None, status='passed', exe_hash=None):
        checks = checks if checks is not None else {
            mode: {'profile_single_click_connections': 0, 'wire': {'connections': 0, 'events': []}}
            for mode in ('trust_declined', 'success', 'cancel_round_two',
                         'wrong_round_two', 'zero_then_empty', 'empty_prompt')}
        return {'status': status, 'exe_sha256': exe_hash or self.exe_hash, 'checks': checks}

    def test_appearance_passes_with_extracted_paths(self):
        gates = {'appearance_theme_black_green': True, 'appearance_restart_process_reused': True}
        path = self.report('appearance.json', self.appearance())
        self.assertEqual(VER.check_appearance(path, self.exe, self.exe_hash, self.validator(gates)), gates)

    def test_appearance_target_build_path_is_rejected(self):
        target = ROOT / 'target' / 'x86_64-pc-windows-msvc' / 'release' / 'PTSR.exe'
        images = [{'pid': 1, 'image': str(target), 'sha256': self.exe_hash},
                  {'pid': 2, 'image': str(target), 'sha256': self.exe_hash}]
        path = self.report('appearance.json', self.appearance(images))
        with self.assertRaises(ValueError) as caught:
            VER.check_appearance(path, self.exe, self.exe_hash, self.validator({'a': True}))
        self.assertIn('build tree', str(caught.exception))

    def test_appearance_other_extracted_folder_is_rejected(self):
        other = self.dir / 'elsewhere' / 'PTSR.exe'
        images = [{'pid': 1, 'image': str(other), 'sha256': self.exe_hash},
                  {'pid': 2, 'image': str(other), 'sha256': self.exe_hash}]
        path = self.report('appearance.json', self.appearance(images))
        with self.assertRaises(ValueError) as caught:
            VER.check_appearance(path, self.exe, self.exe_hash, self.validator({'a': True}))
        self.assertIn('did not run from the extracted EXE', str(caught.exception))

    def test_appearance_single_process_is_rejected(self):
        path = self.report('appearance.json', self.appearance(images=[
            {'pid': 1, 'image': str(self.exe.resolve()), 'sha256': self.exe_hash}]))
        with self.assertRaises(ValueError) as caught:
            VER.check_appearance(path, self.exe, self.exe_hash, self.validator({'a': True}))
        self.assertIn('both owned windows', str(caught.exception))

    def test_appearance_foreign_image_hash_is_rejected(self):
        images = [{'pid': 1, 'image': str(self.exe.resolve()), 'sha256': '0' * 64},
                  {'pid': 2, 'image': str(self.exe.resolve()), 'sha256': self.exe_hash}]
        path = self.report('appearance.json', self.appearance(images))
        with self.assertRaises(ValueError) as caught:
            VER.check_appearance(path, self.exe, self.exe_hash, self.validator({'a': True}))
        self.assertIn('different EXE', str(caught.exception))

    def test_appearance_false_flag_is_rejected(self):
        path = self.report('appearance.json', self.appearance())
        with self.assertRaises(ValueError) as caught:
            VER.check_appearance(path, self.exe, self.exe_hash, self.validator({'a': True, 'b': False}))
        self.assertIn('not a dict of true flags', str(caught.exception))

    def test_appearance_missing_validator_is_rejected(self):
        path = self.report('appearance.json', self.appearance())
        with self.assertRaises(ValueError) as caught:
            VER.check_appearance(path, self.exe, self.exe_hash, None)
        self.assertIn('lacks appearance_evidence', str(caught.exception))

    def test_interactive_passes_with_all_cases(self):
        gates = {'interactive_success': True, 'interactive_trust_declined': True}
        path = self.report('interactive.json', self.interactive())
        self.assertEqual(VER.check_interactive(path, self.exe_hash, self.validator(gates)), gates)

    def test_interactive_missing_case_is_rejected(self):
        checks = self.interactive()['checks']
        checks.pop('empty_prompt')
        path = self.report('interactive.json', self.interactive(checks))
        with self.assertRaises(ValueError) as caught:
            VER.check_interactive(path, self.exe_hash, self.validator({'a': True}))
        self.assertIn('scenarios incomplete', str(caught.exception))

    def test_interactive_report_of_another_exe_is_rejected(self):
        path = self.report('interactive.json', self.interactive(exe_hash='f' * 64))
        with self.assertRaises(ValueError) as caught:
            VER.check_interactive(path, self.exe_hash, self.validator({'a': True}))
        self.assertIn('another executable', str(caught.exception))

    def test_interactive_false_flag_is_rejected(self):
        path = self.report('interactive.json', self.interactive())
        with self.assertRaises(ValueError) as caught:
            VER.check_interactive(path, self.exe_hash, self.validator({'a': True, 'b': False}))
        self.assertIn('not a dict of true flags', str(caught.exception))

    @unittest.skipUnless(PARENT_APPEARANCE.is_file(), 'parent appearance report is absent')
    def test_parent_appearance_report_cannot_stand_for_the_unpacked_EXE(self):
        # The parent exercised its build tree; that report must never be reused as
        # proof for the extracted archive program.
        record = json.loads(json.dumps(json.loads(PARENT_APPEARANCE.read_text('utf-8'))))
        record['exe_sha256'] = self.exe_hash
        for image in record['running_images']:
            image['sha256'] = self.exe_hash
        path = self.report('parent.json', record)
        with self.assertRaises(ValueError) as caught:
            VER.check_appearance(path, self.exe, self.exe_hash, self.validator({'a': True}))
        self.assertIn('build tree', str(caught.exception))


class RevisionWiring(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.tool = {}
        for name in ('seed', 'rdp-seed', 'node', 'sdk', 'runtime', 'gcc', 'interactive-seed', 'ssh2'):
            path = self.dir / (name + '.bin')
            path.write_bytes(b'x')
            self.tool[name] = path
        self.archive = self.dir / 'a.zip'
        self.archive.write_bytes(b'synthetic archive placeholder')

    def tearDown(self):
        self.tmp.cleanup()

    def args(self, revision=None, **extra):
        argv = ['--archive', str(self.dir / 'a.zip'), '--work', str(self.dir / 'work'),
                '--evidence', str(self.dir / 'evidence'),
                '--expected-zip-sha256', 'a' * 64, '--expected-exe-sha256', 'b' * 64]
        if revision:
            argv += ['--expected-revision', revision]
        for name, path in extra.items():
            argv += ['--' + name.replace('_', '-'), str(path)]
        return VER.parser().parse_args(argv)

    def six(self):
        return {name.replace('-', '_'): path for name, path in self.tool.items() if name != 'interactive-seed' and name != 'ssh2'}

    def test_default_revision_is_r4(self):
        self.assertEqual(self.args().expected_revision, 'preview-r4')

    def test_desktop_preview_revision(self):
        for revision in ('desktop-preview.4', 'desktop-preview.4-dev',
                         'desktop-preview.5', 'desktop-preview.5-dev',
                         'desktop-preview.6', 'desktop-preview.6-dev',
                         'desktop-preview.7', 'desktop-preview.7-dev'):
            self.assertEqual(VER.revision_number(revision), 5)
            with self.assertRaises(SystemExit):
                VER.prepare(VER.parser(), self.args(revision=revision, **self.six()))
        for bad in ('desktop-preview.0', 'desktop-preview.04', 'desktop-preview.4x', 'desktop-preview4'):
            with self.assertRaises(ValueError):
                VER.revision_number(bad)

    def test_revision_numbers(self):
        self.assertEqual(VER.revision_number('preview-r4'), 4)
        self.assertEqual(VER.revision_number('preview-r10'), 10)
        for bad in ('preview-r0', 'preview-5', 'r5', ''):
            with self.assertRaises(ValueError):
                VER.revision_number(bad)

    def test_r4_full_mode_needs_only_previous_inputs(self):
        args = self.args(**self.six())
        parser = VER.parser()
        self.assertEqual(VER.prepare(parser, args), 4)

    def test_r5_requires_interactive_seed_and_ssh2(self):
        args = self.args(revision='preview-r5', **self.six())
        with self.assertRaises(SystemExit) as caught:
            VER.prepare(VER.parser(), args)
        self.assertEqual(caught.exception.code, 2)
        args = self.args(revision='preview-r5', **self.six(),
                         interactive_seed=self.tool['interactive-seed'], ssh2=self.tool['ssh2'])
        self.assertEqual(VER.prepare(VER.parser(), args), 5)
        self.assertTrue(args.interactive_seed.is_absolute() and args.ssh2.is_absolute())

    def test_r4_keeps_six_suites(self):
        args = self.args(**self.six())
        VER.prepare(VER.parser(), args)
        exe = self.dir / 'unpacked' / 'PTSR.exe'
        cases = VER.suites(args, exe, 4)
        self.assertEqual([name for name, _, _ in cases], ['rdp', 'main', 'term', 'ssh', 'telnet', 'formats'])
        for name, script, flags in cases:
            self.assertTrue((QA / script).is_file(), name)
            if name != 'formats':
                self.assertEqual(flags[:2], ['--exe', exe])
        formats = dict((name, flags) for name, _, flags in cases)['formats']
        self.assertEqual(formats[formats.index('--archive') + 1], args.archive)

    def test_r5_appends_appearance_and_interactive(self):
        args = self.args(revision='preview-r5', **self.six(),
                         interactive_seed=self.tool['interactive-seed'], ssh2=self.tool['ssh2'])
        VER.prepare(VER.parser(), args)
        exe = self.dir / 'unpacked' / 'PTSR.exe'
        cases = VER.suites(args, exe, 5)
        self.assertEqual([name for name, _, _ in cases],
                         ['rdp', 'main', 'term', 'ssh', 'telnet', 'formats', 'appearance', 'interactive'])
        scripts = {name: (script, flags) for name, script, flags in cases}
        self.assertTrue((QA / scripts['appearance'][0]).is_file())
        self.assertTrue((QA / scripts['interactive'][0]).is_file())
        appearance = scripts['appearance'][1]
        interactive = scripts['interactive'][1]
        self.assertEqual(appearance[appearance.index('--seed') + 1], args.seed)
        self.assertIn('--node', appearance)
        self.assertEqual(interactive[interactive.index('--seed') + 1], args.interactive_seed)
        self.assertEqual(interactive[interactive.index('--ssh2') + 1], args.ssh2)

    def test_r5_final_status_needs_all_eight_names(self):
        # The suites list is the single source of the r5 requirement.
        args = self.args(revision='preview-r5', **self.six(),
                         interactive_seed=self.tool['interactive-seed'], ssh2=self.tool['ssh2'])
        names = [name for name, _, _ in VER.suites(args, self.dir / 'PTSR.exe', 5)]
        self.assertEqual(len(set(names)), 8)


class WindowStream(unittest.TestCase):
    def setUp(self):
        # Import before patch.dict restores sys.modules: the timeout class
        # must be the same object in the helper and in this test.
        import queue
        self.empty = queue.Empty
        from unittest.mock import Mock, patch
        with patch.dict(sys.modules, {'PIL': Mock()}):
            self.window = load('ptsr_window_smoke', QA / 'windows-desktop-smoke.py').Window
        block = patch.object(subprocess, 'Popen', side_effect=AssertionError('unexpected process'))
        self.addCleanup(block.stop)
        block.start()

    def stream(self, answer, owned=(True, True, True)):
        from unittest.mock import Mock
        w = self.window.__new__(self.window)
        w.owned = Mock(side_effect=owned)
        proc = w._uia = Mock()
        proc.poll.return_value = None
        w._reader = Mock()
        w._replies = Mock()
        # An exception class in Mock.side_effect would be raised instead
        # of returned as a read-error marker.
        w._replies.get.return_value = answer
        return w, proc

    def test_eof_and_ownership(self):
        for reply, alive, reason in [(None, True, 'helper EOF;'),
                                     (None, False, 'EOF and lost target;'),
                                     (b'[]\n', False, 'lost owned UI target after reply;')]:
            with self.subTest(alive=alive, eof=reply is None):
                w, proc = self.stream(reply, (True, True, alive))
                with self.assertRaisesRegex(RuntimeError, reason):
                    w.command('list')
                self.assertEqual(w.owned.call_count, 3)
                self.assertIsNone(w._uia)
                proc.stdin.write.assert_called_once()
                proc.wait.assert_called_once()
        w, proc = self.stream(b'\xef\xbb\xbf[]\r\n')
        self.assertEqual(w.command('list'), [])
        self.assertIs(w._uia, proc)

    def test_before_send(self):
        for state, code, reason in [((False,), None, 'stale window'),
                                    ((True, False), None, 'target; operation not sent'),
                                    ((True,), 9, 'helper exited; operation not sent')]:
            w, proc = self.stream(None, state)
            proc.poll.return_value = code
            with self.assertRaisesRegex(RuntimeError, reason):
                w.command('click')
            proc.stdin.write.assert_not_called()
            w._replies.get.assert_not_called()

    def test_invalid_reply_retires_stream(self):
        import traceback
        for reply in (b'\xff\n', b'\xef\xbb\xbf{\n', b'null\n', b'{}\n',
                      b'{"qa_error":"synthetic-value"}\n', b'[]', OSError):
            w, proc = self.stream(reply)
            try:
                w.command('list')
            except RuntimeError as err:
                self.assertNotIn('synthetic-value', traceback.format_exc())
                self.assertIn('not retried', str(err))
            else:
                self.fail('accepted invalid reply')
            self.assertIsNone(w._uia)
            proc.stdin.write.assert_called_once()
            w._replies.get.assert_called_once_with(timeout=12)

    def test_acknowledgements(self):
        for action, key in [('click', 'invoked'), ('click', 'selected'), ('click', 'posted'),
                            ('click', 'toggled'), ('set_text', 'edited'), ('focus_masked_field', 'requested'),
                            ('focus_owned_window', 'requested'), ('focus_file_editor', 'requested')]:
            ack = {key: True}
            w, proc = self.stream(json.dumps(ack).encode() + b'\n')
            self.assertEqual(w.command(action), ack)
            self.assertIs(w._uia, proc)
        for invalid in (b'{}\n', b'{"invoked":1}\n', b'{"edited":true}\n', b'[]\n'):
            w, proc = self.stream(invalid)
            with self.assertRaisesRegex(RuntimeError, 'not retried'):
                w.command('click')
            self.assertIsNone(w._uia)

    def test_timeout_not_replayed(self):
        timeout = self.empty()
        w, proc = self.stream(None)
        w._replies.get.side_effect = timeout
        proc.wait.side_effect = OSError('synthetic cleanup')
        with self.assertRaisesRegex(RuntimeError, 'timeout; outcome unknown, not retried') as caught:
            w.command('click')
        self.assertIs(caught.exception.__cause__, timeout)
        self.assertIsNone(w._uia)
        proc.stdin.write.assert_called_once()
        w._reader.join.assert_called_once()


class PeerShutdown(unittest.TestCase):
    def child(self, *, code=0, ready=True, broken=False, timeout=False):
        import io
        from unittest.mock import Mock, patch
        # No GUI dependency, window, network or child process in this suite.
        with patch.dict(sys.modules, {'PIL': Mock()}):
            smoke = load('ptsr_peer_smoke', QA / 'windows-desktop-smoke.py')

        class Pipe(io.BytesIO):
            def close(self):
                super().close()
                if broken:
                    raise OSError(22, 'synthetic close error')

        proc = Mock(stdin=Pipe(), stdout=io.BytesIO(b'12345\nmarker\nblank\n' if ready else b''))
        proc.poll.return_value = None if ready else code
        proc.wait.side_effect = ([subprocess.TimeoutExpired('fixture', 3), code]
                                 if timeout else [code])
        proc.returncode = code
        with patch.object(smoke, 'checked_peer_env', return_value={}), \
                patch.object(subprocess, 'Popen', return_value=proc):
            peer = smoke.Peer('node', {}, QA)
        self.addCleanup(self.closed, peer)
        return peer

    def closed(self, peer):
        self.assertFalse(peer.reader.is_alive())
        self.assertTrue(peer.proc.stdin.closed and peer.proc.stdout.closed)
        self.assertTrue(peer.proc.wait.called)

    def test_clean_and_nonzero_exit(self):
        with self.child() as peer:
            self.assertEqual(peer.port, 12345)
        peer.proc.kill.assert_not_called()
        with self.assertRaisesRegex(RuntimeError, 'exit 17'):
            with self.child(code=17):
                pass
        with self.assertRaisesRegex(RuntimeError, 'did not stop cleanly'):
            with self.child(broken=True):
                pass

    def test_forced_even_if_reaped_with_zero(self):
        with self.assertRaisesRegex(RuntimeError, 'did not stop cleanly'):
            with self.child(timeout=True) as peer:
                pass
        peer.proc.kill.assert_called_once_with()
        self.assertEqual(peer.proc.wait.call_count, 2)

    def test_preserve_startup_and_body_errors(self):
        with self.assertRaisesRegex(RuntimeError, 'QA SSH server exited'):
            with self.child(code=1, ready=False, broken=True):
                self.fail('unexpected startup')
        failure = ValueError('synthetic status failure')
        with self.assertRaises(ValueError) as caught:
            with self.child(code=1, broken=True):
                raise failure
        self.assertIs(caught.exception, failure)


class PeerInstall(unittest.TestCase):
    def test_only_the_peer_gets_the_checked_packages(self):
        from unittest.mock import patch
        helper = load('ptsr_peer_env', QA / 'fixture/child_env.py')
        with tempfile.TemporaryDirectory() as td:
            home = Path(td).resolve()
            fixture = home / 'QA copy/fixture'
            helper.__file__ = str(fixture / 'child_env.py')
            modules = fixture / 'node_modules'
            env = {'HOME': str(home)}
            original = env.copy()
            with patch.object(helper.subprocess, 'run') as check:
                for name in ('ssh2', 'node-pty'):
                    with self.assertRaisesRegex(ValueError, name):
                        helper.checked_peer_env('node', env, home)
                    check.assert_not_called()
                    (modules / name).mkdir(parents=True)
                check.return_value = subprocess.CompletedProcess([], 1, b'')
                with self.assertRaisesRegex(ValueError, 'fixture check failed'):
                    helper.checked_peer_env('node', env, home)
                self.assertEqual(env, original)
                check.return_value = subprocess.CompletedProcess([], 0, b'SSH fixture: 7 local packages verified\n')
                peer = helper.checked_peer_env('node', env, home)
                self.assertEqual(peer, dict(original, PTSR_QA_SSH2=str(modules / 'ssh2'),
                                            PTSR_QA_NODE_PTY=str(modules / 'node-pty')))
                self.assertEqual(check.call_args.args[0], ['node', fixture / 'check-ssh.cjs'])
                self.assertEqual(check.call_args.kwargs['env'], peer)
                self.assertEqual(env, original)


class RealR4Archive(unittest.TestCase):
    """The delivered r4 ZIP must still pass its manifest-only replay."""

    def setUp(self):
        if not R4_RECORD.is_file():
            self.skipTest('preview-r4 delivery record is absent')
        record = json.loads(R4_RECORD.read_text('utf-8'))
        self.zip = Path(record['delivery_file'])
        if not self.zip.is_absolute():
            self.zip = (R4_RECORD.parent / self.zip).resolve()
        if not self.zip.is_file():
            self.skipTest('preview-r4 ZIP is absent')
        self.zip_hash = record['package']['archive_sha256']
        self.exe_hash = record['package']['exe_sha256']
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)

    def tearDown(self):
        if hasattr(self, 'tmp'):
            self.tmp.cleanup()

    def cli(self, *extra, revision=None, evidence=None):
        work = self.dir / 'work'
        out = self.dir / 'evidence' if evidence is None else evidence
        argv = [sys.executable, '-B', str(QA / 'verify-windows-preview-archive.py'),
                '--archive', str(self.zip), '--work', str(work), '--evidence', str(out),
                '--expected-zip-sha256', self.zip_hash, '--expected-exe-sha256', self.exe_hash, *extra]
        if revision:
            argv += ['--expected-revision', revision]
        return subprocess.run(argv, capture_output=True, text=True, timeout=300)

    def test_manifest_only_replay_of_the_delivered_r4_zip(self):
        proc = self.cli('--manifest-only')
        self.assertEqual(proc.returncode, 0, proc.stderr)
        report = json.loads((self.dir / 'evidence' / 'acceptance.json').read_text('utf-8'))
        self.assertEqual(report['status'], 'manifest-only-passed')
        self.assertNotEqual(report['status'], 'passed')
        self.assertEqual(report['suites'], {})
        self.assertEqual(report['package']['revision'], 'preview-r4')
        self.assertEqual(report['package']['archive_sha256'], self.zip_hash)
        self.assertEqual(report['package']['exe_sha256'], self.exe_hash)

    def test_r4_zip_cannot_be_passed_off_as_r5(self):
        proc = self.cli('--manifest-only', revision='preview-r5')
        self.assertNotEqual(proc.returncode, 0)
        report = json.loads((self.dir / 'evidence' / 'acceptance.json').read_text('utf-8'))
        self.assertEqual(report['status'], 'failed')
        self.assertIn('revision', report['reason'])
        self.assertEqual(report['suites'], {})

    def test_r4_full_mode_without_window_inputs_stops_before_any_gui(self):
        proc = self.cli()
        self.assertEqual(proc.returncode, 2)
        self.assertIn('--seed', proc.stderr)
        self.assertFalse((self.dir / 'evidence' / 'acceptance.json').exists())


if __name__ == '__main__':
    unittest.main(verbosity=2)