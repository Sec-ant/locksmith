// Pinned public regressions with actual pnpm binaries, in disposable checkouts.
import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {existsSync, mkdtempSync, mkdirSync, readFileSync, realpathSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {dirname, join, relative, resolve, sep} from 'node:path';
import {parseArgs} from 'node:util';

const ROUTER_JSDOM = ['TanStack/router', '75fe8bb8a62f0096ac933e1ed99523f780a0fadb', '54dfe7ff714de9ee434491d1a38d4b7625a1a5d6', '12.18.0'];
const CONVERGE = [
  ROUTER_JSDOM,
  ['directus/directus', '40d36178812c5835fbe23b2c65a582bed19e9526', 'bab483f4bb28cab48905ed3c7a7be9949902949d', '12.4.1'],
  ['vueuse/vueuse', '3ab241e68aa768328403d98719b87c1f32f16763', 'bd187a7ff0a793df754e9dc56c206298493ce81a', '12.16.1'],
];
const NEXT = ['vercel/next.js', '1546eac68f797b059c51cb3f5cef80d9289a40d0', '12.23.0'];
const DIFY = ['langgenius/dify', '0f9fe1572b6cf4640128793d97523cdf62b26d6c', '12.25.1'];

function execute(args, cwd, env, allowed = [0]) {
  const result = spawnSync(args[0], args.slice(1), {cwd, env, timeout: 360_000, maxBuffer: 64 * 1024 * 1024});
  if (result.error || !allowed.includes(result.status)) {
    throw new Error(`${args.join(' ')}: ${result.error ?? result.status}\n${result.stderr ?? ''}\n${result.stdout ?? ''}`);
  }
  return result;
}

function command(...args) {
  return execute(...args).stdout;
}

function sha256(bytes) {
  return createHash('sha256').update(bytes).digest('hex');
}

function checkout(root, repo, sha, env, mirrorRoot, parent) {
  const path = join(root, repo.replace('/', '-'));
  if (mirrorRoot) {
    command(['git', 'clone', '--shared', '--no-checkout', resolve(mirrorRoot, repo), path], root, env);
  } else {
    mkdirSync(path);
    command(['git', 'init', '-q'], path, env);
    command(['git', 'remote', 'add', 'origin', `https://github.com/${repo}.git`], path, env);
    command(['git', 'fetch', '--depth=1', '--filter=blob:none', 'origin', sha, ...(parent ? [parent] : [])], path, env);
  }
  command(['git', 'checkout', '--detach', sha], path, env);
  return path;
}

function pinnedVersion(path, checkoutRoot) {
  const exact = /^(?:pnpm@)?(\d+\.\d+\.\d+(?:-[\w.-]+)?)(?:\+[\w.-]+)?$/;
  for (let dir = path; ; dir = dirname(dir)) {
    const file = join(dir, 'package.json');
    if (existsSync(file)) {
      const manifest = JSON.parse(readFileSync(file, 'utf8').replace(/^\uFEFF/, ''));
      const manager = manifest.devEngines?.packageManager;
      for (const declaration of [manifest.packageManager, manager?.name === 'pnpm' && manager.version, manifest.engines?.pnpm]) {
        const version = typeof declaration === 'string' && exact.exec(declaration)?.[1];
        if (version) return version;
      }
    }
    if (dir === checkoutRoot) return;
  }
}

function run(root, locksmith, runners, env, options) {
  const locksmithSha256 = sha256(readFileSync(locksmith));
  function pnpm(version, path, args, allowed) {
    const exe = version ? join(runners, version, 'pnpm') : 'pnpm';
    if (version) assert.equal(command([exe, '--version'], path, env).toString().trim(), version);
    return command([exe, ...args], path, env, allowed);
  }
  function frozen(version, path, checkoutRoot = path) {
    const lock = join(path, 'pnpm-lock.yaml');
    const before = readFileSync(lock);
    const standalone = path !== checkoutRoot && !existsSync(join(path, 'pnpm-workspace.yaml'));
    pnpm(version, path, ['install', '--lockfile-only', '--frozen-lockfile', '--ignore-scripts', '--config.manage-package-manager-versions=false', ...(standalone ? ['--ignore-workspace'] : [])]);
    const after = readFileSync(lock);
    if (!before.equals(after)) {
      throw new Error(`pnpm rewrote ${lock} from ${sha256(before)} to ${sha256(after)}`);
    }
  }

  function converge(repo, sha, path, parent, version, checkoutRoot = path) {
    const lock = join(path, 'pnpm-lock.yaml');
    const rootFlags = path === checkoutRoot ? [] : ['--workspace-root', checkoutRoot];
    const nativeVersion = version ?? command(['pnpm', '--version'], path, env).toString().trim();
    const original = readFileSync(lock);
    const inputSha256 = sha256(original);
    const material = {repo, commit: sha, parent, lockfile: relative(checkoutRoot, lock), pnpm: nativeVersion, locksmithSha256};
    function check(flags) {
      const {stdout: result, stderr} = execute([locksmith, 'converge', parent, '--verbose', '--color', 'never', ...rootFlags, ...flags], path, env);
      const report = /^info: convergence relative to baseline: snapshots added (\d+) -> (\d+), of existing releases (\d+) -> (\d+), packages added (\d+) -> (\d+)$/m.exec(stderr.toString());
      assert.ok(report, `missing convergence metrics for ${repo}@${sha} against ${parent}`);
      writeFileSync(lock, result);
      command([locksmith, 'validate', '--workspace', ...rootFlags, ...flags], path, env);
      frozen(version, path, checkoutRoot);
      assert.ok(command([locksmith, 'converge', parent, ...rootFlags, ...flags], path, env).equals(result), `${repo}: converge is not idempotent`);
      const [candidateSnapshots, resultSnapshots, candidateExisting, resultExisting, candidatePackages, resultPackages] = report.slice(1).map(Number);
      if (sha === ROUTER_JSDOM[1] && parent === ROUTER_JSDOM[2]) {
        // The benchmark importers upgrade jsdom. @vitest/ui and better-auth
        // can continue using the baseline vitest instance with its optional jsdom peer.
        assert.ok(resultExisting < candidateExisting && resultPackages <= candidatePackages,
          'the jsdom update left avoidable instances of existing releases');
      }
      console.log(JSON.stringify({...material, noOrphans: flags.length > 0,
        candidate: {sha256: inputSha256, snapshotsAdded: candidateSnapshots, ofExistingReleases: candidateExisting, packagesAdded: candidatePackages},
        result: {sha256: sha256(result), snapshotsAdded: resultSnapshots, ofExistingReleases: resultExisting, packagesAdded: resultPackages}}));
    }
    for (const flags of [[], ['--no-orphans']]) {
      try {
        check(flags);
      } catch (error) {
        if (!options.repository) throw error;
        console.error(JSON.stringify({...material, noOrphans: flags.length > 0, inputSha256, error: error.message}));
        process.exitCode = 1;
      } finally {
        writeFileSync(lock, original);
      }
    }
  }

  if (options.repository) {
    const checkoutRoot = join(realpathSync(root), 'repository');
    const repository = resolve(options.repository);
    command(['git', 'clone', '--shared', '--no-checkout', repository, checkoutRoot], root, env);
    function revision(ref) {
      const sha = command(['git', 'rev-parse', '--verify', '--end-of-options', `${ref}^{commit}`], checkoutRoot, env).toString().trim();
      command(['git', 'checkout', '--detach', sha], checkoutRoot, env);
      const path = realpathSync(resolve(checkoutRoot, options.project));
      const lockfile = realpathSync(join(path, 'pnpm-lock.yaml'));
      assert.ok((path === checkoutRoot || path.startsWith(checkoutRoot + sep)) && lockfile.startsWith(checkoutRoot + sep), 'project and lockfile must be inside the disposable checkout');
      const commit = command(['git', 'cat-file', 'commit', sha], checkoutRoot, env).toString().split('\n\n', 1)[0];
      const parents = [...commit.matchAll(/^parent ([a-f\d]+)$/gm)].map(match => match[1]);
      assert.ok(parents.length, `${sha} has no parent baseline`);
      const version = options['pnpm-version'] ?? pinnedVersion(path, checkoutRoot);
      for (const parent of parents) converge(repository, sha, path, parent, version, checkoutRoot);
    }
    for (const ref of options.commit) {
      try {
        revision(ref);
      } catch (error) {
        console.error(JSON.stringify({repo: repository, ref, project: options.project, error: error.message}));
        process.exitCode = 1;
      }
    }
    return;
  }

  for (const [repo, sha, parent, version] of CONVERGE) {
    converge(repo, sha, checkout(root, repo, sha, env, options['mirror-root'], parent), parent, version);
  }
  {
    const [repo, sha, version] = NEXT;
    const path = checkout(root, repo, sha, env, options['mirror-root']);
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
    const path = checkout(root, repo, sha, env, options['mirror-root']);
    const original = readFileSync(join(path, 'pnpm-lock.yaml'));
    command([locksmith, 'validate', '--workspace'], path, env);
    assert.ok(command([locksmith, 'repair', 'HEAD'], path, env).equals(original), `${repo}: repair changed lockfile`);
    frozen(version, path);
    console.log(`${repo}: optional override validated, repaired byte-stably`);
  }
}

const {positionals, values} = parseArgs({
  allowPositionals: true,
  options: {workspace: {type: 'string', default: tmpdir()}, 'mirror-root': {type: 'string'}, repository: {type: 'string'},
    commit: {type: 'string', multiple: true}, project: {type: 'string', default: '.'}, 'pnpm-version': {type: 'string'}},
});
if (positionals.length !== 2 || Boolean(values.repository) !== Boolean(values.commit) || (values.repository && values['mirror-root']) ||
    (!values.repository && (values.project !== '.' || values['pnpm-version']))) {
  throw new Error('Usage: node scripts/replay-public.mjs <locksmith-binary> <pnpm-runners> [--workspace <directory>] [--mirror-root <directory-with-owner/repo-checkouts> | --repository <local-git-repository> --commit <revision> ... [--project <subdirectory>] [--pnpm-version <version>]]');
}
const root = mkdtempSync(join(resolve(values.workspace), 'locksmith-replay-'));
try {
  // Public replays own their disposable repositories and Git configuration.
  const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.startsWith('GIT_')));
  env.CI = 'true';
  env.COREPACK_ENABLE_AUTO_PIN = '0';
  for (const variable of ['HOME', 'XDG_RUNTIME_DIR', 'XDG_CACHE_HOME', 'XDG_STATE_HOME', 'XDG_CONFIG_HOME', 'XDG_DATA_HOME']) {
    const folder = join(root, variable.toLowerCase());
    mkdirSync(folder, {mode: 0o700});
    env[variable] = folder;
  }
  run(root, resolve(positionals[0]), resolve(positionals[1]), env, values);
} finally {
  rmSync(root, {recursive: true, force: true});
}
