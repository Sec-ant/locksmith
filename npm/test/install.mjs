// Install by name against a temporary registry serving exactly the packed release files.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { createServer } from 'node:http';
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { basename, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { once } from 'node:events';
import { publishArtifacts, verifyRegistryInstall } from '../scripts/publish.mjs';

const [manager = 'npm'] = process.argv.slice(2);
process.chdir(fileURLToPath(new URL('../../', import.meta.url)));
const dir = resolve('target/npm');
const fixtures = resolve('crates/locksmith/tests/fixtures');
const consumer = mkdtempSync(join(tmpdir(), 'locksmith-npm-'));
const packages = new Map();
for (const part of ['root', 'native']) {
  const pkg = JSON.parse(readFileSync(join(dir, part, 'package.json'), 'utf8'));
  const file = pkg.name + '-' + pkg.version + '.tgz';
  const tar = readFileSync(join(dir, file));
  packages.set(pkg.name, { pkg, file, tar, integrity: 'sha512-' + createHash('sha512').update(tar).digest('base64') });
}
const root = packages.get('es-locksmith').pkg;
let stale;
const server = createServer((request, response) => {
  const name = request.url.slice(1).split('/')[0];
  const entry = packages.get(name);
  if (!entry) {
    response.writeHead(404).end('{}');
  } else if (request.url.endsWith('/' + entry.file)) {
    response.end(entry.tar);
  } else {
    response.setHeader('Content-Type', 'application/json');
    if (name === stale) {
      response.end(JSON.stringify({ name, 'dist-tags': { latest: '0.0.0' }, versions: { '0.0.0': { name, version: '0.0.0' } } }));
      return;
    }
    const dist = { integrity: entry.integrity, tarball: `${registry}/${name}/-/${entry.file}` };
    response.end(JSON.stringify({ name, 'dist-tags': { latest: root.version }, versions: {
      [root.version]: { ...entry.pkg, dist },
    } }));
  }
});
server.listen(0, '127.0.0.1');
await once(server, 'listening');
const registry = 'http://127.0.0.1:' + server.address().port;
async function run(command, args) {
  const child = spawn(command, args, {
    cwd: consumer, stdio: 'inherit',
    env: { ...process.env, npm_config_registry: registry, npm_config_cache: join(consumer, 'cache'),
      LOCKSMITH_VERSION: root.version, LOCKSMITH_FIXTURES: fixtures },
  });
  const [code] = await once(child, 'close');
  if (code !== 0) throw new Error(`${basename(command)} exited with ${code}`);
}
try {
  // Exercise the very same smoke check used after a real publication,
  // against the exact packaged entry point and matching native tarball.
  if (manager === 'npm' && process.platform === 'linux' && process.arch === 'x64') {
    const [entry, native] = [...packages.values()].map(({ pkg, integrity }) => ({ name: pkg.name, integrity }));
    const release = { root: entry, platforms: [native], version: root.version };
    // The version endpoint is ready before the two installation indexes.
    // Hold each stale response for a whole attempt, including npm's own retries.
    const indexes = [entry.name, native.name, undefined];
    await publishArtifacts(release, {
      inspect: async () => true,
      publish: () => assert.fail('already uploaded'),
      verifyInstall: artifacts => {
        assert.ok(indexes.length, 'unexpected install retry');
        stale = indexes.shift();
        return verifyRegistryInstall(artifacts, registry);
      },
      interval: 1, timeout: 30_000,
    });
    assert.equal(indexes.length, 0);
    await assert.rejects(verifyRegistryInstall({
      ...release, platforms: [{ ...native, integrity: entry.integrity }],
    }, registry), /unexpected artifact/);
  }
  writeFileSync(join(consumer, '.npmrc'), `registry=${registry}/\n`);
  writeFileSync(join(consumer, 'pnpm-workspace.yaml'), `registry: "${registry}/"\nminimumReleaseAge: 0\n`);
  copyFileSync('npm/test/consumer.mjs', join(consumer, 'consumer.mjs'));
  writeFileSync(join(consumer, 'package.json'), JSON.stringify({ private: true, dependencies: { 'es-locksmith': root.version } }));
  if (manager === 'npm') {
    await run(process.execPath, [process.env.npm_execpath, 'install', '--ignore-scripts', '--no-audit', '--no-fund']);
  } else if (manager === 'pnpm') {
    await run('pnpm', ['install', '--ignore-scripts', '--store-dir', join(consumer, 'store')]);
  } else throw new Error(`Unknown package manager ${manager}`);
  await run(process.execPath, ['consumer.mjs']);
  if (process.env.LOCKSMITH_TSC) {
    for (const extension of ['mts', 'cts']) {
      copyFileSync('npm/test/types.ts', join(consumer, 'consumer.' + extension));
    }
    await run(process.execPath, [process.env.LOCKSMITH_TSC, '--noEmit', '--strict',
      '--module', 'NodeNext', '--target', 'es2022', 'consumer.mts', 'consumer.cts']);
  }
} finally {
  server.closeAllConnections();
  server.close();
  rmSync(consumer, { recursive: true, force: true });
}
