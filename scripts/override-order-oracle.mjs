// Regenerate the independent Node/V8 Array.sort reference for legacy_order.rs.
// Run using the Node version pinned by .node-version (24.x). The comparator
// deliberately returns only ±1 like pnpm 9–11's range-intersection comparator.
const sizes = [0, 1, 2, 3, 4, 5, 9, 16, 31, 32, 33, 62, 63, 64, 65, 66, 100, 127, 128, 129, 255, 256, 257, 511, 512, 513, 1024];
function input(seed, size, mode) {
  let state = seed >>> 0;
  const next = () => (state = (Math.imul(state, 1664525) + 1013904223) >>> 0);
  const items = Array.from({ length: size }, (_, i) => [i, next() % 31, next() % 31, next() % 4]);
  const lo = (x) => Math.min(x[1], x[2]);
  const hi = (x) => Math.max(x[1], x[2]);
  const less = (x, y) => {
    const overlap = lo(x) <= hi(y) && lo(y) <= hi(x);
    switch (mode) {
      case 0: return overlap;
      case 1: return overlap || x[3] === 0;
      case 2: return x[1] < y[1] || (x[1] === y[1] && x[0] > y[0]);
      case 3: return x[1] === y[1];
      default: return (Math.imul(x[0] + 7, y[0] + 19) >>> 0) % 17 < 8;
    }
  };
  return { items, less };
}

console.log(`Reference runtime: ${process.version}`);
for (let mode = 0; mode < 5; mode++) {
  let hash = 0x811c9dc5;
  for (const size of sizes) {
    for (let seed = 1; seed <= 30; seed++) {
      const { items, less } = input(seed, size, mode);
      items.sort((x, y) => less(x, y) ? -1 : 1);
      for (const x of items) {
        hash = Math.imul(hash ^ x[0], 16777619) >>> 0;
      }
    }
  }
  console.log(`0x${hash.toString(16)}`);
}
