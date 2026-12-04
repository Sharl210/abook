"""Exercise the release CLI, not the internal search function."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile

binary = Path(sys.argv[1]).resolve()
with tempfile.TemporaryDirectory(prefix='abook-panel-search-') as tmp:
    root = Path(tmp) / 'isolated-library'

    def call(*args, body=None):
        result = subprocess.run([str(binary), *args, '--root', str(root), '--json'],
                                input=body, text=True, capture_output=True, check=True)
        return json.loads(result.stdout)

    call('memory', 'init')
    assert call('memory', 'panel-search', '--query', '真机装apk')['total'] == 0
    for plane, title, body, when in [
        ('rules', '真机装 APK 条款', 'sample', 'later'),
        ('long_term', 'Notes', '真机装 APK 正文', 'later'),
        ('episodic', 'Events', 'sample', '真机装 APK 时'),
        ('soul', '真机装 APK 原则', 'sample', 'later'),
        ('profile', 'Profile', '真机装 APK 正文', 'later'),
        ('explicit', 'Reminder', 'sample', '真机装 APK 时'),
    ]:
        call('memory', 'write', '--plane', plane, '--title', title,
             '--read-when', when, '--stdin', body=body)
    call('vault', 'put', 'fixture-apk', '--purpose', '真机装 APK 时使用', '--stdin', body='synthetic-secret-marker')
    unrelated = call('memory', 'write', '--plane', 'explicit', '--title', 'Unrelated APK', '--content', 'sample')
    page = call('memory', 'panel-search', '--query', '真机装ＡＰＫ', '--per-page', '4')
    rest = call('memory', 'panel-search', '--query', '真机装apk', '--per-page', '4', '--offset', '4')
    assert page['format'] == 'abook.memory.panel-search.v1'
    assert page['total'] == rest['total'] == 7, (page, rest)
    assert unrelated['id'] not in {row['id'] for row in page['items'] + rest['items']}
    assert page['items'][0]['plane'] == 'credentials'
    assert {row['plane'] for row in page['items'][1:]} == {'soul', 'profile', 'explicit'}
    assert {row['plane'] for row in rest['items']} == {'rules', 'long_term', 'episodic'}
    assert all(set(row) == {'title', 'id', 'preview', 'plane', 'kind'} for row in page['items'] + rest['items'])
    assert call('memory', 'panel-search', '--query', 'synthetic-secret-marker')['items'] == []
    vault = call('vault', 'search', '--stdin', body='synthetic-secret-marker')
    assert vault['format'] == 'abook.vault.search.v1' and vault['total'] == 1
    assert vault['items'][0]['ident'] == 'fixture-apk'
    assert vault['items'][0]['body'] == 'synthetic-secret-marker'
    matches = call('vault', 'search', '--stdin', '--metadata-only', body='synthetic-secret-marker')
    assert matches['total'] == 1 and matches['items'][0]['ident'] == 'fixture-apk'
    assert 'body' not in matches['items'][0] and 'synthetic-secret-marker' not in json.dumps(matches)
    legacy = call('vault', 'get', 'fixture-apk')
    assert json.loads('\n'.join(legacy['output']))['body'] == 'synthetic-secret-marker'
    assert call('memory', 'search', '--query', '真机装 APK')['total'] == 6
    by_plane = {row['plane']: row['id'] for row in page['items'] + rest['items']}
    assert call('memory', 'read', '--id', by_plane['long_term'])['content'] == '真机装 APK 正文'
    assert call('memory', 'read', '--id', by_plane['explicit'])['read_when'] == '真机装 APK 时'
    call('memory', 'delete', '--id', by_plane['explicit'], '--expect-revision', '1')
    after_delete = call('memory', 'panel-search', '--query', '真机装apk')
    assert after_delete['total'] == 6
    assert all(row['id'] != by_plane['explicit'] for row in after_delete['items'])
    unhealthy = call('memory', 'panel-search', '--query', 'does-not-exist')
    assert unhealthy['total'] == 0 and unhealthy['items'] == [] and unhealthy['vault_available']
    (root / 'vault').rename(root / 'saved-vault')
    (root / 'vault').write_text('not a directory')
    unavailable = call('memory', 'panel-search', '--query', '真机装apk')
    assert unavailable['vault_available'] is False and unavailable['total'] == 5
print('panel-search: checked all planes, metadata boundary, fresh writes and paging')
