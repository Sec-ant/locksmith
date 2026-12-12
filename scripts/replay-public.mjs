// Pinned public regressions with actual pnpm binaries, in disposable checkouts.
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {parseArgs} from 'node:util';

const CONVERGE = [
  ['TanStack/router', '75fe8bb8a62f0096ac933e1ed99523f780a0fadb', '54dfe7ff714de9ee434491d1a38d4b7625a1a5d6', '12.18.0'],
  ['directus/directus', '40d36178812c5835fbe23b2c65a582bed19e9526', 'bab483f4bb28cab48905ed3c7a7be9949902949d', '12.4.1'],
  ['vueuse/vueuse', '3ab241e68aa768328403d98719b87c1f32f16763', 'bd187a7ff0a793df754e9dc56c206298493ce81a', '12.16.1'],
];
const NEXT = ['vercel/next.js', '1546eac68f797b059c51cb3f5cef80d9289a40d0', '12.23.0'];
const DIFY = ['langgenius/dify', '0f9fe1572b6cf4640128793d97523cdf62b26d6c', '12.25.1'];

function command(args, cwd, env, allowed = [0]) {
  const result = spawnSync(args[0], args.slice(1), {cwd, env, timeout: 360_000, maxBuffer: 64 * 1024 * 1024});
  if (result.error || !allowed.includes(result.status)) {
    throw new Error(`${args.join(' ')}: ${result.error ?? result.status}\n${result.stderr ?? ''}\n${result.stdout ?? ''}`);
  }
  return result.stdout;
}

function checkout(root, repo, sha, env, parent) {
  const path = join(root, repo.replace('/', '-'));
  mkdirSync(path);
  command(['git', 'init', '-q'], path, env);
  command(['git', 'remote', 'add', 'origin', `https://github.com/${repo}.git`], path, env);
  command(['git', 'fetch', '--depth=1', '--filter=blob:none', 'origin', sha, ...(parent ? [parent] : [])], path, env);
  command(['git', 'checkout', '--detach', sha], path, env);
  return path;
}

function run(root, locksmith, runners, env) {
  function pnpm(version, path, args, allowed) {
    const exe = join(runners, version, 'pnpm');
    assert.equal(command([exe, '--version'], path, env).toString().trim(), version);
    return command([exe, ...args], path, env, allowed);
  }
  function frozen(version, path) {
    const lock = join(path, 'pnpm-lock.yaml');
    const before = readFileSync(lock);
    pnpm(version, path, ['install', '--lockfile-only', '--frozen-lockfile', '--ignore-scripts', '--config.manage-package-manager-versions=false']);
    assert.ok(before.equals(readFileSync(lock)), `pnpm changed ${path}`);
  }

  for (const [repo, sha, parent, version] of CONVERGE) {
    const path = checkout(root, repo, sha, env, parent);
    const lock = join(path, 'pnpm-lock.yaml');
    for (const flags of [[], ['--no-orphans']]) {
      const original = readFileSync(lock);
      const result = command([locksmith, 'converge', parent, ...flags], path, env);
      writeFileSync(lock, result);
      command([locksmith, 'validate', '--workspace', ...flags], path, env);
      frozen(version, path);
      assert.ok(command([locksmith, 'converge', parent, ...flags], path, env).equals(result), `${repo}: converge is not idempotent`);
      writeFileSync(lock, original);
    }
    console.log(`${repo}: frozen, validated, idempotent`);
  }

  {
    const [repo, sha, version] = NEXT;
    const path = checkout(root, repo, sha, env);
    const native = JSON.parse(pnpm(version, path, ['peers', 'check', '--json'], [0, 1]));
    assert.ok(native && typeof native === 'object' && !Array.isArray(native) && !Object.hasOwn(native, 'error'), 'invalid native peer report');
    for (const member of Object.values(native)) {
      assert.ok(member && typeof member === 'object' && !Array.isArray(member) && ['bad', 'missing', 'conflicts', 'intersections'].every(key => Object.hasOwn(member, key)), 'invalid native peer issue shape');
    }
    const report = JSON.parse(command([locksmith, 'inspect', '--json'], path, env));
    assert.ok(!JSON.stringify(native).includes('babel-plugin-react-compiler'));
    assert.ok(!report.peers.some(group => group.peer === 'babel-plugin-react-compiler' && group.wanted === '*'));
    console.log(`${repo}: native peer wildcard agrees`);
  }
  {
    const [repo, sha, version] = DIFY;
    const path = checkout(root, repo, sha, env);
    const original = readFileSync(join(path, 'pnpm-lock.yaml'));
    command([locksmith, 'validate', '--workspace'], path, env);
    assert.ok(command([locksmith, 'repair', 'HEAD'], path, env).equals(original), `${repo}: repair changed lockfile`);
    frozen(version, path);
    console.log(`${repo}: optional override validated, repaired byte-stably`);
  }
}

const {positionals, values} = parseArgs({
  allowPositionals: true,
  options: {workspace: {type: 'string', default: tmpdir()}},
});
if (positionals.length !== 2) {
  throw new Error('Usage: node scripts/replay-public.mjs <locksmith-binary> <pnpm-runners> [--workspace <directory>]');
}
const root = mkdtempSync(join(resolve(values.workspace), 'locksmith-replay-'));
try {
  // Public replays own their disposable repositories and Git configuration.
  const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.startsWith('GIT_')));
  env.CI = 'true';
  for (const variable of ['HOME', 'XDG_RUNTIME_DIR', 'XDG_CACHE_HOME', 'XDG_STATE_HOME', 'XDG_CONFIG_HOME', 'XDG_DATA_HOME']) {
    const folder = join(root, variable.toLowerCase());
    mkdirSync(folder, {mode: 0o700});
    env[variable] = folder;
  }
  run(root, resolve(positionals[0]), resolve(positionals[1]), env);
} finally {
  rmSync(root, {recursive: true, force: true});
}
