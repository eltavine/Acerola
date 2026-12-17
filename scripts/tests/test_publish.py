"""Exercise release gates without a token or any network side effects."""
import hashlib
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'ci'))
import publish


SHA = '12345678' * 5
RUN = dict(id=42, head_sha=SHA, event='push', created_at='2026-01-02T03:04:05Z')
TAG = 'nightly-20260102T030405Z-12345678-42'


class ReleaseTargetTests(unittest.TestCase):
    def test_timestamp_and_run_id_identify_one_run_across_retries(self):
        for attempt in (1, 2):
            target = publish.release_target('refs/heads/master', SHA, dict(RUN, run_attempt=attempt))
            self.assertEqual(target, (TAG, True))
        other = publish.release_target('refs/heads/master', SHA, dict(RUN, id=43))
        self.assertNotEqual(other[0], TAG)

    def test_version_tags_preserve_the_channel(self):
        for tag, beta in [('v1.2.3', False), ('v0.1.7-beta.1', True)]:
            self.assertEqual(publish.release_target('refs/tags/' + tag, SHA, RUN), (tag, beta))

    def test_wrong_commit_branch_or_event_cannot_publish(self):
        for ref, run in [('refs/heads/feature', RUN), ('refs/tags/v../nightly', RUN),
                         ('refs/heads/master', dict(RUN, head_sha='f' * 40)),
                         ('refs/heads/master', dict(RUN, event='pull_request'))]:
            with self.subTest(ref=ref), self.assertRaises(ValueError):
                publish.release_target(ref, SHA, run)


class ArtifactTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.incoming, self.out = root / 'incoming', root / 'checksums'
        self.out.mkdir()
        self.job = self.incoming / 'release-job'
        self.job.mkdir(parents=True)
        for name in publish.expected_files():
            (self.job / name).write_bytes(name.encode())
        self.sample = self.job / 'libamice-llvm20-windows-x86_64-opt.dll'

    def test_all_platforms_have_individual_and_combined_checksums(self):
        files, hashes = publish.collect(self.incoming, self.out)
        self.assertEqual(len(files), 79)
        lines = files['SHA256SUMS'].read_text().splitlines()
        self.assertEqual(len(lines), 39)
        for line in lines:
            digest, name = line.split('  ')
            self.assertEqual(digest, hashlib.sha256(files[name].read_bytes()).hexdigest())
            self.assertEqual(hashes[name], (files[name].stat().st_size, 'sha256:' + digest))
            self.assertEqual(files[name + '.sha256'].read_text(), line + '\n')

    def test_partial_matrix_fails_before_publication(self):
        self.sample.unlink()
        with self.assertRaisesRegex(ValueError, 'windows-x86_64-opt'):
            publish.collect(self.incoming, self.out)

    def test_empty_file_or_duplicate_from_another_job_is_rejected(self):
        other = self.incoming / 'release-other'
        other.mkdir()
        copy = other / self.sample.name
        copy.write_bytes(b'duplicate')
        with self.assertRaisesRegex(ValueError, 'Duplicate'):
            publish.collect(self.incoming, self.out)
        copy.unlink()
        self.sample.write_bytes(b'')
        with self.assertRaisesRegex(ValueError, 'Invalid'):
            publish.collect(self.incoming, self.out)


class PublicationTests(unittest.TestCase):
    def setUp(self):
        self.release = dict(id=9, draft=True, immutable=False, tag_name=TAG, target_commitish=SHA,
                            prerelease=True, html_url='release')
        self.remote = []
        self.asset = dict(name='plugin', state='uploaded', size=123, digest='sha256:abc')
        self.tag_sha = None
        self.writes = []
        self.make_immutable = True

    def api(self, path, method='GET', **fields):
        if method != 'GET':
            self.writes.append((method, path))
        if path.endswith('/releases'):
            self.assertTrue(fields['draft'] and fields['prerelease'])
            self.assertEqual(fields['target_commitish'], SHA)
        elif path.endswith('/assets?per_page=100'):
            return self.remote
        elif '/matching-refs/' in path:
            return [{'ref': 'refs/tags/' + TAG}] if self.tag_sha else []
        elif path.endswith('/git/refs'):
            self.tag_sha = fields['sha']
        elif '/commits/refs/tags/' in path:
            return {'sha': self.tag_sha}
        elif path.endswith('/releases/9'):
            if method == 'PATCH':
                self.assertEqual(fields, dict(draft=False, prerelease=True, make_latest='false'))
                self.assertEqual(self.remote, [self.asset])
                self.assertEqual(self.tag_sha, SHA)
                self.release.update(draft=False, immutable=self.make_immutable)
        else:
            self.fail(path)
        return self.release.copy()

    def publish(self, existing=None):
        def upload(command, check):
            self.assertTrue(check)
            self.assertEqual(command, ['gh', 'release', 'upload', TAG, '--repo', 'org/repo', 'path/plugin'])
            self.remote.append(self.asset)

        with patch.object(publish, 'api', self.api), patch.object(publish, 'lookup', return_value=existing), \
                patch.object(publish.subprocess, 'run', upload):
            publish.publish('org/repo', TAG, SHA, True, {'plugin': 'path/plugin'}, {'plugin': (123, 'sha256:abc')})

    def test_verified_draft_then_publish_and_read_only_retry(self):
        self.publish()
        self.assertFalse(self.release['draft'])
        self.assertEqual([verb for verb, _ in self.writes], ['POST', 'POST', 'PATCH'])
        self.writes.clear()
        self.publish(existing=9)
        self.assertEqual(self.writes, [])

    def test_corrupt_partial_or_extra_uploads_block_publication(self):
        for changes in [dict(state='starter'), dict(size=1), dict(digest=None), dict(name='unexpected')]:
            self.remote = [dict(self.asset, **changes)]
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.publish(existing=9)
        self.assertEqual(self.writes, [])

    def test_wrong_tag_is_never_moved(self):
        self.tag_sha = 'f' * 40
        self.remote = [self.asset]
        with self.assertRaisesRegex(ValueError, 'tested commit'):
            self.publish(existing=9)
        self.assertEqual(self.writes, [])

    def test_mutable_release_is_not_reported_as_success(self):
        self.make_immutable = False
        with self.assertRaisesRegex(RuntimeError, 'immutable'):
            self.publish()
