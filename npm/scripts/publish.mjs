// Publish the tested tarballs, with the entry package last. A rerun may find
// packages already published by this release, including after a partial failure.
import { execFile, execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';
import { promisify } from 'node:util';

const exec = promisify(execFile);
const registry = 'https://registry.npmjs.org';
// Registry scanning typically takes five minutes and can exceed fifteen.
// A bounded wait is resumable; it must not bypass a registry hold.
const visibilityTimeout = 20 * 60 * 1000;
const pollInterval = 10_000;

export class TransientLookupError extends Error {}

export async function published(pkg, version, lookup = fetch) {
  let response;
  try {
    response = await lookup(`${registry}/${encodeURIComponent(pkg.name)}/${version}`, {
      signal: AbortSignal.timeout(30_000),
      cache: 'no-store',
      headers: { 'cache-control': 'no-cache' },
    });
  } catch (cause) {
    throw new TransientLookupError(`npm lookup for ${pkg.name} failed`, { cause });
  }
  if (response.status === 404) return false;
  if (response.status === 429 || response.status >= 500) {
    throw new TransientLookupError(`npm lookup for ${pkg.name} returned ${response.status}`);
  }
  if (!response.ok) throw new Error(`npm lookup for ${pkg.name} returned ${response.status}`);
  let metadata;
  try {
    metadata = await response.json();
  } catch (cause) {
    throw new TransientLookupError(`npm metadata for ${pkg.name} could not be read`, { cause });
  }
  if (metadata?.dist?.integrity !== pkg.integrity) {
    throw new Error(`${pkg.name}@${version} is already published with different contents`);
  }
  return true;
}

// The injected operations allow the publication ordering and failure behavior
// to be tested without making any registry writes.
export async function publishArtifacts(release, {
  inspect, publish, verifyInstall, now = () => performance.now(), sleep = delay,
  timeout = visibilityTimeout, interval = pollInterval, log = console.log,
}) {
  const { platforms, root, version } = release;

  async function waitFor(pkg, { allowMissing = false, onVisible } = {}) {
    const deadline = now() + timeout;
    let lastMessage;
    for (;;) {
      let cause;
      try {
        if (await inspect(pkg)) {
          await onVisible?.();
          return true;
        }
        if (allowMissing) return false;
      } catch (error) {
        if (!(error instanceof TransientLookupError)) throw error;
        cause = error;
      }
      const remaining = deadline - now();
      if (remaining <= 0) {
        throw new Error(`Timed out waiting for ${pkg.name}@${version} to become visible`, { cause });
      }
      const message = cause?.message ?? `exact registry metadata for ${pkg.name}@${version}`;
      if (lastMessage !== message) {
        log(`Waiting for ${message}`);
        lastMessage = message;
      }
      await sleep(Math.min(interval, remaining));
    }
  }

  async function ensureUploaded(pkg) {
    if (await waitFor(pkg, { allowMissing: true })) return;
    try {
      await publish(pkg);
    } catch (cause) {
      // A failed CLI response may follow an accepted upload (or a previous
      // attempt whose metadata was still hidden). Never retry the write;
      // reconcile only by matching the exact artifact's registry integrity.
      try {
        await waitFor(pkg);
      } catch (error) {
        throw new AggregateError([cause, error], `Publication of ${pkg.name}@${version} could not be verified`);
      }
    }
  }

  for (const pkg of platforms) await ensureUploaded(pkg);
  await Promise.all(platforms.map(pkg => waitFor(pkg)));
  await ensureUploaded(root);
  // Registry version records and the index npm install reads can propagate
  // separately. Keep fresh installs within the root visibility deadline.
  await waitFor(root, { onVisible: () => verifyInstall(release) });
  log(`Verified fresh registry installation of ${root.name}@${version}`);
}

export async function verifyRegistryInstall({ root, platforms, version }, registryUrl = registry) {
  const dir = mkdtempSync(join(tmpdir(), 'locksmith-release-'));
  try {
    writeFileSync(join(dir, 'package.json'), JSON.stringify({ private: true, dependencies: { [root.name]: version } }));
    const args = [
      'install', '--json', '--package-lock=true', '--lockfile-version=3', '--ignore-scripts',
      '--no-audit', '--no-fund', '--include=optional', '--prefer-online',
      `--registry=${registryUrl}`, '--cache', join(dir, 'cache'),
    ];
    const npm = process.env.npm_execpath;
    try {
      await exec(npm ? process.execPath : 'npm', npm ? [npm, ...args] : args, { cwd: dir, timeout: 180_000 });
    } catch (cause) {
      let error;
      try {
        error = JSON.parse(cause.stdout).error;
      } catch {
        throw cause;
      }
      // This isolated project requests just the pinned release. Use npm's
      // structured error code so the retry does not depend on its wording.
      if (error?.code !== 'ETARGET') throw cause;
      throw new TransientLookupError(`npm install to resolve ${root.name}@${version}`, { cause });
    }

    // npm can silently omit an optional dependency whose version is missing
    // from the index. A fresh lock records even the non-host platform packages.
    const { packages } = JSON.parse(readFileSync(join(dir, 'package-lock.json'), 'utf8'));
    let missing;
    for (const { name, integrity } of [root, ...platforms]) {
      const locked = packages[`node_modules/${name}`];
      if (!locked && name !== root.name) {
        missing ??= name;
      } else if (locked?.version !== version || locked.integrity !== integrity) {
        throw new Error(`npm install resolved an unexpected artifact for ${name}@${version}`);
      }
    }
    if (missing) throw new TransientLookupError(`npm install to resolve ${missing}@${version}`);

    const installed = join(dir, 'node_modules', root.name);
    const manifest = JSON.parse(readFileSync(join(installed, 'package.json'), 'utf8'));
    if (manifest.version !== version) throw new Error(`Installed unexpected root version ${manifest.version}`);
    const cliVersion = execFileSync(process.execPath, [join(installed, 'cli.cjs'), '--version'], { encoding: 'utf8' }).trim();
    if (cliVersion !== `locksmith ${version}`) throw new Error(`Installed unexpected CLI version ${cliVersion}`);
    const require = createRequire(join(dir, 'package.json'));
    await require(root.name).validate("lockfileVersion: '9.0'\nimporters: {'.': {}}\n");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
}

async function main() {
  const [dir, tag] = process.argv.slice(2);
  const { name, version } = JSON.parse(readFileSync('npm/package.json', 'utf8'));
  if (tag !== 'v' + version) throw new Error(`Release tag ${tag} does not match npm version ${version}`);
  const distTag = version.split('+')[0].includes('-') ? ['--tag', 'next'] : [];
  const rootTar = join(dir, `${name}-${version}.tgz`);
  const packed = JSON.parse(execFileSync('tar', ['-xOzf', rootTar, 'package/package.json'], { encoding: 'utf8' }));
  if (packed.name !== name || packed.version !== version) throw new Error('Unexpected root package');
  const dependencies = Object.entries(packed.optionalDependencies);
  if (!dependencies.length || dependencies.some(([, pin]) => pin !== version)) throw new Error('Expected same-version platform packages');
  const artifact = name => {
    const path = join(dir, `${name}-${version}.tgz`);
    return { name, path, integrity: 'sha512-' + createHash('sha512').update(readFileSync(path)).digest('base64') };
  };
  await publishArtifacts({ platforms: dependencies.map(([name]) => artifact(name)), root: artifact(name), version }, {
    inspect: pkg => published(pkg, version),
    publish: pkg => execFileSync('npm', ['publish', pkg.path, ...distTag, '--access', 'public', `--registry=${registry}`], { stdio: 'inherit' }),
    verifyInstall: verifyRegistryInstall,
  });
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) await main();
