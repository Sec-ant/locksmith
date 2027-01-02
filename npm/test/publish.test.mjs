import assert from 'node:assert/strict';
import { test } from 'node:test';
import { publishArtifacts, published, TransientLookupError } from '../scripts/publish.mjs';

const root = { name: 'es-locksmith', integrity: 'sha512-root' };
const platforms = ['linux', 'win32'].map(os => ({ name: `es-locksmith-${os}`, integrity: `sha512-${os}` }));
const release = { platforms, root, version: '0.6.1' };

function harness({ visible = [], delayed = 0, stuck = null, ambiguous = null, installError = null } = {}) {
  let time = 0;
  const present = new Set(visible);
  const uploads = [];
  const pending = new Map();
  let verified = false;
  return {
    uploads, present, get verified() { return verified; },
    operations: {
      now: () => time, sleep: async ms => { time += ms; }, timeout: 120, interval: 1, log() {},
      async inspect(pkg) {
        if (present.has(pkg.name)) return true;
        if (stuck === pkg.name || !pending.has(pkg.name)) return false;
        const count = pending.get(pkg.name);
        pending.set(pkg.name, count + 1);
        if (count === 0 && delayed > 1) throw new TransientLookupError('temporary registry error');
        if (count < delayed) return false;
        present.add(pkg.name);
        return true;
      },
      async publish(pkg) {
        if (pkg === root) assert.ok(platforms.every(p => present.has(p.name)), 'root published before platform visibility');
        uploads.push(pkg.name);
        pending.set(pkg.name, 0);
        if (pkg.name === ambiguous) throw new Error('ambiguous upload response');
      },
      async verifyInstall(artifacts) {
        assert.equal(artifacts, release);
        assert.ok(present.has(root.name));
        if (installError) throw installError;
        verified = true;
      },
    },
  };
}

test('polls all platforms and root through propagation and transient lookup errors', async () => {
  const h = harness({ delayed: 8 });
  await publishArtifacts(release, h.operations);
  assert.deepEqual(h.uploads, [...platforms.map(p => p.name), root.name]);
  assert.ok(h.verified);
});

test('resumes partial publication and verifies an already-published release', async () => {
  const h = harness({ visible: platforms.map(p => p.name), delayed: 3 });
  await publishArtifacts(release, h.operations);
  assert.deepEqual(h.uploads, [root.name]);
  assert.ok(h.verified);
  const rerun = harness({ visible: [...h.present] });
  await publishArtifacts(release, rerun.operations);
  assert.deepEqual(rerun.uploads, []);
  assert.ok(rerun.verified);
});

test('reconciles an ambiguous publish response without retrying the write', async () => {
  const h = harness({ delayed: 4, ambiguous: platforms[1].name });
  await publishArtifacts(release, h.operations);
  assert.deepEqual(h.uploads, [...platforms.map(p => p.name), root.name]);
  assert.ok(h.verified);
});

test('a held platform prevents the root upload and a held root prevents success', async () => {
  const platform = harness({ stuck: platforms[0].name });
  await assert.rejects(publishArtifacts(release, platform.operations), /Timed out waiting for es-locksmith-linux/);
  assert.ok(!platform.uploads.includes(root.name));
  assert.ok(!platform.verified);
  const heldRoot = harness({ stuck: root.name });
  await assert.rejects(publishArtifacts(release, heldRoot.operations), /Timed out waiting for es-locksmith@0.6.1/);
  assert.ok(!heldRoot.verified);
});

test('retries delayed install metadata without repeating any uploads', async () => {
  const h = harness();
  const verify = h.operations.verifyInstall;
  let attempts = 0;
  h.operations.verifyInstall = async artifacts => {
    if (++attempts < 3) throw new TransientLookupError('version not yet installable');
    await verify(artifacts);
  };
  await publishArtifacts(release, h.operations);
  assert.equal(attempts, 3);
  assert.ok(h.verified);
  assert.deepEqual(h.uploads, [...platforms.map(p => p.name), root.name]);
});

test('a persistent installation delay expires without retrying the write', async () => {
  const error = new TransientLookupError('stale index');
  const h = harness({ installError: error });
  h.operations.timeout = 5;
  h.operations.interval = 3;
  await assert.rejects(publishArtifacts(release, h.operations), cause =>
    cause.message.includes('Timed out') && cause.cause === error);
  assert.equal(h.operations.now(), 5);
  assert.deepEqual(h.uploads, [...platforms.map(p => p.name), root.name]);
  assert.ok(!h.verified);
});

test('a fresh installation is required for release success', async () => {
  const h = harness({ installError: new Error('platform loader failed') });
  await assert.rejects(publishArtifacts(release, h.operations), /platform loader failed/);
  assert.equal(h.operations.now(), 0);
  assert.deepEqual(h.uploads, [...platforms.map(p => p.name), root.name]);
  assert.ok(!h.verified);
});

test('registry visibility checks exact integrity and distinguishes missing, transient and fatal responses', async () => {
  const response = (status, body = {}) => async () => new Response(JSON.stringify(body), { status });
  assert.equal(await published(root, release.version, response(404)), false);
  assert.equal(await published(root, release.version, response(200, { dist: { integrity: root.integrity } })), true);
  for (const status of [429, 500, 503]) {
    await assert.rejects(published(root, release.version, response(status)), TransientLookupError);
  }
  await assert.rejects(published(root, release.version, async () => { throw new Error('connection reset'); }), TransientLookupError);
  await assert.rejects(published(root, release.version, async () => ({ status: 200, ok: true, json: async () => { throw new Error('body interrupted'); } })), TransientLookupError);
  await assert.rejects(published(root, release.version, response(401)), /returned 401/);
  await assert.rejects(published(root, release.version, response(200, { dist: { integrity: 'different' } })), /different contents/);
  const h = harness();
  h.operations.inspect = () => published(root, release.version, response(200, { dist: { integrity: 'different' } }));
  await assert.rejects(publishArtifacts(release, h.operations), /different contents/);
  assert.deepEqual(h.uploads, []);
});

test('a transient initial lookup never authorizes a write', async () => {
  const h = harness();
  const inspect = h.operations.inspect;
  let uncertain = true;
  h.operations.inspect = async pkg => {
    if (uncertain) {
      uncertain = false;
      assert.deepEqual(h.uploads, []);
      throw new TransientLookupError('unknown registry status');
    }
    return inspect(pkg);
  };
  await publishArtifacts(release, h.operations);
  assert.ok(h.verified);
});
