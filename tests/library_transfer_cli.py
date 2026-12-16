"""Exercise the public ZIP commands against isolated, real CLI libraries."""
from pathlib import Path
from zipfile import ZipFile
from hashlib import sha256
import json
import os
import stat
import subprocess
import sys
import tempfile
import warnings


binary = Path(sys.argv[1]).resolve()
planes = ('soul', 'rules', 'profile', 'explicit', 'long_term', 'episodic')

with tempfile.TemporaryDirectory(prefix='abook-library-transfer-') as tmp:
    base = Path(tmp)
    source, destination = base / 'source', base / 'destination'
    env = {**os.environ, 'HOME': tmp, 'USERPROFILE': tmp, 'ABOOK_ROOT': tmp}

    def run(root, *args, code=0):
        result = subprocess.run([str(binary), *args, '--root', str(root), '--json'],
                                capture_output=True, text=True, encoding='utf-8', env=env)
        assert result.returncode == code, (args, result.returncode, result.stdout, result.stderr)
        return json.loads(result.stdout)

    def plain(root, *args, code=0):
        """Commands that report in prose take no --json document."""
        result = subprocess.run([str(binary), *args, '--root', str(root)],
                                capture_output=True, text=True, encoding='utf-8', env=env)
        assert result.returncode == code, (args, result.returncode, result.stdout, result.stderr)
        return result.stdout

    def vault_json(root, *args, code=0):
        """`vault` reports through a one-entry output array, not a bare document."""
        wrapped = run(root, 'vault', *args, code=code)
        return json.loads(wrapped['output'][0])

    def put(root, plane, title, body):
        return run(root, 'memory', 'write', '--plane', plane, '--title', title, '--content', body)['id']

    def read(root, ident, code=0):
        return run(root, 'memory', 'read', '--id', ident, code=code)

    def tree(root):
        return {p.relative_to(root).as_posix(): p.read_bytes() if p.is_file() else None
                for p in root.rglob('*')}

    def attach(root, ident, contents):
        file = base / '附件.txt'
        file.write_bytes(contents)
        plain(root, 'attach', 'add', ident, str(file))

    run(source, 'memory', 'init')
    run(destination, 'memory', 'init')
    ids = {p: put(source, p, f'源 {p}', f'内容 {p}') for p in planes}
    same = put(destination, 'explicit', '源 explicit', '内容 explicit')
    distinct = put(destination, 'explicit', '源 explicit', '同标题但不同正文')
    only_target = put(destination, 'rules', '仅在目标', '不用导出这条')
    attach(source, ids['explicit'], b'same attachment bytes')
    attach(destination, same, b'same attachment bytes')
    distinct_attachment = put(destination, 'explicit', '源 explicit', '内容 explicit')
    attach(destination, distinct_attachment, b'different attachment')
    deleted = put(source, 'episodic', '已进入历史', '保留墓碑数据')
    run(source, 'memory', 'delete', '--id', deleted, '--expect-revision', '1')
    run(source, 'vault', 'put', 'fixture-main', '--purpose', 'only a synthetic test', '--body', 'synthetic-value')
    run(destination, 'vault', 'put', 'fixture-local', '--purpose', 'only a synthetic test', '--body', 'local-value')
    (source / 'archive' / 'empty').mkdir(parents=True)
    (source / '.index').mkdir()
    (source / '.index' / 'cache').write_bytes(b'not portable')
    (destination / 'abook.exe').write_bytes(b'local binary fixture; not an archive member')
    (destination / '.abook-manifest.json').write_text('local fixture', encoding='utf-8')

    path = base / 'memory.zip'
    origin_before = tree(source)
    exported = run(source, 'export', '--zip', str(path))
    assert exported['checksum'] == 'sha256' and exported['files'] > len(planes)
    assert tree(source) == origin_before
    if os.name == 'posix':
        assert stat.S_IMODE(path.stat().st_mode) == 0o600
    with ZipFile(path) as archive:
        assert archive.testzip() is None
        rows = [(i, archive.read(i)) for i in archive.infolist()]
    assert any(name.filename.endswith('archive/empty/') for name, _ in rows)
    vault_payloads = [data for name, data in rows if 'vault/' in name.filename and not name.is_dir()]
    assert vault_payloads and all(b'synthetic-value' not in data for data in vault_payloads)
    assert set(vault_payloads) == {data for path, data in origin_before.items() if path.startswith('vault/') and data is not None}
    assert not any('/.index/' in name.filename or name.filename.startswith('.index/') for name, _ in rows)
    untouched = path.read_bytes()
    run(source, 'export', '--zip', str(path), code=5)
    run(source, 'export', '--zip', str(source / 'self.zip'), code=5)
    assert path.read_bytes() == untouched
    run(destination, 'import', '--zip', str(path), code=2)
    run(destination, 'import', '--zip', str(path), '--mode', 'bad', code=2)
    initial_target = tree(destination)

    def forge(name, change):
        target = base / f'{name}.zip'
        with warnings.catch_warnings():
            warnings.simplefilter('ignore', UserWarning)
            with ZipFile(target, 'w') as archive:
                for entry, data in change(rows):
                    archive.writestr(entry, data)
        result = run(destination, 'import', '--zip', str(target), '--mode', 'replace', code=5)
        assert result['ok'] is False
        assert tree(destination) == initial_target, name

    record_i = next(i for i, (entry, _) in enumerate(rows) if entry.filename.endswith(f'{ids["rules"]}.json'))
    record, data = rows[record_i]
    forge('tampered', lambda all_rows: all_rows[:record_i] + [(record, data.replace(b'rules', b'rUles'))] + all_rows[record_i + 1:])
    forge('missing', lambda all_rows: all_rows[:record_i] + all_rows[record_i + 1:])
    forge('duplicate', lambda all_rows: all_rows + [(record, data)])
    forge('extra', lambda all_rows: all_rows + [('extra.txt', b'extra')])
    forge('escape', lambda all_rows: all_rows + [('../escaped', b'must not be written')])
    assert not (base / 'escaped').exists()

    merged = run(destination, 'import', '--zip', str(path), '--mode', 'merge')
    assert merged['changed'] and merged['verified'] and merged['deduplicated_records'] >= 1, merged
    assert tree(Path(merged['backup'])) == initial_target
    assert read(destination, ids['explicit'])['id'] == same
    assert read(destination, distinct)['content'] == '同标题但不同正文'
    assert read(destination, distinct_attachment)['id'] == distinct_attachment
    assert read(destination, only_target)['content'] == '不用导出这条'
    for plane, ident in ids.items():
        assert read(destination, ident)['plane'] == plane
    assert read(destination, deleted)['status'] == 'deleted'
    assert (destination / 'archive' / 'empty').is_dir()
    vault_ids = {entry['ident'] for entry in vault_json(destination, 'ls')}
    assert {'fixture-local', 'fixture-main'} <= vault_ids
    assert vault_json(destination, 'get', 'fixture-main')['body'] == 'synthetic-value'
    merged_tree = tree(destination)
    again = run(destination, 'import', '--zip', str(path), '--mode', 'merge')
    assert not again['changed'] and again['backup'] is None and tree(destination) == merged_tree

    conflict_root = base / 'conflict'
    run(conflict_root, 'import', '--zip', str(path), '--mode', 'replace')
    run(conflict_root, 'memory', 'update', '--id', ids['rules'], '--title', '改成不同标题', '--expect-revision', '1')
    conflict_zip = base / 'conflict.zip'
    run(conflict_root, 'export', '--zip', str(conflict_zip))
    run(destination, 'import', '--zip', str(conflict_zip), '--mode', 'merge', code=5)
    assert tree(destination) == merged_tree

    replaced = run(destination, 'import', '--zip', str(path), '--mode', 'replace')
    assert replaced['verified'] and replaced['mode'] == 'replace'
    assert tree(Path(replaced['backup'])) == merged_tree
    assert read(destination, ids['explicit'])['id'] == ids['explicit']
    assert read(destination, deleted)['status'] == 'deleted'
    read(destination, only_target, code=3)
    assert (destination / 'abook.exe').read_bytes() == initial_target['abook.exe']
    assert (destination / '.abook-manifest.json').read_bytes() == initial_target['.abook-manifest.json']
    assert not (destination / '.index').exists()
    assert not any('fixture-local' == e['ident'] for e in vault_json(destination, 'ls'))

    # Recreate the durable state left between the two root renames. The
    # next CLI writer must restore that tree, not initialize an empty library.
    if os.name == 'posix':
        root_before = tree(destination)
        abandoned = base / '.abook-import-stage-0-abcd-0'
        abandoned.mkdir(mode=0o700)
        previous = abandoned / 'previous-library'
        prefix = sha256(str(destination.resolve()).encode()).hexdigest()[:16]
        marker = base / f'.abook-import-{prefix}.pending'
        marker.write_text(abandoned.name, encoding='utf-8')
        destination.rename(previous)
        run(destination, 'memory', 'init')
        assert tree(destination) == root_before and not marker.exists() and not previous.exists()

    journal = destination / '.txn.journal.ndjson'
    journal.write_text(json.dumps(dict(transaction='synthetic', revision=0, token='pt1-example',
                                       phase='APPLYING', index=-1, path='', stage='', before_stage='',
                                       before_hash='', after_hash='')) + '\n', encoding='utf-8')
    snapshot = tree(destination)
    blocked_zip = base / 'blocked.zip'
    assert run(destination, 'export', '--zip', str(blocked_zip), code=4)['error']['tag'] == 'BLOCKED'
    assert run(destination, 'import', '--zip', str(path), '--mode', 'replace', code=4)['error']['tag'] == 'BLOCKED'
    assert tree(destination) == snapshot and not blocked_zip.exists()

print('library ZIP: six planes, tombstones, attachment contents, vault, merge, replacement, checksum failures')
