"""Regression for real CLI edits on non-canonical JSON and legacy numbering."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


with tempfile.TemporaryDirectory(prefix='abook-record-edit-') as tmp:
    base = Path(tmp)
    source = Path(sys.argv[1]).resolve()
    (base / 'bin').mkdir()
    binary = base / 'bin' / source.name
    shutil.copy2(source, binary)
    root = base / 'modern'
    env = {**os.environ, 'HOME': tmp, 'USERPROFILE': tmp, 'ABOOK_ROOT': tmp}

    def run(*args, root=root, json_output=True, code=0, stdin=None):
        cmd = [str(binary), *args, '--root', str(root)]
        if json_output:
            cmd.append('--json')
        p = subprocess.run(cmd, input=stdin, capture_output=True, text=True, cwd=tmp, env=env)
        assert p.returncode == code, (args, p.returncode, p.stdout, p.stderr)
        return json.loads(p.stdout) if json_output else p.stdout

    def error(tag, *args, code=5, **kw):
        result = run(*args, code=code, **kw)
        assert result['ok'] is False and result['error']['tag'] == tag, result
        return result['error']['message']

    run('memory', 'init')

    def write(title, body):
        return run('memory', 'write', '--plane', 'explicit', '--title', title, '--content', body)['id']

    def path(id_):
        return root / 'planes/explicit/records' / f'{id_}.json'

    def read(id_):
        return run('memory', 'read', '--id', id_)

    def reformat(id_, *, whitespace=False):
        p = path(id_)
        original = json.loads(p.read_text(encoding='utf-8'))
        reversed_record = dict(reversed(list(original.items())))
        assert list(original) == sorted(original) and list(original) != list(reversed_record)
        encoded = json.dumps(reversed_record, ensure_ascii=False, separators=(',', ':'), indent=2 if whitespace else None)
        p.write_bytes((encoded + ('\n' if whitespace else '')).encode('utf-8'))
        assert read(id_) == original

    first = write('主记录', '原正文 alpha')
    source1 = write('来源一', '来源一 beta')
    source2 = write('来源二', '来源二 gamma')

    def merge(source_id, revision):
        result = run('memory', 'merge', '--id', first, '--into', source_id, '--expect-revision', str(revision), '--expect-into-revision', '1')
        assert result['id'] == first and result['merged'] == source_id
        record = read(source_id)
        assert record['status'] == 'deleted' and record['merged_into'] == first
        for file in (path(first), path(source_id)):
            keys = list(json.loads(file.read_bytes()))
            assert keys == sorted(keys), (file.name, keys)

    merge(source1, 1)
    # Change only key order: the old release rejects this very same CLI call.
    reformat(first)
    assert run('update', first, '--expect-revision', '2', '--title', '合并后')['revision'] == 3
    reformat(first, whitespace=True)
    reformat(source2)
    merge(source2, 3)
    current = read(first)
    assert current['merged_from'] == [source1, source2]
    assert current['legacy_ids'] == [source1, source2]
    assert current['content'] == '原正文 alpha\n\n---\n\n来源一 beta\n\n---\n\n来源二 gamma'
    assert [item['id'] for item in run('memory', 'search', '--query', 'gamma')['items']] == [first]
    reformat(first)
    assert run('set', first, 'READ_WHEN', '开工时', '--expect-revision', '4')['read_when'] == '开工时'
    assert run('append', first, '--stdin', '--expect-revision', '5', stdin='新增正文\n')['content'].endswith('\n新增正文')
    assert run('patch', first, '--field', 'READ_WHEN', '--old', '开工', '--new', '测试', '--expect-revision', '6')['read_when'] == '测试时'
    assert '原正文 delta' in run('memory', 'patch', first, '--old', 'alpha', '--new', 'delta', '--expect-revision', '7')['content']
    before = path(first).read_bytes()
    assert 'revision 冲突' in error('INTEGRITY', 'append', first, '--text', 'stale', '--expect-revision', '7')
    assert '未找到要替换的文本' in error('NOT_FOUND', 'patch', first, '--old', 'not present', '--expect-revision', '8', code=3)
    assert path(first).read_bytes() == before

    for command in ('update', 'edit', 'set', 'append', 'patch'):
        desc = run('describe', command)
        assert '--expect-revision' in desc['params'] and desc['command'] == command
        assert not any(flag in desc['params'] for flag in ('--dry-run', '--approve', '--if-version'))
    for flag in ('--dry-run', '--approve', '--if-version=old'):
        assert 'update 不接受' in error('USAGE', 'update', first, flag, code=2)

    # A deleted merge source remains updatable and restorable by its actual path.
    reformat(source1, whitespace=True)
    assert run('memory', 'update', '--id', source1, '--title', '订正来源一', '--expect-revision', '2')['merged_into'] == first
    restored = run('memory', 'restore', '--id', source1, '--expect-revision', '3')
    assert restored['status'] == 'active'

    for args in (('num',), ('num', first), ('num', '--of', first)):
        before = {p.relative_to(root): p.read_bytes() for p in root.rglob('*') if p.is_file()}
        assert 'memory list' in error('USAGE', *args, code=2)
        assert {p.relative_to(root): p.read_bytes() for p in root.rglob('*') if p.is_file()} == before
    assert not (root / '.numbers').exists()
    assert read(first)['revision'] == 8
    write('num 后仍能写入', '可写')

    legacy = base / 'legacy'
    folder = legacy / 'canonical/records'
    folder.mkdir(parents=True)
    (folder / 'C-fixture.md').write_text('legacy fixture', encoding='utf-8')
    assert run('num', '--of', 'C1', root=legacy)['value'] == 'C-fixture'
    assert 'C1\tC-fixture' in run('num', root=legacy, json_output=False)
    assert (legacy / '.numbers').is_file()
    assert 'if-version' in run('describe', 'update', root=legacy)['params']

print('record edit: non-canonical JSON, merge provenance, revision guards and numbering OK')
