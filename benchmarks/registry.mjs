// Time a contextual CLI merge against an isolated registry of independent packages.
import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";

function resolveBinary(input) {
  if (input.includes(path.sep) || (path.sep !== "/" && input.includes("/"))) {
    return path.resolve(input);
  }
  const pathEnv = process.env.PATH ?? "";
  for (const dir of pathEnv.split(path.delimiter)) {
    if (!dir) continue;
    const candidate = path.join(dir, input);
    try {
      const stat = fs.statSync(candidate);
      if (stat.isFile()) {
        fs.accessSync(candidate, fs.constants.X_OK);
        return path.resolve(candidate);
      }
    } catch {
      // Keep searching PATH.
    }
  }
  return path.resolve(input);
}

function shellQuote(arg) {
  if (/^[A-Za-z0-9_@%+=:,./-]+$/.test(arg)) return arg;
  return `'${arg.replaceAll("'", "'\\''")}'`;
}

function runCommand(file, args, options) {
  return new Promise((resolve, reject) => {
    const child = spawn(file, args, options);
    child.on("error", reject);
    child.on("close", (code, signal) => {
      if (signal) {
        reject(new Error(`${file} terminated by signal ${signal}`));
      } else if (code !== 0) {
        reject(new Error(`${file} exited with status ${code}`));
      } else {
        resolve();
      }
    });
  });
}

const [, , binaryArg, countArg, ...restArgs] = process.argv;
if (!binaryArg || !countArg) {
  console.error("Usage: node benchmarks/registry.mjs <locksmith-bin> <count> [--hyperfine]");
  process.exit(2);
}

const count = Number.parseInt(countArg, 10);
if (!Number.isInteger(count) || count < 0) {
  console.error(`Invalid package count: ${countArg}`);
  process.exit(2);
}

const useHyperfine = restArgs.length === 1 && restArgs[0] === "--hyperfine";
if (restArgs.length > 0 && !useHyperfine) {
  console.error(`Unsupported arguments: ${restArgs.join(" ")}`);
  process.exit(2);
}

const binary = resolveBinary(binaryArg);
const dependencies = Object.fromEntries(
  Array.from({ length: count }, (_, i) => [`fixture-${i}`, "1.0.0"]),
);
const requests = [];

const directory = fs.mkdtempSync(path.join(os.tmpdir(), "locksmith-registry-"));
let registry = "";

const server = http.createServer((req, res) => {
  if (req.method !== "GET") {
    res.writeHead(405).end();
    return;
  }
  const name = (req.url ?? "/").replace(/^\/+/, "");
  if (!Object.prototype.hasOwnProperty.call(dependencies, name)) {
    res.writeHead(404).end();
    return;
  }
  requests.push(name);
  const version = dependencies[name];
  const manifest = {
    name,
    version,
    dist: {
      integrity: "sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=",
      tarball: `${registry}/${name}/-/${name}-${version}.tgz`,
    },
  };
  const payload = Buffer.from(
    JSON.stringify({
      name,
      "dist-tags": { latest: version },
      time: { [version]: "2020-01-01T00:00:00Z" },
      versions: { [version]: manifest },
    }),
  );
  res.writeHead(200, {
    "Content-Type": "application/json",
    "Content-Length": String(payload.byteLength),
  });
  res.end(payload);
});

try {
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => resolve());
  });
  const address = server.address();
  if (!address || typeof address === "string") {
    throw new Error("failed to bind loopback registry server");
  }
  registry = `http://127.0.0.1:${address.port}`;

  const config = { registry, minimumReleaseAge: 0 };
  fs.writeFileSync(
    path.join(directory, "lock"),
    JSON.stringify({ lockfileVersion: "9.0", importers: { ".": {} } }),
  );
  fs.writeFileSync(
    path.join(directory, "context"),
    JSON.stringify({
      target: "ours",
      manifests: { ".": { dependencies } },
      configuration: config,
      configurations: [config, config, config],
      patches: {},
    }),
  );

  const command = [
    binary,
    "merge",
    "lock",
    "lock",
    "lock",
    "--context",
    "context",
    "--allow-network",
  ];
  const env = {
    PATH: process.env.PATH ?? "",
    HOME: directory,
    NO_PROXY: "127.0.0.1",
  };
  let samples = 1;

  if (useHyperfine) {
    samples = 13; // Two warmups and eleven measured runs.
    const joined = command.map(shellQuote).join(" ");
    await runCommand(
      "hyperfine",
      ["--shell=none", "--warmup", "2", "--runs", "11", joined],
      { cwd: directory, env, stdio: "inherit" },
    );
  } else {
    const start = process.hrtime.bigint();
    await runCommand(command[0], command.slice(1), {
      cwd: directory,
      env,
      stdio: ["ignore", "ignore", "inherit"],
    });
    const elapsedMs = Number(process.hrtime.bigint() - start) / 1_000_000;
    console.log(elapsedMs);
  }

  const counts = new Map();
  for (const name of requests) {
    counts.set(name, (counts.get(name) ?? 0) + 1);
  }
  const expectedNames = Object.keys(dependencies);
  if (
    requests.length !== expectedNames.length * samples ||
    expectedNames.some((name) => counts.get(name) !== samples)
  ) {
    throw new Error("each missing package must be requested once per merge");
  }
} finally {
  server.closeAllConnections?.();
  await new Promise((resolve) => server.close(() => resolve()));
  fs.rmSync(directory, { recursive: true, force: true });
}
