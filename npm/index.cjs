const { join } = require('node:path');
const { spawn } = require('node:child_process');
const { platformDirectory, getCliPath } = require('./platform.cjs');
const native = require(join(platformDirectory(), 'locksmith.node'));

const MAX_BUFFER_BYTES = 128 * 1024 * 1024;
const KILL_GRACE_MS = 2000;

function makeAbortError(signal) {
  if (signal && signal.reason !== undefined) {
    return signal.reason;
  }
  const err = new Error('The operation was aborted');
  err.name = 'AbortError';
  err.code = 'ABORT_ERR';
  return err;
}

function runWorkspace(command, args, options) {
  const { cwd, signal } = options ?? {};
  if (signal?.aborted) {
    return Promise.reject(makeAbortError(signal));
  }
  return new Promise((resolve, reject) => {
    const child = spawn(getCliPath(), ['--color=never', command, ...args], {
      cwd,
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    const stdout = [];
    const stderr = [];
    let totalBytes = 0;
    let overflowed = false;
    let aborted = false;
    let settled = false;
    let killTimer = null;

    const cleanup = () => {
      if (killTimer) {
        clearTimeout(killTimer);
        killTimer = null;
      }
      if (signal) {
        signal.removeEventListener('abort', onAbort);
      }
    };

    const terminate = () => {
      try {
        child.kill('SIGTERM');
      } catch {
        // Child may already have exited.
      }
      if (!killTimer) {
        killTimer = setTimeout(() => {
          try {
            child.kill('SIGKILL');
          } catch {
            // Child already exited.
          }
        }, KILL_GRACE_MS);
        killTimer.unref();
      }
    };

    const onAbort = () => {
      aborted = true;
      stdout.length = 0;
      stderr.length = 0;
      terminate();
    };

    if (signal) {
      signal.addEventListener('abort', onAbort, { once: true });
    }

    const collect = (chunks) => (chunk) => {
      if (aborted || overflowed) return;
      totalBytes += chunk.length;
      if (totalBytes > MAX_BUFFER_BYTES) {
        overflowed = true;
        stdout.length = 0;
        stderr.length = 0;
        terminate();
        return;
      }
      chunks.push(chunk);
    };

    child.stdout?.on('data', collect(stdout));
    child.stderr?.on('data', collect(stderr));

    child.on('error', (err) => {
      if (settled) return;
      settled = true;
      cleanup();
      stdout.length = 0;
      stderr.length = 0;
      reject(err);
    });

    child.on('close', (exitCode, exitSignal) => {
      if (settled) return;
      settled = true;
      cleanup();
      if (aborted) {
        reject(makeAbortError(signal));
        return;
      }
      if (overflowed) {
        reject(Object.assign(
          new Error(`locksmith ${command} output exceeded ${MAX_BUFFER_BYTES} byte limit`),
          { code: 'CLI_FAILED', exitCode, signal: exitSignal },
        ));
        return;
      }
      if (exitCode === 0) {
        resolve(Buffer.concat(stdout).toString('utf8'));
      } else {
        const message = Buffer.concat(stderr).toString('utf8').trim();
        reject(Object.assign(
          new Error(message || `locksmith ${command} exited with ${exitSignal ?? exitCode}`),
          { code: 'CLI_FAILED', exitCode, signal: exitSignal },
        ));
      }
    });
  });
}

function revisionArgs(ref, options) {
  if (typeof ref !== 'string' || ref.length === 0) {
    throw new TypeError('ref must be a non-empty string');
  }
  const args = [];
  if (options?.allowNetwork) args.push('--allow-network');
  if (options?.noOrphans) args.push('--no-orphans');
  if (options?.canonical) args.push('--canonical');
  args.push('--', ref);
  return args;
}

function convergenceArgs(ref, options) {
  const args = [];
  if (options?.strategy !== undefined) args.push('--strategy', options.strategy);
  for (const { importer, name } of options?.keepInstalled ?? []) {
    if (!importer || !name || typeof importer !== 'string' || typeof name !== 'string' || name.includes(':')) {
      throw new TypeError('keepInstalled requires an importer and a dependency name');
    }
    args.push('--keep-installed=' + importer + ':' + name);
  }
  return args.concat(revisionArgs(ref, options));
}

async function planWorkspaceConvergence(ref, options) {
  const raw = await runWorkspace('converge', ['--json', ...convergenceArgs(ref, options)], options);
  return JSON.parse(raw);
}

async function inspectWorkspace(options) {
  const raw = await runWorkspace('inspect', ['--json'], options);
  try {
    return JSON.parse(raw);
  } catch (cause) {
    throw new Error(`locksmith inspect returned invalid JSON: ${cause.message}`, { cause });
  }
}

module.exports = {
  ...native,
  getCliPath,
  inspectWorkspace,
  convergeWorkspace: (ref, options) => runWorkspace('converge', convergenceArgs(ref, options), options),
  planWorkspaceConvergence,
  repairWorkspace: (ref = 'HEAD', options) => runWorkspace('repair', revisionArgs(ref, options), options),
};
Object.defineProperty(module.exports, 'default', { value: module.exports });
