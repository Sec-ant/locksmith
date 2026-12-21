module.exports = {
  hooks: {
    readPackage(pkg) {
      if (pkg.name === "container" && pkg.optionalDependencies?.runtime) {
        pkg.dependencies ??= {};
        pkg.dependencies.runtime = "^1 || ^2";
        delete pkg.optionalDependencies.runtime;
      }
      return pkg;
    },
  },
};
