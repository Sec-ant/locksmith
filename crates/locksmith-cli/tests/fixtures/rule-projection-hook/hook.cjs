module.exports = {
  hooks: {
    readPackage(pkg) {
      if (pkg.name === "img-tool" && pkg.optionalDependencies?.["bin-helper"]) {
        pkg.dependencies ??= {};
        pkg.dependencies["bin-helper"] = pkg.optionalDependencies["bin-helper"];
        delete pkg.optionalDependencies["bin-helper"];
      }
      return pkg;
    },
  },
};
