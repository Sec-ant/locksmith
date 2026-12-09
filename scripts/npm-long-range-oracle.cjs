// Regenerate npm_extended_comparator_sets_match_node_semver_truth_table.
// Pass the absolute node-semver 7.8.5 module path (bundled in pnpm 10.34.9):
// node scripts/npm-long-range-oracle.cjs /path/to/pnpm/dist/node_modules/semver
const semver = require(process.argv[2]);
console.log('node-semver', require(process.argv[2] + '/package.json').version);

const pad = Array(35).fill('>=0.1.0').join(' ');
const zero = Array(35).fill('>=0.0.0').join(' ');
const alpha = 'a'.repeat(140);
const beta = 'b'.repeat(140);

const cases = [
  `${pad} >=1.2.3 <3.0.0`,
  `${pad} >=1.2.3-alpha <1.2.3`,
  `${pad} 1.2.3-beta >=1.2.0 <2.0.0`,
  `${pad} >=1.2.3-alpha <2.0.0 1.2.3-beta`,
  `${pad} ^ 1.2 < 2.0.0`,
  `${pad} > =1.2.0 ~ >1.2.3`,
  `${pad} <= 1.2.x`,
  `${pad} >=1.2.3+abc.2 >=1.2.3 +build`,
  `${pad} >=2.0.0 <1.0.0`,
  `${pad} <0.0.0-0`,
  `${pad} <0.0.0-0 invalid`,
  `${pad} || *`,
  `${pad} || * || invalid`,
  `${pad} || <0.0.0-0 || 2.3.4-beta`,
  `${pad} <0.0.0-0 || 2.3.4-beta`,
  `${zero} 1.2.3-beta`,
  `${zero} *`,
  `${pad} > = 1.2.3`,
  `${pad} >=1.2.3+foo..bar`,
  `${pad} 1.2.3 - 2.0.0`,
  `${pad} 1.2.3\u0085<2.0.0`,
  `1.2.3-${alpha} - 1.2.3-${beta}`,
  `${pad} || 1.2.3-${alpha} - 1.2.3-${beta}`,
  `${pad} >=\uFEFF1.2.3 <\u20033.0.0`,
  `${pad} ^ +build 1.2.3`,
  `${pad} || `,
  `${pad} >*`,
  '>1.2.3-alpha <3.0.0',
  '1.2.3-beta',
  '1.2.3',
  '*',
  '2.x',
];

const versions = [
  '0.0.0', '0.1.0', '1.2.2', '1.2.3-alpha', '1.2.3-beta', '1.2.3',
  '1.3.0', '2.0.0', '2.3.4-beta', '2.3.4', '3.0.0',
  `1.2.3-${alpha}`, `1.2.3-${beta}`, '1.2.3-z',
];

// pnpm 10.34.9's isIntersectingRange wrapper, with deliberate argument order.
const intersection = (selector, declaration) => !selector
  || selector === declaration
  || (semver.validRange(selector) !== null
    && semver.validRange(declaration) !== null
    && semver.intersects(declaration, selector));

const mask = (array, test) => array.reduce((result, value, index) =>
  result | (BigInt(!!test(value)) << BigInt(index)), 0n);
const hex = (value) => `0x${value.toString(16)}`;

console.log('validity', hex(mask(cases, (range) => semver.validRange(range) !== null)));
console.log('membership', cases.map((range) =>
  hex(mask(versions, (version) => semver.satisfies(version, range)))).join(', '));
console.log('intersection', cases.map((selector) =>
  hex(mask(cases, (declaration) => intersection(selector, declaration)))).join(', '));
