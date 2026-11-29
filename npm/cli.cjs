#!/usr/bin/env node
const { spawnSync } = require('node:child_process');
const os = require('node:os');
const { getCliPath } = require('./platform.cjs');

try {
  const { status, signal, error } = spawnSync(getCliPath(), process.argv.slice(2), { stdio: 'inherit' });
  if (error) throw error;
  if (signal) {
    process.exitCode = 128 + (os.constants.signals[signal] ?? 0);
    try {
      process.kill(process.pid, signal);
    } catch {
      // Fallback to non-zero exitCode when re-raising the signal is unsupported.
    }
  } else {
    process.exitCode = status ?? 1;
  }
} catch (error) {
  console.error(error.message);
  process.exitCode = 2;
}
