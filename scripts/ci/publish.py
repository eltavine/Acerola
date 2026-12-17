"""Publish only a complete, verified set of artifacts from one CI run."""
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from pathlib import Path


def expected_files():
    names = set()
    for major in range(18, 24):
        for os_name, extension in [('linux', 'so'), ('macos', 'dylib')]:
            for arch in ['x86_64', 'arm64']:
                names.add(f'libamice-llvm{major}-{os_name}-{arch}.{extension}')
        if major <= 20:
            names.add(f'libamice-llvm{major}-windows-x86_64-opt.dll')
    for ndk in ['r27d', 'r28c', 'r29', 'r30']:
        names.add(f'libamice-android-ndk-{ndk}-linux-x86_64.so')
        names.add(f'libamice-android-ndk-{ndk}-macos-arm64.dylib')
        if ndk in ('r29', 'r30'):
            for host in ['linux', 'darwin']:
                names.add(f'amice-android-ndk-{ndk}-{host}-x86_64.tar.gz')
    return names


def collect(directory, checksums):
    # Keep the per-artifact directories until duplicate filenames are ruled out.
    files = {}
    for folder in directory.iterdir():
        if folder.is_symlink() or not folder.is_dir() or not folder.name.startswith('release-'):
            raise ValueError(f'Unexpected artifact: {folder}')
        for path in folder.iterdir():
            if path.is_symlink() or not path.is_file() or not 0 < path.stat().st_size < 2**31:
                raise ValueError(f'Invalid release file: {path}')
            if path.name in files:
                raise ValueError(f'Duplicate release file: {path.name}')
            files[path.name] = path
    differences = expected_files().symmetric_difference(files)
    if differences:
        raise ValueError(f'Missing or unexpected release files: {sorted(differences)}')

    def digest(path):
        with path.open('rb') as stream:
            return hashlib.file_digest(stream, 'sha256').hexdigest()

    hashes = {name: digest(files[name]) for name in sorted(files)}
    manifest = checksums / 'SHA256SUMS'
    with manifest.open('w', encoding='ascii') as out:
        for name, checksum in hashes.items():
            line = f'{checksum}  {name}\n'
            out.write(line)
            sidecar = checksums / (name + '.sha256')
            sidecar.write_text(line, encoding='ascii')
            files[sidecar.name] = sidecar
    files[manifest.name] = manifest
    hashes.update({f.name: digest(f) for f in checksums.iterdir()})
    return files, {key: (file.stat().st_size, 'sha256:' + hashes[key]) for key, file in files.items()}


def release_target(ref, sha, run):
    if not re.fullmatch('[0-9a-f]{40}', sha) or run['head_sha'] != sha:
        raise ValueError('The workflow and checkout commits differ')
    if run['event'] not in ('push', 'workflow_dispatch'):
        raise ValueError('Not a publishing event')
    if ref == 'refs/heads/master':
        # created_at and run ID are stable on retry, unlike the runner clock.
        instant = datetime.strptime(run['created_at'], '%Y-%m-%dT%H:%M:%SZ').replace(tzinfo=timezone.utc)
        return f"nightly-{instant:%Y%m%dT%H%M%SZ}-{sha[:8]}-{int(run['id'])}", True
    if not re.fullmatch(r'refs/tags/v\d+\.\d+\.\d+(?:-[a-zA-Z0-9.-]+)?', ref):
        raise ValueError('Expected master or a version tag')
    tag = ref.removeprefix('refs/tags/')
    return tag, '-' in tag


def api(endpoint, method='GET', **fields):
    command = ['gh', 'api', '--method', method, endpoint]
    if fields:
        command.extend(['--input', '-'])
    output = subprocess.check_output(command, input=json.dumps(fields).encode() if fields else None)
    return json.loads(output)


def lookup(repo, tag):
    # REST's by-tag endpoint omits unpublished drafts. Resolve both by tag,
    # never by the latest release or by the current branch head.
    owner, name = repo.split('/')
    query = '''query($owner:String!, $name:String!, $tag:String!) {
      repository(owner:$owner, name:$name) { release(tagName:$tag) { databaseId } }
    }'''
    result = api('graphql', 'POST', query=query, variables=dict(owner=owner, name=name, tag=tag))
    if result.get('errors'):
        raise RuntimeError(result['errors'])
    release = result['data']['repository']['release']
    return release['databaseId'] if release else None


def check_assets(assets, expected, *, partial=False):
    seen = set()
    for item in assets:
        name = item['name']
        if (name in seen or item['state'] != 'uploaded' or
                expected.get(name) != (item['size'], item.get('digest'))):
            raise ValueError(f'Unexpected or corrupt remote asset: {name}')
        seen.add(name)
    missing = expected.keys() - seen
    if missing and not partial:
        raise ValueError(f'Missing remote assets: {sorted(missing)}')
    return sorted(missing)


def publish(repo, tag, sha, prerelease, files, expected):
    base = f'repos/{repo}'
    releases = f'{base}/releases'
    release_id = lookup(repo, tag)
    if release_id is None:
        draft = api(releases, 'POST', tag_name=tag, name=tag, target_commitish=sha,
                    draft=True, prerelease=prerelease, body=f'Built from `{sha}`. Verify downloads with `SHA256SUMS`.')
        release_id = draft['id']
    endpoint = f'{releases}/{int(release_id)}'

    def verify_tag():
        # The commits endpoint peels annotated version tags as well as lightweight tags.
        if api(f'{base}/commits/refs/tags/{tag}')['sha'] != sha:
            raise ValueError('Release tag does not point to the tested commit')

    def verify_release():
        release = api(endpoint)
        if (release['tag_name'] != tag or release['target_commitish'] != sha or
                release['prerelease'] is not prerelease):
            raise ValueError('Release identity mismatch')
        return release

    def assets():
        # 39 binaries/bundles, 39 sidecars and SHA256SUMS fit on one page.
        return api(f'{endpoint}/assets?per_page=100')

    if verify_release()['draft']:
        missing = check_assets(assets(), expected, partial=True)
        if missing:
            subprocess.run(['gh', 'release', 'upload', tag, '--repo', repo,
                            *(str(files[name]) for name in missing)], check=True)
        check_assets(assets(), expected)
        if tag.startswith('nightly-'):
            # A draft need not have a tag yet. Never force-update an existing ref.
            refs = api(f'{base}/git/matching-refs/tags/{tag}')
            if not any(ref['ref'] == f'refs/tags/{tag}' for ref in refs):
                api(f'{base}/git/refs', 'POST', ref=f'refs/tags/{tag}', sha=sha)
        verify_tag()
        if not verify_release()['draft']:
            raise ValueError('Draft was published by another writer')
        api(endpoint, 'PATCH', draft=False, prerelease=prerelease, make_latest='false' if prerelease else 'true')

    published = verify_release()
    if published['draft'] or published.get('immutable') is not True:
        raise RuntimeError('Expected an immutable published release. Check repository release settings.')
    verify_tag()
    check_assets(assets(), expected)
    print(published['html_url'])


def main(directory):
    repo, sha = os.environ['GITHUB_REPOSITORY'], os.environ['GITHUB_SHA']
    run_id = int(os.environ['GITHUB_RUN_ID'])
    run = api(f'repos/{repo}/actions/runs/{run_id}')
    tag, prerelease = release_target(os.environ['GITHUB_REF'], sha, run)
    with tempfile.TemporaryDirectory() as tmp:
        files, expected = collect(directory, Path(tmp))
        publish(repo, tag, sha, prerelease, files, expected)


if __name__ == '__main__':
    main(Path(sys.argv[1]))
