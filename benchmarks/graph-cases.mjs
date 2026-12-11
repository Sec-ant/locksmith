// Controlled v9 graph workloads: shared peer choices and deep, disjoint releases.
import {mkdirSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';

function writeYaml(path, doc) {
  function* lines(value, indent = 0) {
    for (const [key, val] of Object.entries(value)) {
      const prefix = ' '.repeat(indent) + JSON.stringify(key) + ':';
      if (val !== null && typeof val === 'object' && Object.keys(val).length) {
        yield prefix;
        yield* lines(val, indent + 2);
      } else {
        yield prefix + ' ' + JSON.stringify(val);
      }
    }
  }
  writeFileSync(path, [...lines(doc)].join('\n') + '\n');
}

const graph = () => ({lockfileVersion: '9.0', importers: {}, packages: {}, snapshots: {}});
function pkg(doc, name, version = '1.0.0', fields = {}) {
  doc.packages[`${name}@${version}`] = {resolution: {integrity: 'sha512-dGVzdA=='}, ...fields};
}
function snapshot(doc, name, reference = '1.0.0', dependencies) {
  doc.snapshots[`${name}@${reference}`] = dependencies ? {dependencies} : {};
}
function chain(doc, name, length) {
  for (let index = 0; index < length; index++) {
    const current = `${name}-${index}`;
    pkg(doc, current);
    snapshot(doc, current, '1.0.0', index + 1 < length ? {[`${name}-${index + 1}`]: '1.0.0'} : undefined);
  }
}
const importer = dependencies => ({
  dependencies: Object.fromEntries(Object.entries(dependencies).map(([name, version]) => [name, {specifier: '1.0.0', version}])),
});
const site = index => `apps/site-${String(index).padStart(4, '0')}`;
const peerName = (name, index) => index === 0 ? name : `${name}-${index}`;

function ownership(directory, width, depth, branches, participants, disputes = 1, closureDepth = 0) {
  mkdirSync(directory);
  const overrides = {'unrelated>unused': '1.0.0'};
  let doc;
  for (const [filename, host, header] of [['base', '1.0.0', {}], ['theirs', '2.0.0', overrides]]) {
    doc = graph();
    doc.settings = {autoInstallPeers: true, excludeLinksFromLockfile: false};
    doc.overrides = header;
    for (const [name, version] of [['host', '1.0.0'], ['host', host], ['leaf', host]]) {
      pkg(doc, name, version);
      snapshot(doc, name, version);
    }
    if (closureDepth) {
      chain(doc, 'provider-common', closureDepth);
      // All distinct provider roots share a retained cycle.
      doc.snapshots[`provider-common-${closureDepth - 1}@1.0.0`].dependencies = {'provider-common-0': '1.0.0'};
    }
    const provider = `1.0.0(host@${host})`;
    for (let index = 0; index < disputes; index++) {
      const plugin = peerName('plugin', index);
      const partner = peerName('partner', index);
      pkg(doc, plugin, '1.0.0', {peerDependencies: {[partner]: '*'}});
      pkg(doc, partner, '1.0.0', {peerDependencies: {host: '*'}});
      snapshot(doc, plugin, `1.0.0(${partner}@1.0.0)`, {[partner]: provider});
      snapshot(doc, partner, provider, {host, leaf: host, ...(closureDepth ? {'provider-common-0': '1.0.0'} : {})});
    }
    for (let branch = 0; branch < branches; branch++) chain(doc, `common-${branch}`, depth);
    for (let index = 0; index < width; index++) {
      const dependencies = {host: '1.0.0', [`common-${index % branches}-0`]: '1.0.0'};
      if (index < participants) {
        for (let dispute = 0; dispute < disputes; dispute++) {
          // Mixed owner sets ranging from ubiquitous to a fraction of roots.
          if (dispute % 5 === 0 || (index + dispute) % 5 === 0) {
            dependencies[peerName('plugin', dispute)] = `1.0.0(${peerName('partner', dispute)}@1.0.0)`;
          }
        }
      }
      doc.importers[index === 0 ? '.' : site(index)] = importer(dependencies);
    }
    writeYaml(join(directory, `${filename}.yaml`), doc);
  }
  // The other source has an unrelated parent override; the preferred peer
  // witness remains host 1, even when assembly initially selects its source.
  const manifests = Object.fromEntries(Object.entries(doc.importers).map(([key, body]) => [
    key, {dependencies: Object.fromEntries(Object.entries(body.dependencies).map(([name, record]) => [name, record.specifier]))},
  ]));
  const config = {overrides};
  writeFileSync(join(directory, 'context.json'), JSON.stringify({
    target: 'ours', manifests, configurations: [config, config, config], configuration: config, patches: {},
  }));
}

function inspection(path) {
  const doc = graph();
  // 32 distinct deep dependency trees, 16 workspace roots per tree.
  for (let branch = 0; branch < 32; branch++) chain(doc, `dep-${branch}`, 128);
  pkg(doc, 'plugin', '1.0.0', {peerDependencies: {host: '^1.0.0'}});
  for (let context = 0; context < 16; context++) {
    const host = `${context + 1}.0.0`;
    pkg(doc, 'host', host);
    snapshot(doc, 'host', host);
    snapshot(doc, 'plugin', `1.0.0(host@${host})`, {host});
  }
  for (let index = 0; index < 512; index++) {
    const host = `${index % 16 + 1}.0.0`;
    const record = importer({[`dep-${index % 32}-0`]: '1.0.0', host, plugin: `1.0.0(host@${host})`});
    record.dependencies.host.specifier = host;
    doc.importers[site(index)] = record;
  }
  doc.importers['.'] = {};
  writeYaml(path, doc);
}

// Eight independent baseline-only releases require publication evidence after
// a runner and override change. The remaining shared chain has exact records
// in both installs; retries must preserve it without rebuilding its evidence.
function migration(directory) {
  mkdirSync(directory);
  for (const [side, runner, version, override] of [
    ['before', '11.25.0', '1.0.0', '^5.0.0'],
    ['after', '12.16.1', '1.1.0', '^6.0.0'],
  ]) {
    const path = join(directory, side);
    mkdirSync(path);
    const doc = graph();
    doc.settings = {autoInstallPeers: true, excludeLinksFromLockfile: false};
    doc.overrides = {chokidar: override};
    const dependencies = {};
    const manifest = {name: 'migration', private: true, packageManager: `pnpm@${runner}`, dependencies};
    const root = doc.importers['.'] = {dependencies: {}};
    for (let index = 0; index < 8; index++) {
      const name = `root-${index}`;
      dependencies[name] = '^1';
      root.dependencies[name] = {specifier: '^1', version};
      pkg(doc, name, version);
      snapshot(doc, name, version);
    }
    dependencies['z-shared'] = '1.0.0';
    root.dependencies['z-shared'] = {specifier: '1.0.0', version: '1.0.0'};
    for (let index = 0; index < 700; index++) {
      const name = index === 0 ? 'z-shared' : `shared-${index}`;
      pkg(doc, name);
      snapshot(doc, name, '1.0.0', index < 699 ? {[`shared-${index + 1}`]: '1.0.0'} : undefined);
    }
    writeFileSync(join(path, 'package.json'), JSON.stringify(manifest));
    writeFileSync(join(path, 'pnpm-workspace.yaml'), JSON.stringify({packages: [], pmOnFail: 'ignore', overrides: doc.overrides}));
    writeYaml(join(path, 'pnpm-lock.yaml'), doc);
  }
}

const root = process.argv[2];
ownership(join(root, 'peer-shared'), 512, 384, 1, 512);
ownership(join(root, 'peer-disjoint'), 256, 32, 256, 1);
ownership(join(root, 'peer-many'), 408, 768, 10, 408, 128);
ownership(join(root, 'peer-closure'), 408, 384, 2, 408, 192, 2048);
inspection(join(root, 'inspect-deep.yaml'));
migration(join(root, 'migration'));
