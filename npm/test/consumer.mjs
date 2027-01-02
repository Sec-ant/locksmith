import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { createRequire } from 'node:module';
import { readFileSync, writeFileSync, mkdirSync } from 'node:fs';
import { join } from 'node:path';
import * as api from 'es-locksmith';

const require = createRequire(import.meta.url);
const installedReadme = readFileSync(new URL('./README.md', import.meta.resolve('es-locksmith')), 'utf8');
for (const [, target] of installedReadme.matchAll(/\]\(([^)#]+)(?:#[^)]*)?\)/g)) {
  if (!target.includes('://')) {
    assert.ok(readFileSync(new URL(target, import.meta.resolve('es-locksmith'))).length, target);
  }
}
const { parse, merge, converge, repair, validate, inspectPeers, dependencyClosure } = api;
assert.equal(require('es-locksmith').merge, merge);
assert.equal(require('es-locksmith').default, api.default);
const yaml = "# keep this comment\r\nlockfileVersion: '9.0'\r\nsettings: {autoInstallPeers: true, excludeLinksFromLockfile: false}\r\nimporters: {'.': {}}\r\n";
const lock = await parse(yaml);
assert.ok(lock instanceof api.Lockfile);
assert.equal(await lock.toYaml(), yaml);
assert.deepEqual((await lock.document('project')).importers, { '.': {} });
assert.equal(await lock.document('environment'), null);
await validate(lock);
assert.deepEqual(await dependencyClosure(lock, '.'), { importers: ['.'], packages: [], snapshots: [] });
assert.deepEqual(await inspectPeers(yaml), []);
assert.deepEqual((await api.inspect(lock)).summary, { workspaces: 1, packages: 0, snapshots: 0, reachableSnapshots: 0 });
const compact = JSON.stringify({
  lockfileVersion: '13.0',
  projects: { '.': { dependencies: { plugin: '1.0.0' } } },
  packages: { 'plugin@1.0.0': { integrity: 'sha512-plugin' } },
});
const v13 = await parse(compact);
assert.equal(await v13.toYaml(), compact);
assert.deepEqual((await v13.document('project')).importers['.'].dependencies.plugin, { specifier: '1.0.0', version: '1.0.0' });
assert.deepEqual((await dependencyClosure(v13, '.')).snapshots, ['plugin@1.0.0']);
await validate(await v13.toYaml({ canonical: true }), { canonical: true, noOrphans: true });
const linked = JSON.stringify({
  lockfileVersion: '9.0',
  importers: { '.': { dependencies: { plugin: { specifier: '1', version: '1.0.0' } } } },
  packages: { 'plugin@1.0.0': { resolution: {}, peerDependencies: { host: '^1' } } },
  snapshots: { 'plugin@1.0.0': { dependencies: { host: 'link:../shared' } } },
});
const external = await api.inspect(linked);
assert.deepEqual(external.externalLinks, [{ sourceKind: 'snapshot', from: 'plugin@1.0.0', dependency: 'host', target: '../shared' }]);
assert.equal(external.peers[0].reason, 'providerVersion');
assert.deepEqual((await api.inspect(linked, { manifests: { '../shared': { name: 'host', version: '1.4.0' } } })).peers, []);
const prerelease = await parse(JSON.stringify({
  lockfileVersion: '9.0', importers: { '.': {} },
  packages: { 'plugin@1.0.0': { resolution: {}, peerDependencies: { host: '^1' } }, 'host@1.1.0-beta.1': { resolution: {} } },
  snapshots: { 'plugin@1.0.0': { dependencies: { host: '1.1.0-beta.1' } }, 'host@1.1.0-beta.1': {} },
}));
assert.deepEqual((await api.inspect(prerelease)).peers, []);
assert.deepEqual(await inspectPeers(prerelease), []);
assert.equal(require('es-locksmith').inspect, api.inspect);
assert.equal(await merge(lock, yaml, lock), yaml);
const context = { target: 'ours', manifests: { '.': {} }, configurations: [{}, {}, {}], configuration: {} };
assert.equal(await merge(yaml, yaml, yaml, context), yaml);
assert.equal(await converge(yaml, lock, []), yaml);
const emptyPlan = await api.planConvergence(yaml, lock, []);
assert.equal(emptyPlan.yaml, yaml);
assert.equal(emptyPlan.report.schemaVersion, 1);
assert.deepEqual(emptyPlan.report.groups, []);
{
  const release = version => JSON.stringify({
    lockfileVersion: '9.0',
    importers: { '.': { dependencies: { foo: { specifier: '^1', version } } } },
    packages: { ['foo@' + version]: { resolution: { integrity: 'sha512-test' } } },
    snapshots: { ['foo@' + version]: {} }
  });
  const original = release('1.0.0');
  const upgraded = release('1.1.0');
  const manifest = { dependencies: { foo: '^1' } };
  const edits = [{ importer: '.', before: manifest, after: manifest }];
  const restored = await api.planConvergence(original, upgraded, edits);
  assert.equal(restored.yaml, original);
  assert.ok(restored.report.groups.some(group => group.decisions.some(d =>
    d.kind === 'restored' && d.parentDecision === null
  )));
  const options = { strategy: 'stable', keepInstalled: [{ importer: '.', name: 'foo' }] };
  const update = await api.planConvergence(original, upgraded, edits, options);
  assert.equal(await converge(original, upgraded, edits, options), update.yaml);
  const selected = await (await parse(update.yaml)).document('project');
  assert.equal(selected.importers['.'].dependencies.foo.version, '1.1.0');
  assert.equal(update.report.strategy, 'stable');
  await assert.rejects(api.planConvergence(original, upgraded, edits, {strategy: 'unknown'}), {code: 'INVALID_DOCUMENT'});
}
{
  // A lockfile-only update can be the entire fix for a transitive dependency.
  const release = version => JSON.stringify({
    lockfileVersion: '13.0',
    projects: { '.': { dependencies: { wrapper: '1.0.0' } } },
    packages: {
      'wrapper@1.0.0': { integrity: 'sha512-wrapper', dependencies: { child: version } },
      ['child@' + version]: { integrity: 'sha512-child' },
    },
  });
  const baseline = release('1.0.0');
  const fixed = release('1.0.1');
  const manifest = { dependencies: { wrapper: '1.0.0' } };
  const changes = [{ importer: '.', before: manifest, after: manifest }];
  for (const options of [{}, { keepInstalled: [{ importer: '.', name: 'wrapper' }] }]) {
    const plan = await api.planConvergence(baseline, fixed, changes, options);
    assert.equal(await converge(baseline, fixed, changes, options), plan.yaml);
    const project = await (await parse(plan.yaml)).document('project');
    assert.equal(project.snapshots['wrapper@1.0.0'].dependencies.child, '1.0.1');
    assert.equal(plan.report.converged.versionChanges, 1);
  }
}

assert.equal(await repair(yaml, context), yaml);
const hookDigest = 'sha256-active';
const pinned = JSON.stringify({ lockfileVersion: '9.0', pnpmfileChecksum: hookDigest,
  importers: { '.': { dependencies: { widget: { specifier: '^1', version: '1.0.0' } } } },
  packages: { 'child@1.0.0': { resolution: {} } }, snapshots: { 'child@1.0.0': {} },
});
const publicationContext = {
  manifests: { '.': { dependencies: { widget: '^1' } } },
  configuration: { pnpmfile: 'policy.cjs', pnpmfileChecksum: hookDigest }, effectiveManifests: true,
  registry: [{ request: { kind: 'manifest', name: 'widget', version: '1.0.0' },
    registry: 'https://registry.example/', manifest: { name: 'widget', version: '1.0.0', dependencies: { child: '1' },
      dist: { integrity: 'sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=', tarball: 'https://registry.example/widget/-/widget-1.0.0.tgz' } },
  }],
};
await assert.rejects(repair(pinned, publicationContext), { code: 'RESOLUTION_REQUIRED' });
for (const processed of [false, true]) {
  await assert.rejects(repair(pinned, { ...publicationContext, registry: [], effectiveRegistryManifests: processed }), error => {
    assert.equal(error.code, 'RESOLUTION_REQUIRED');
    assert.deepEqual(error.details.request, processed ? publicationContext.registry[0].request : null);
    return true;
  });
}
const effective = await repair(pinned, { ...publicationContext, effectiveRegistryManifests: true });
assert.deepEqual((await (await parse(effective)).document('project')).snapshots['widget@1.0.0'], { dependencies: { child: '1.0.0' } });
const platformLock = JSON.stringify({ lockfileVersion: '9.0', pnpmfileChecksum: hookDigest,
  settings: { resolvePlatforms: ['linux-x64'] }, importers: { '.': {} } });
const rawRelease = publicationContext.registry[0];
const platformContext = {
  manifests: { '.': { optionalDependencies: { widget: '^1' } } }, effectiveManifests: true,
  configuration: { ...publicationContext.configuration, packageManager: 'pnpm@12.30.1', supportedArchitectures: { resolve: ['linux-x64'] } },
  registry: [{ ...rawRelease, request: { kind: 'version', name: 'widget', selector: '^1' },
    manifest: { ...rawRelease.manifest, os: ['win32'] } }],
};
await assert.rejects(repair(platformLock, platformContext), { code: 'RESOLUTION_REQUIRED' });
const omitted = await repair(platformLock, { ...platformContext, effectiveRegistryManifests: true });
assert.equal((await (await parse(omitted)).document('project')).importers['.'].optionalDependencies?.widget, undefined);
const repairMusl = target => repair(JSON.stringify({
  lockfileVersion: '9.0', settings: { resolvePlatforms: [target] }, importers: { '.': {} },
}), {
  manifests: platformContext.manifests,
  configuration: { packageManager: 'pnpm@12.30.1', supportedArchitectures: { resolve: [target] } },
  registry: [{ ...platformContext.registry[0], manifest: { name: 'widget', version: '1.0.0', libc: ['musl'], dist: rawRelease.manifest.dist } }],
});
await assert.rejects(repairMusl('linux-x64-napi8-musl'), { code: 'INVALID_DOCUMENT' });
for (const target of ['linux-x64-musl-napi8', 'linux-x64-musllinux_1_1-napi8']) {
  const result = await parse(await repairMusl(target));
  assert.equal((await result.document('project')).importers['.'].optionalDependencies.widget.version, '1.0.0');
}
const rootlessYaml = "lockfileVersion: '9.0'\nimporters: {app: {}}\n";
const rootlessContext = { manifests: { app: {} }, configuration: {} };
await assert.rejects(repair(rootlessYaml, rootlessContext), /missing root package manifest/);
assert.equal(await repair(rootlessYaml, { ...rootlessContext, rootless: true }), rootlessYaml);
const modernRoot = { packageManager: 'pnpm@9.15.9', devEngines: { packageManager: { name: 'pnpm', version: '^12.20.0' } } };
const bootstrap = {
  lockfileVersion: '9.0',
  importers: { '.': { packageManagerDependencies: { pnpm: { specifier: '12.21.0', version: '12.21.0' } } } },
  packages: { 'pnpm@12.21.0': { resolution: {} } }, snapshots: { 'pnpm@12.21.0': {} },
};
const patchProject = applied => {
  const ref = applied ? '1.1.0(patch_hash=selected)' : '1.1.0';
  return JSON.stringify({ lockfileVersion: '9.0', patchedDependencies: { 'lib@>=1.0.0 <1.0.9007199254740991': 'selected' },
    importers: { '.': { dependencies: { lib: { specifier: '1.1.0', version: ref } } } },
    packages: { 'lib@1.1.0': { resolution: {} } }, snapshots: { [`lib@${ref}`]: {} },
  });
};
const nestedPatches = JSON.stringify({
  lockfileVersion: '13.0', settings: { patchedDependencies: {
    'lib@>=1.0.0 <1.0.9007199254740991': 'outer', 'lib@>=1.0.1 <1.0.9007199254740990': 'inner',
  } },
  projects: { '.': { dependencies: { lib: '1.1.0' } } }, packages: { 'lib@1.1.0': { integrity: 'sha512-lib' } },
});
const npmRanges = { pnpmVersion: '12.30.1' };
const readWithNewRunner = await parse(nestedPatches, npmRanges);
const oldPin = JSON.stringify(bootstrap).replaceAll('12.21.0', '12.29.0');
const overriddenInput = `---\n${oldPin}\n---\n${nestedPatches}\n`;
const overridden = await parse(overriddenInput, npmRanges);
await validate(overriddenInput, npmRanges);
assert.deepEqual(await inspectPeers(overridden), []);
assert.equal((await api.inspect(overridden)).peerRangePolicy, 'pnpm12NpmRanges');
assert.deepEqual((await dependencyClosure(overriddenInput, '.', npmRanges)).snapshots, ['lib@1.1.0']);
assert.deepEqual(await overridden.document('environment'), JSON.parse(oldPin));
await validate(nestedPatches, npmRanges);
assert.deepEqual((await dependencyClosure(nestedPatches, '.', npmRanges)).snapshots, ['lib@1.1.0']);
assert.deepEqual((await dependencyClosure(readWithNewRunner, '.')).snapshots, ['lib@1.1.0']);
const explicitRunner = { configuration: { packageManager: 'pnpm@12.30.1' } };
const modernManifest = { dependencies: { lib: '1.1.0' }, packageManager: 'pnpm@12.30.1' };
const engineManifest = {
  dependencies: modernManifest.dependencies,
  devEngines: { packageManager: { name: 'pnpm', version: '12.30.1', onFail: 'ignore' } },
};
const rootChanges = root => [{ importer: '.', before: root, after: root }];
// An unchanged bootstrap lets both inputs use the same effective runner.
for (const [changes, options] of [
  [[], explicitRunner],
  [rootChanges(modernManifest), { configuration: { pmOnFail: 'ignore' } }],
  [rootChanges(engineManifest), { configuration: {} }],
  [rootChanges(engineManifest), undefined],
]) {
  for (const baseline of [overriddenInput, overridden]) {
    for (const candidate of [overriddenInput, overridden]) {
      assert.equal(await converge(baseline, candidate, changes, options), overriddenInput);
    }
  }
}
const noManager = rootChanges({ dependencies: modernManifest.dependencies });
for (const options of [undefined, { configuration: {} }, { baselineConfiguration: {}, configuration: {} }]) {
  const out = await converge(overridden, overridden, noManager, options);
  assert.equal(out, overriddenInput);
  await validate(out, npmRanges);
}
await assert.rejects(converge(overridden, overridden, noManager, {
  configuration: { packageManager: 'pnpm@12.29.0' },
}), /competing patches/);
await assert.rejects(converge(overriddenInput, overriddenInput, rootChanges(modernManifest), {
  configuration: {},
}), { code: 'RESOLUTION_REQUIRED' });
await assert.rejects(converge(overriddenInput, overriddenInput, rootChanges(engineManifest), {
  configuration: { packageManager: 'pnpm@12.29.0' },
}), /competing patches/);
for (const baselineConfiguration of [{}, { packageManager: 'pnpm@12.29.0' }]) {
  await assert.rejects(converge(overriddenInput, overriddenInput, [], {
    ...explicitRunner, baselineConfiguration,
  }), /competing patches/);
}
const linkedCatalog = entry => `---\n${oldPin}\n---\n${JSON.stringify({
  lockfileVersion: '13.0',
  settings: { autoDedupe: false, autoInstallPeers: true, dedupeInjectedDeps: true, dedupePeerDependents: true,
    excludeLinksFromLockfile: false, linkWorkspacePackages: true, catalogs: { default: { lib: entry } } },
  projects: { '.': {}, lib: {}, app: { optionalDependencies: { lib: { specifier: 'catalog:', version: 'link:../lib' } } } },
})}\n`;
const catalogRunner = {
  packageManager: 'pnpm@12.30.1', pmOnFail: 'ignore', linkWorkspacePackages: true, catalog: { lib: '^1' }, lockfile: { format: 'v13' },
};
const shorthand = linkedCatalog('^1');
const paired = linkedCatalog({ specifier: '^1', version: '^1' });
for (const spec of ['^1', 'latest']) {
  const before = linkedCatalog(spec);
  const after = linkedCatalog({ specifier: spec, version: spec });
  const options = { configuration: { ...catalogRunner, catalog: { lib: spec } } };
  const fromParsed = await converge(await parse(before), after, [], options);
  const fromYaml = await converge(before, after, [], options);
  assert.equal(fromYaml, fromParsed);
  await validate(fromYaml, npmRanges);
  assert.deepEqual(await (await parse(fromYaml, npmRanges)).document('project'), await (await parse(after)).document('project'));
}
const catalogMerge = {
  target: 'ours', configuration: catalogRunner, configurations: Array(3).fill(catalogRunner),
  manifests: { '.': { packageManager: 'pnpm@12.29.0' }, app: { optionalDependencies: { lib: 'catalog:' } },
    lib: { name: 'lib', version: '1.0.0' } },
};
for (const input of [shorthand, await parse(shorthand)]) {
  const invalid = { code: 'INVALID_DOCUMENT' };
  await assert.rejects(converge(paired, input, [], { configuration: catalogRunner }), invalid);
  await assert.rejects(converge(input, paired, [], {
    configuration: catalogRunner, baselineConfiguration: catalogRunner,
  }), invalid);
  await assert.rejects(validate(input, npmRanges), invalid);
  await assert.rejects(dependencyClosure(input, '.', npmRanges), invalid);
  await assert.rejects(api.inspect(input, { configuration: catalogRunner }), invalid);
  await assert.rejects(inspectPeers(input, { configuration: catalogRunner }), invalid);
  await assert.rejects(merge(input, input, input, catalogMerge), invalid);
  await validate(input, { pnpmVersion: '12.29.0' });
}
// Parsing with an older override cannot substitute for a historical bootstrap.
for (const pin of ['', oldPin.replaceAll('12.29.0', '12.30.1')]) {
  const source = yaml => yaml.replace(`---\n${oldPin}\n---\n`, pin ? `---\n${pin}\n---\n` : '');
  const raw = source(shorthand);
  const forced = await parse(raw, { pnpmVersion: '12.29.0' });
  for (const input of [raw, forced]) {
    await assert.rejects(converge(input, source(paired), [], { configuration: catalogRunner }), { code: 'INVALID_DOCUMENT' });
  }
}
const pairedHandle = await parse(paired);
await validate(await merge(pairedHandle, pairedHandle, pairedHandle, catalogMerge), npmRanges);
const updatedPin = overriddenInput.replaceAll('12.29.0', '12.30.1');
await assert.rejects(converge(overriddenInput, updatedPin, [], explicitRunner), /competing patches/);
assert.deepEqual(await inspectPeers(nestedPatches, explicitRunner), []);
assert.deepEqual((await api.inspect(nestedPatches, explicitRunner)).peers, []);
await assert.rejects(parse(nestedPatches, { pnpmVersion: '12.29.0' }), /competing patches/);
const compactPatch = await parse(JSON.stringify({
  lockfileVersion: '13.0', settings: { patchedDependencies: { 'lib@>=1.0.0 <1.0.9007199254740991': 'selected' } },
  projects: { '.': { dependencies: { lib: '1.1.0' } } }, packages: { 'lib@1.1.0': { integrity: 'sha512-lib' } },
}));
for (const [pnpmVersion, applied] of [['12.29.0', true], ['12.30.1', false]]) {
  const manager = JSON.stringify(bootstrap).replaceAll('12.21.0', pnpmVersion);
  const parsed = await parse(`---\n${manager}\n---\n${patchProject(applied)}\n`);
  const expected = [applied ? 'lib@1.1.0(patch_hash=selected)' : 'lib@1.1.0'];
  await validate(parsed);
  assert.deepEqual((await dependencyClosure(parsed, '.')).snapshots, expected);
  await validate(compactPatch, { pnpmVersion });
  assert.deepEqual((await dependencyClosure(compactPatch, '.', { pnpmVersion })).snapshots, expected);
  await validate(patchProject(applied), { pnpmVersion });
  assert.deepEqual((await dependencyClosure(patchProject(applied), '.', { pnpmVersion })).snapshots, expected);
  await assert.rejects(validate(patchProject(!applied), { pnpmVersion }), { code: 'INVALID_GRAPH' });
  await assert.rejects(dependencyClosure(patchProject(!applied), '.', { pnpmVersion }), { code: 'INVALID_GRAPH' });
  const configuration = { packageManager: `pnpm@${pnpmVersion}` };
  assert.deepEqual(await inspectPeers(patchProject(applied), { configuration }), []);
  assert.deepEqual((await api.inspect(patchProject(applied), { configuration })).peers, []);
}
await assert.rejects(validate(patchProject(true), { pnpmVersion: '^12' }), { code: 'INVALID_DOCUMENT' });
const managed = `---\n${JSON.stringify(bootstrap)}\n---\nlockfileVersion: '9.0'\nimporters: {'.': {}}\n`;
const modernContext = { ...context, manifests: { '.': modernRoot } };
for (const [input, code] of [
  ["lockfileVersion: '6.0'\nimporters: {}\n", 'UNSUPPORTED_VERSION'],
  ["---\nlockfileVersion: [\n---\nlockfileVersion: '9.0'\nimporters: {}\n", 'INVALID_YAML'],
]) {
  await assert.rejects(merge(input, input, input, modernContext), error => error.code === code);
}
const managedHandle = await parse(managed);
// The selected boot document must agree under both interpretations of a duplicate snapshot.
const emptySnapshot = '"pnpm@12.21.0":{}';
const brokenSnapshot = '"pnpm@12.21.0":{"dependencies":{"missing":"1.0.0"}}';
for (const bodies of [[brokenSnapshot, emptySnapshot], [emptySnapshot, brokenSnapshot]]) {
  const duplicate = managed.replace(emptySnapshot, bodies.join(','));
  await assert.rejects(merge(managed, duplicate, managed, modernContext), /duplicate snapshot/i);
}
const olderManaged = managed.replaceAll('12.21.0', '12.18.0');
for (const baseline of [olderManaged, yaml]) {
  const migrated = await converge(baseline, managedHandle, [
    { importer: '.', before: {}, after: {} },
  ], { configuration: {} });
  assert.deepEqual(await (await parse(migrated)).document('environment'), bootstrap);
}
const legacyBootstrap = JSON.parse(JSON.stringify(bootstrap).replaceAll('12.21.0', '11.0.0'));
const aliasLock = (environment, actual, pin) => {
  const key = `${actual}@${pin.split('@').at(-1)}`;
  const project = {
    lockfileVersion: '9.0',
    importers: { '.': { dependencies: { foo: { specifier: 'npm:1', version: pin } } } },
    packages: { [key]: { resolution: {} } }, snapshots: { [key]: {} },
  };
  return `---\n${JSON.stringify(environment)}\n---\n${JSON.stringify(project)}\n`;
};
const numericAlias = { dependencies: { foo: 'npm:1' } };
const migratedAlias = await converge(aliasLock(legacyBootstrap, '1', '1@2.0.0'), aliasLock(bootstrap, 'foo', '1.2.0'), [
  { importer: '.', before: numericAlias, after: numericAlias },
], { configuration: { packageManager: 'pnpm@12.21.0' } });
const migratedAliasLock = await parse(migratedAlias);
assert.deepEqual(await migratedAliasLock.document('environment'), bootstrap);
assert.equal((await migratedAliasLock.document('project')).importers['.'].dependencies.foo.version, '1.2.0');
const staleManager = managed.replace('"specifier":"12.21.0"', '"specifier":"12.20.0"');
const correctedManager = await converge(staleManager, managed, [{ importer: '.', before: modernRoot, after: modernRoot }]);
assert.deepEqual(await (await parse(correctedManager)).document('environment'), bootstrap);
const configBootstrap = version => {
  const key = `tool@${version}`;
  return {
    ...bootstrap,
    importers: { '.': { ...bootstrap.importers['.'], configDependencies: {
      tool: { specifier: version, version },
    } } },
    packages: { ...bootstrap.packages, [key]: { resolution: {} } },
    snapshots: { ...bootstrap.snapshots, [key]: {} },
  };
};
const configLock = version => `---\n${JSON.stringify(configBootstrap(version))}\n---\n${yaml}`;
const updatedConfig = await converge(configLock('1.0.0'), configLock('2.0.0'), [],
  { configuration: { configDependencies: { tool: '2.0.0' } } });
assert.deepEqual(await (await parse(updatedConfig)).document('environment'), configBootstrap('2.0.0'));
for (const result of await Promise.all([
  merge(managed, managedHandle, managed, modernContext),
  converge(managedHandle, managed, [{ importer: '.', before: modernRoot, after: modernRoot }], { configuration: {} }),
  repair(managed, modernContext),
])) {
  assert.deepEqual(await (await parse(result)).document('environment'), bootstrap);
}
const linkedSettings = { linkWorkspacePackages: true, catalog: { lib: '^1' }, lockfile: { format: 'v13' }, pmOnFail: 'ignore' };
const repairLinked = configuration => {
  const project = {
    lockfileVersion: '13.0',
    settings: { autoDedupe: false, autoInstallPeers: true, dedupeInjectedDeps: true, dedupePeerDependents: true,
      excludeLinksFromLockfile: false, linkWorkspacePackages: true, catalogs: { default: { lib: '^1' } } },
    projects: { '.': { dependencies: { lib: { specifier: 'catalog:', version: 'link:lib' }, leaf: '1.0.0' } }, lib: {} },
  };
  const yaml = JSON.stringify({ ...project, packages: { 'leaf@1.0.0': { integrity: 'sha512-leaf' } } });
  return repair(JSON.stringify(project), {
    manifests: { '.': { packageManager: 'pnpm@12.29.0', dependencies: { lib: 'catalog:', leaf: '1.0.0' } },
      lib: { name: 'lib', version: '1.0.0' } },
    configuration: linkedSettings, parents: [{ yaml, configuration }],
  });
};
const restored = await parse(await repairLinked(linkedSettings), { pnpmVersion: '12.29.0' });
assert.equal((await restored.document('project')).packages['leaf@1.0.0'].resolution.integrity, 'sha512-leaf');
await assert.rejects(repairLinked({ ...linkedSettings, packageManager: 'pnpm@12.30.1' }), { code: 'INVALID_DOCUMENT' });
// A parent from before pnpm 12.19 does not share the final optional-peer policy.
function parentLock(version, integrity) {
  const manager = {
    lockfileVersion: '9.0',
    importers: { '.': { packageManagerDependencies: { pnpm: { specifier: version, version } } } },
    packages: { [`pnpm@${version}`]: { resolution: {} } }, snapshots: { [`pnpm@${version}`]: {} },
  };
  const project = {
    lockfileVersion: '9.0',
    settings: { autoInstallPeers: true, excludeLinksFromLockfile: false },
    importers: { '.': { dependencies: { lib: { specifier: '1.0.0', version: '1.0.0' } } } },
    snapshots: { 'lib@1.0.0': {} },
  };
  if (version === '12.21.0') project.settings.projectScopedOptionalPeers = true;
  if (integrity) project.packages = { 'lib@1.0.0': { resolution: { integrity } } };
  return `---\n${JSON.stringify(manager)}\n---\n${JSON.stringify(project)}\n`;
}
const scoped = { projectScopedOptionalPeers: true };
const fromParent = await repair(parentLock('12.21.0'), {
  manifests: { '.': { packageManager: 'pnpm@12.21.0', dependencies: { lib: '1.0.0' } } },
  configuration: scoped,
  parents: [
    { yaml: parentLock('12.18.0', 'sha512-old'), configuration: scoped },
    { yaml: parentLock('12.21.0', 'sha512-new'), configuration: scoped },
  ],
});
assert.equal((await (await parse(fromParent)).document('project')).packages['lib@1.0.0'].resolution.integrity, 'sha512-new');
await assert.rejects(parse("lockfileVersion: '6.0'"), { code: 'UNSUPPORTED_VERSION', details: { version: '6.0' } });
const broken = "lockfileVersion: '9.0'\nimporters:\n  .:\n    dependencies:\n      foo: {specifier: ^1, version: 1.0.0}\n";
await assert.rejects(api.inspect(broken), { code: 'INVALID_GRAPH' });
await assert.rejects(validate(broken), e => e.code === 'INVALID_GRAPH' && e.details.issues.some(i => i.path.includes('foo')));

const manifests = { '.': { dependencies: { widget: '^1' } } };
const wanted = { kind: 'version', name: 'widget', selector: '^1' };
const missing = { ...context, manifests };
await assert.rejects(merge(lock, lock, lock, missing), error => {
  assert.equal(error.code, 'RESOLUTION_REQUIRED');
  assert.deepEqual(error.details.request, wanted);
  return true;
});
const release = { name: 'widget', version: '1.0.0', dist: {
  shasum: '0123456789abcdef0123456789abcdef01234567', tarball: 'https://example.org/widget/-/widget-1.0.0.tgz',
} };
const registry = [{ request: wanted, manifest: release, registry: 'https://example.org' }];
const resolved = await merge(lock, lock, lock, { ...missing, registry });
const selected = await parse(resolved);
assert.equal((await selected.document('project')).importers['.'].dependencies.widget.version, '1.0.0');
await validate(await converge(lock, selected, [{ importer: '.', before: {}, after: manifests['.'] }]));
const recovered = await repair(yaml, { manifests, configuration: {}, parents: [{ yaml: resolved, configuration: {} }] });
assert.equal((await dependencyClosure(recovered, '.')).snapshots.includes('widget@1.0.0'), true);

const fixture = join(process.env.LOCKSMITH_FIXTURES, 'concurrent-additions');
const paths = ['base', 'ours', 'theirs'].map(side => join(fixture, side + '.yaml'));
const cliMerge = execFileSync(api.getCliPath(), ['merge', ...paths], { encoding: 'utf8' });
assert.equal(await merge(...paths.map(path => readFileSync(path, 'utf8'))), cliMerge);

const source = join(process.cwd(), 'example');
const repo = join(process.cwd(), 'linked worktree');
mkdirSync(source);
const git = (...args) => execFileSync('git', args, { cwd: source, stdio: 'pipe' });
git('init', '-q');
git('config', 'core.autocrlf', 'false');
writeFileSync(join(source, 'package.json'), '{"private":true,"packageManager":"pnpm@10.34.9"}');
writeFileSync(join(source, 'pnpm-lock.yaml'), yaml);
git('add', '.');
git('-c', 'user.name=Test', '-c', 'user.email=test@example.org', '-c', 'commit.gpgsign=false', 'commit', '-qm', 'fixture');
git('worktree', 'add', '--detach', repo, 'HEAD');
assert.deepEqual((await api.inspectWorkspace({ cwd: repo })).peers, []);
assert.equal(await api.convergeWorkspace('HEAD', { cwd: repo }), yaml);
assert.deepEqual(await api.planWorkspaceConvergence('HEAD', { cwd: repo }), emptyPlan);
// Exercise the bundled executable's paired outputs on every distribution platform.
for (let pass = 0; pass < 2; pass++) {
  execFileSync(api.getCliPath(), ['converge', 'HEAD', '--report', 'decisions.json', '-o', 'selected.yaml'], { cwd: repo });
  assert.equal(readFileSync(join(repo, 'selected.yaml'), 'utf8'), yaml);
  assert.deepEqual(JSON.parse(readFileSync(join(repo, 'decisions.json'), 'utf8')), emptyPlan.report);
}
await assert.rejects(api.planWorkspaceConvergence('HEAD', { cwd: repo, keepInstalled: [{ importer: '.', name: 'absent' }] }), { code: 'CLI_FAILED' });
assert.equal(await api.repairWorkspace('HEAD', { cwd: repo }), yaml);
await assert.rejects(api.convergeWorkspace('missing-ref', {cwd: repo}), { code: 'CLI_FAILED' });

// Verify --no-orphans, --canonical, invalid ref validation, and pre-aborted AbortSignal.
const orphanYaml = "lockfileVersion: '9.0'\nimporters: {'.': {}}\npackages:\n  orphan@1.0.0: {resolution: {integrity: sha512-orphan}}\nsnapshots:\n  orphan@1.0.0: {}\n";
await validate(orphanYaml);
await assert.rejects(validate(orphanYaml, { noOrphans: true }), { code: 'INVALID_GRAPH' });
await assert.rejects(validate(orphanYaml, { canonical: true }), { code: 'INVALID_GRAPH' });
const canonicalRepaired = await repair(orphanYaml, { manifests: { '.': {} }, configuration: {}, noOrphans: true, canonical: true });
await validate(canonicalRepaired, { noOrphans: true, canonical: true });
const pnpm9Yaml = "lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    dependencies:\n      a:\n        specifier: 1.0.0\n        version: 1.0.0\n    optionalDependencies:\n      opt:\n        specifier: 1.0.0\n        version: 1.0.0\n    devDependencies:\n      dev:\n        specifier: 1.0.0\n        version: 1.0.0\n\npackages:\n\n  a@1.0.0:\n    resolution: {integrity: sha512-a}\n\n  dev@1.0.0:\n    resolution: {integrity: sha512-dev}\n\n  opt@1.0.0:\n    resolution: {integrity: sha512-opt}\n\nsnapshots:\n\n  a@1.0.0: {}\n\n  dev@1.0.0: {}\n\n  opt@1.0.0:\n    optional: true\n";
const pnpm9Lock = await parse(pnpm9Yaml);
assert.equal(await pnpm9Lock.toYaml({ canonical: true, pnpmMajor: 9 }), pnpm9Yaml);
await validate(pnpm9Lock, { noOrphans: true, canonical: true, pnpmMajor: 9 });
await assert.rejects(validate(pnpm9Lock, { noOrphans: true, canonical: true }), { code: 'INVALID_GRAPH' });
assert.equal(await merge(pnpm9Yaml, pnpm9Yaml, pnpm9Yaml, undefined, { canonical: true, pnpmMajor: 9 }), pnpm9Yaml);
assert.throws(() => api.convergeWorkspace('', { cwd: repo }), TypeError);
const preAborted = new AbortController();
preAborted.abort();
await assert.rejects(api.inspectWorkspace({ cwd: repo, signal: preAborted.signal }), err => err.name === 'AbortError');
assert.deepEqual(
  Object.keys(require('es-locksmith')).filter(k => k !== 'default').sort(),
  Object.keys(api).filter(k => k !== 'default').sort(),
);
if (process.platform !== 'win32') {
  // A separate process can exhaust its file descriptors without affecting other tests.
  execFileSync('sh', ['-c', 'ulimit -n 96 && exec "$@"', 'sh', process.execPath, '--input-type=module', '-e', `
    import assert from 'node:assert/strict';
    import { openSync } from 'node:fs';
    import { repairWorkspace } from 'es-locksmith';
    assert.throws(() => { for (;;) openSync('/dev/null', 'r'); }, { code: 'EMFILE' });
    await assert.rejects(repairWorkspace(), { code: 'EMFILE' });
  `]);
}
// Leading hyphens are valid workspace names, including in the CLI-backed API.
{
  const manifest = { name: 'dashboard', private: true, dependencies: { host: '^1' } };
  const candidate = version => JSON.stringify({
    lockfileVersion: '9.0',
    settings: { autoInstallPeers: true, excludeLinksFromLockfile: false },
    importers: { '.': {}, '-app': { dependencies: { host: { specifier: '^1', version } } } },
    packages: { ['host@' + version]: { resolution: { integrity: 'sha512-host' } } },
    snapshots: { ['host@' + version]: {} },
  });
  mkdirSync(join(source, '-app'));
  writeFileSync(join(source, '-app/package.json'), JSON.stringify(manifest));
  writeFileSync(join(source, 'pnpm-workspace.yaml'), 'packages: ["-app"]\npmOnFail: ignore\n');
  writeFileSync(join(source, 'pnpm-lock.yaml'), candidate('1.0.0'));
  git('add', '.');
  git('-c', 'user.name=Test', '-c', 'user.email=test@example.org', '-c', 'commit.gpgsign=false', 'commit', '-qm', 'in-range update');
  writeFileSync(join(source, 'pnpm-lock.yaml'), candidate('1.1.0'));
  const options = { cwd: source, keepInstalled: [{ importer: '-app', name: 'host' }] };
  const plan = await api.planWorkspaceConvergence('HEAD', options);
  assert.equal(plan.yaml, await api.convergeWorkspace('HEAD', options));
  assert.equal((await (await parse(plan.yaml)).document('project')).importers['-app'].dependencies.host.version, '1.1.0');
}

// Exercise the executable shim installed by the consumer's package manager.
function launch(flag) {
  if (process.platform === 'win32') {
    return spawnSync('cmd.exe', ['/d', '/c', 'node_modules\\.bin\\locksmith.cmd', flag], { encoding: 'utf8' });
  }
  return spawnSync('node_modules/.bin/locksmith', [flag], { encoding: 'utf8' });
}
const launched = launch('--version');
assert.equal(launched.status, 0, launched.stderr);
assert.equal(launched.stdout.trim(), 'locksmith ' + process.env.LOCKSMITH_VERSION);
assert.equal(launch('--invalid-option').status, 2);
